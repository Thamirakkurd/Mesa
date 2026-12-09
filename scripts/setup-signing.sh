#!/usr/bin/env bash
# Provision the Mesa release signing secrets on Thamirakkurd/Mesa.
#
# The generated PKCS12 key exists only inside GitHub Actions secrets: this
# script writes it to a private temp directory and deletes that directory on
# exit. Never print or commit the password, the keystore or its Base64 form.
set -euo pipefail
umask 077

REPO="Thamirakkurd/Mesa"
FORCE=0
TMPDIR=""

usage() {
    cat <<'EOF'
Usage: scripts/setup-signing.sh [--force] [--help]

Creates a PKCS12 release key and uploads four repository secrets:
  MESA_KEYSTORE_B64, MESA_KEYSTORE_PASS, MESA_KEY_ALIAS, MESA_KEY_PASS

By default the script is a no-op when MESA_KEYSTORE_B64 already exists, so an
existing installed app can keep upgrading in place. --force replaces it.
EOF
}

for arg in "$@"; do
    case "$arg" in
        --force) FORCE=1 ;;
        --help|-h) usage; exit 0 ;;
        *) printf 'Unknown argument: %s\n' "$arg" >&2; usage >&2; exit 2 ;;
    esac
done

for tool in keytool openssl base64 gh; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        printf 'Missing required tool: %s\n' "$tool" >&2
        exit 1
    fi
done
if ! gh auth status >/dev/null 2>&1; then
    printf 'gh is not authenticated; run `gh auth login` first.\n' >&2
    exit 1
fi

# Capture the whole list once: piping gh into grep -q can SIGPIPE under pipefail.
names="$(gh secret list --repo "$REPO" --json name -q '.[].name')"
if [[ "$names" == *MESA_KEYSTORE_B64* && "$FORCE" -eq 0 ]]; then
    printf 'MESA_KEYSTORE_B64 already exists on %s; nothing to do.\n' "$REPO"
    exit 0
fi

TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT

# `tr` consumes the whole input, so pipefail cannot trip on SIGPIPE to `head`.
MESA_PASS="$(openssl rand -base64 48 | tr -dc 'A-Za-z0-9')"
MESA_PASS="${MESA_PASS:0:32}"
if [[ ${#MESA_PASS} -ne 32 ]]; then
    printf 'Could not generate a 32-character password.\n' >&2
    exit 1
fi
export MESA_PASS

KEYSTORE="$TMPDIR/mesa-release.p12"
if ! keytool -genkeypair \
    -storetype PKCS12 \
    -keystore "$KEYSTORE" \
    -alias mesa-release \
    -keyalg RSA \
    -keysize 4096 \
    -validity 10000 \
    -dname "CN=Mesa, OU=Mobile, O=Thamirakkurd, L=Akre, C=IQ" \
    -storepass:env MESA_PASS \
    -keypass:env MESA_PASS \
    -noprompt >/dev/null 2>&1; then
    printf 'keytool could not generate the release keystore.\n' >&2
    exit 1
fi

base64 -w 0 "$KEYSTORE" | gh secret set MESA_KEYSTORE_B64 --repo "$REPO" >/dev/null
printf '%s' "$MESA_PASS" | gh secret set MESA_KEYSTORE_PASS --repo "$REPO" >/dev/null
printf '%s' 'mesa-release' | gh secret set MESA_KEY_ALIAS --repo "$REPO" >/dev/null
printf '%s' "$MESA_PASS" | gh secret set MESA_KEY_PASS --repo "$REPO" >/dev/null

printf 'Provisioned 4 signing secrets on %s.\n' "$REPO"
printf 'Public signing certificate fingerprint (safe to record):\n'
keytool -list -v -storetype PKCS12 -keystore "$KEYSTORE" \
    -alias mesa-release -storepass:env MESA_PASS 2>/dev/null | grep 'SHA256:'

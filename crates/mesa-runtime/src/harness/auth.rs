//! Real on-disk authentication detection and status probing for the hosted CLIs.
//!
//! Credential files are detected by path, name and size only; their contents
//! are never read, logged or framed. The single exception is a bounded parse of
//! `/root/.claude.json` for the presence of an `oauthAccount` object, which is
//! discarded immediately.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mesa_proto::{HarnessId, DEEPSEEK_DEFAULT_BASE_URL};

use super::spec::{AGY_BIN, CLAUDE_BIN, DSH_BIN, SENTINEL};

/// Guest directories that may hold `agy` OAuth state. Verified on device;
/// each is scanned to depth two under a shared, bounded entry budget.
pub const AGY_CREDENTIAL_DIRS: [&str; 5] = [
    "root/.antigravity",
    "root/.config/antigravity",
    "root/.config/agy",
    "root/.local/share/antigravity",
    "root/.gemini",
];

pub const DSH_CREDENTIALS_REL: &str = "root/.dsh/.credentials.yaml";

pub const CLAUDE_CREDENTIAL_FILE: &str = "root/.claude/.credentials.json";
pub const CLAUDE_CONFIG_DIR: &str = "root/.config/claude";
pub const CLAUDE_STATE_FILE: &str = "root/.claude.json";

const MAX_SCAN_ENTRIES: usize = 512;
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MIN_CREDENTIAL_BYTES: u64 = 2;

/// True for a file name that looks like a credential. `google_accounts.json`
/// survives sign-out, and lock/log/temp files are never credentials.
pub fn is_credential_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "google_accounts.json"
        || lower.ends_with(".lock")
        || lower.ends_with(".log")
        || lower.ends_with(".tmp")
    {
        return false;
    }
    ["oauth", "token", "credential", "creds", "auth", "account"]
        .iter()
        .any(|part| lower.contains(*part))
}

/// Walk one directory to depth two, skipping symlinks and staying inside the
/// shared budget. Only regular files with a credential name and size pass.
fn scan_credential_dir(dir: &Path, budget: &mut usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        if *budget == 0 {
            break;
        }
        let entries = match current.read_dir() {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth < 2 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if file_type.is_file()
                && is_credential_name(&entry.file_name().to_string_lossy())
                && meta.len() > MIN_CREDENTIAL_BYTES
            {
                found.push(path);
            }
        }
    }
    found
}

/// Credential files present on disk for one harness. Contents are never read.
pub fn credential_files(id: HarnessId, rootfs: &Path) -> Vec<PathBuf> {
    let mut budget = MAX_SCAN_ENTRIES;
    match id {
        HarnessId::Agy => {
            let mut found = Vec::new();
            for dir in AGY_CREDENTIAL_DIRS {
                found.extend(scan_credential_dir(&rootfs.join(dir), &mut budget));
            }
            found
        }
        HarnessId::Claude => {
            let mut found = Vec::new();
            let primary = rootfs.join(CLAUDE_CREDENTIAL_FILE);
            let usable = fs::metadata(&primary)
                .map(|meta| meta.is_file() && meta.len() > MIN_CREDENTIAL_BYTES)
                .unwrap_or(false);
            if usable {
                found.push(primary);
            }
            let config_dir = rootfs.join(CLAUDE_CONFIG_DIR);
            found.extend(scan_credential_dir(&config_dir, &mut budget));
            found
        }
        HarnessId::Deepseek => {
            // Presence + size only, exactly like the OAuth harnesses: the
            // file Mesa itself wrote from the vault is the sign-in signal.
            let primary = rootfs.join(DSH_CREDENTIALS_REL);
            let usable = fs::metadata(&primary)
                .map(|meta| meta.is_file() && meta.len() > MIN_CREDENTIAL_BYTES)
                .unwrap_or(false);
            if usable {
                vec![primary]
            } else {
                Vec::new()
            }
        }
    }
}

/// Bounded parse of Claude's state file: only the presence of a non-null
/// `oauthAccount` object matters; the parsed value is discarded immediately.
pub fn claude_state_has_account(rootfs: &Path) -> bool {
    let path = rootfs.join(CLAUDE_STATE_FILE);
    let meta = match fs::metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return false,
    };
    if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
        return false;
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return false,
    };
    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(value) => matches!(
            value.get("oauthAccount"),
            Some(serde_json::Value::Object(_))
        ),
        Err(_) => false,
    }
}

/// Mesa's own post-verification marker, keyed by harness id.
pub fn verified_marker(data_dir: &Path, id: HarnessId) -> PathBuf {
    data_dir
        .join("harness")
        .join(format!("{}.verified", id.as_str()))
}

/// Marker written by the old in-app `agy` login flow; still honoured so an
/// upgrade never signs a working CLI out.
pub fn legacy_signed_in_marker(data_dir: &Path) -> PathBuf {
    data_dir.join("harness").join("agy.signed_in")
}

/// Written on explicit sign-out so Claude's state file cannot revive auth.
pub fn signed_out_tombstone(data_dir: &Path, id: HarnessId) -> PathBuf {
    data_dir
        .join("harness")
        .join(format!("{}.signed_out", id.as_str()))
}

/// Record a confirmed sign-in; best-effort on every filesystem step.
pub fn mark_verified(data_dir: &Path, id: HarnessId) {
    let marker = verified_marker(data_dir, id);
    if let Some(parent) = marker.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(marker, b"1\n");
    let _ = fs::remove_file(signed_out_tombstone(data_dir, id));
}

/// Drop Mesa's marker for this harness. The legacy marker belongs to `agy`
/// only, so signing out of Claude must not clear a working Agy login.
pub fn clear_verified(data_dir: &Path, id: HarnessId) {
    let _ = fs::remove_file(verified_marker(data_dir, id));
    if id == HarnessId::Agy {
        let _ = fs::remove_file(legacy_signed_in_marker(data_dir));
    }
}

/// True when real credentials, a verified marker or Claude's account state
/// confirm a sign-in. A sign-out tombstone suppresses the state-file signal.
pub fn is_signed_in(id: HarnessId, rootfs: &Path, data_dir: &Path) -> bool {
    if !credential_files(id, rootfs).is_empty() {
        return true;
    }
    if verified_marker(data_dir, id).exists() {
        return true;
    }
    if id == HarnessId::Agy && legacy_signed_in_marker(data_dir).exists() {
        return true;
    }
    id == HarnessId::Claude
        && claude_state_has_account(rootfs)
        && !signed_out_tombstone(data_dir, id).exists()
}

/// When the credentials of a CLI were written last.
pub fn credentials_written(id: HarnessId, rootfs: &Path) -> Option<SystemTime> {
    let written = |path: PathBuf| fs::metadata(path).and_then(|about| about.modified()).ok();
    credential_files(id, rootfs)
        .into_iter()
        .filter_map(written)
        .max()
}

/// Delete on-disk credentials, clear markers and write a tombstone. Net
/// revocation is the CLI's own sign-out command, not Mesa's.
pub fn sign_out(id: HarnessId, rootfs: &Path, data_dir: &Path) -> io::Result<()> {
    for path in credential_files(id, rootfs) {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    clear_verified(data_dir, id);
    let tombstone = signed_out_tombstone(data_dir, id);
    if let Some(parent) = tombstone.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(tombstone, b"1\n")
}

/// YAML body for `dsh`'s credentials file. Both values are double-quoted
/// with backslash escapes and stripped of line breaks, so a stray quote or
/// newline in a pasted key can never inject extra YAML keys. The body is a
/// secret: callers must write it privately and never log it.
pub fn dsh_credentials_yaml(key: &str, base_url: &str) -> String {
    let base_url = base_url.trim();
    let base_url = if base_url.is_empty() {
        DEEPSEEK_DEFAULT_BASE_URL
    } else {
        base_url
    };
    format!(
        "api_key: \"{}\"\nbase_url: \"{}\"\n",
        yaml_escape(key.trim()),
        yaml_escape(base_url)
    )
}

fn yaml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\r' | '\n' => {}
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

/// Write the vault key into `<rootfs>/root/.dsh/.credentials.yaml` at mode
/// 0600. Returns `false` (writing nothing) for an empty key. The parent
/// directory is created; an existing looser file is tightened to 0600.
pub fn write_dsh_credentials(rootfs: &Path, key: &str, base_url: &str) -> io::Result<bool> {
    let key = key.trim();
    if key.is_empty() {
        return Ok(false);
    }
    let path = rootfs.join(DSH_CREDENTIALS_REL);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = dsh_credentials_yaml(key, base_url);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    Ok(true)
}

/// Remove the guest credentials file; a missing file is not an error.
pub fn clear_dsh_credentials(rootfs: &Path) -> io::Result<()> {
    match fs::remove_file(rootfs.join(DSH_CREDENTIALS_REL)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Status subcommands for each CLI. Verify on device; isolated so it is easy
/// to swap when a harness changes its command surface.
pub const CLAUDE_STATUS_ARGS: &[&str] = &["auth", "status"];
pub const AGY_STATUS_ARGS: &[&str] = &["auth", "status"];

/// Script whose sentinel proves the probe really ran. The CLI is only ever
/// invoked under `timeout`; without it the guard is a no-op.
pub fn status_script(id: HarnessId) -> String {
    match id {
        // No `auth status` subcommand is assumed: the vault-written
        // credentials file (presence + size, contents never read) is the
        // probe, reported in the shared logged-in/out vocabulary.
        HarnessId::Deepseek => format!(
            "set +e\n\
             if [ ! -x /root/.local/bin/{DSH_BIN} ]; then exit 127; fi\n\
             if [ -s /root/.dsh/.credentials.yaml ]; then\n\
               echo \"logged in\"\n\
             else\n\
               echo \"not logged in\"\n\
             fi\n\
             echo {SENTINEL}\n"
        ),
        HarnessId::Agy | HarnessId::Claude => {
            let (bin, args) = match id {
                HarnessId::Agy => (AGY_BIN, AGY_STATUS_ARGS),
                _ => (CLAUDE_BIN, CLAUDE_STATUS_ARGS),
            };
            let args = args.join(" ");
            format!(
                "set +e\n\
                 if [ ! -x /root/.local/bin/{bin} ]; then exit 127; fi\n\
                 if command -v timeout >/dev/null 2>&1; then\n\
                   timeout -k 2 8 /root/.local/bin/{bin} {args} </dev/null 2>&1\n\
                 fi\n\
                 echo {SENTINEL}\n"
            )
        }
    }
}

/// Interpret a bounded status probe. Without the sentinel the CLI never ran,
/// so the answer is inconclusive (`None`) and the UI falls back to disk state.
pub fn parse_status(stdout: &[u8]) -> Option<bool> {
    let text = String::from_utf8_lossy(stdout);
    if !text.contains(SENTINEL) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    const NEGATIVE: [&str; 9] = [
        "not logged in",
        "not signed in",
        "not authenticated",
        "logged out",
        "please log in",
        "please sign in",
        "login required",
        "\"loggedin\": false",
        "\"loggedin\":false",
    ];
    const UNSUPPORTED: [&str; 5] = [
        "unknown command",
        "unknown argument",
        "unrecognized",
        "invalid command",
        "usage:",
    ];
    const POSITIVE: [&str; 5] = [
        "logged in",
        "signed in",
        "authenticated",
        "\"loggedin\": true",
        "\"loggedin\":true",
    ];
    if NEGATIVE.iter().any(|needle| lower.contains(*needle)) {
        return Some(false);
    }
    if UNSUPPORTED.iter().any(|needle| lower.contains(*needle)) {
        return None;
    }
    if POSITIVE.iter().any(|needle| lower.contains(*needle)) {
        return Some(true);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use mesa_proto::HarnessId;

    use super::{
        claude_state_has_account, clear_dsh_credentials, credential_files, dsh_credentials_yaml,
        is_credential_name, is_signed_in, mark_verified, parse_status, sign_out,
        signed_out_tombstone, status_script, verified_marker, write_dsh_credentials, SENTINEL,
    };

    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn credential_names_filter_ephemeral_and_google_accounts() {
        for name in [
            "oauth_creds.json",
            "TOKEN.json",
            "credentials.json",
            "AUTH_state",
            "account.json",
            "creds.bin",
        ] {
            assert!(is_credential_name(name), "{name}");
        }
        for name in [
            "google_accounts.json",
            "GOOGLE_ACCOUNTS.JSON",
            "token.json.lock",
            "oauth.log",
            "creds.tmp",
            "settings.json",
        ] {
            assert!(!is_credential_name(name), "{name}");
        }
    }

    #[test]
    fn agy_scan_reaches_depth_two_and_ignores_junk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "root/.gemini/oauth_creds.json", "not json at all");
        write(root, "root/.antigravity/accounts/token.json", "{\"t\":1}");
        write(root, "root/.config/agy/google_accounts.json", "{\"t\":1}");
        write(root, "root/.config/agy/oauth_empty.json", "");
        write(root, "root/.config/agy/token_empty.json", "{}");
        write(root, "root/.config/agy/settings.json", "{\"t\":1}");
        let found = credential_files(HarnessId::Agy, root);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found
            .iter()
            .any(|p| p.ends_with("root/.gemini/oauth_creds.json")));
        assert!(found
            .iter()
            .any(|p| p.ends_with("root/.antigravity/accounts/token.json")));
    }

    #[test]
    fn claude_primary_and_config_credentials_are_detected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(credential_files(HarnessId::Claude, root).is_empty());
        write(root, "root/.claude/.credentials.json", "{\"t\":1}");
        write(root, "root/.config/claude/oauth.json", "{\"t\":1}");
        let found = credential_files(HarnessId::Claude, root);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found
            .iter()
            .any(|p| p.ends_with("root/.claude/.credentials.json")));
    }

    #[test]
    fn claude_state_account_requires_object_and_no_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = dir.path().join("data");
        write(
            root,
            "root/.claude.json",
            "{\"oauthAccount\":{\"email\":\"a\"}}",
        );
        assert!(claude_state_has_account(root));
        assert!(is_signed_in(HarnessId::Claude, root, &data));
        let tombstone = signed_out_tombstone(&data, HarnessId::Claude);
        fs::create_dir_all(tombstone.parent().unwrap()).unwrap();
        fs::write(&tombstone, b"1\n").unwrap();
        assert!(!is_signed_in(HarnessId::Claude, root, &data));
        write(root, "root/.claude.json", "{\"oauthAccount\":null}");
        assert!(!claude_state_has_account(root));
        assert!(!is_signed_in(HarnessId::Claude, root, &data));
    }

    #[test]
    fn verified_marker_signs_in_and_sign_out_leaves_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = dir.path().join("data");
        assert!(!is_signed_in(HarnessId::Agy, root, &data));
        let marker = verified_marker(&data, HarnessId::Agy);
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, b"1\n").unwrap();
        assert!(is_signed_in(HarnessId::Agy, root, &data));
        sign_out(HarnessId::Agy, root, &data).unwrap();
        assert!(!is_signed_in(HarnessId::Agy, root, &data));
        assert!(signed_out_tombstone(&data, HarnessId::Agy).exists());
        mark_verified(&data, HarnessId::Agy);
        assert!(is_signed_in(HarnessId::Agy, root, &data));
        assert!(!signed_out_tombstone(&data, HarnessId::Agy).exists());
    }

    #[test]
    fn sign_out_deletes_on_disk_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = dir.path().join("data");
        write(root, "root/.gemini/oauth_creds.json", "{\"t\":1}");
        assert!(is_signed_in(HarnessId::Agy, root, &data));
        sign_out(HarnessId::Agy, root, &data).unwrap();
        assert!(credential_files(HarnessId::Agy, root).is_empty());
        assert!(!is_signed_in(HarnessId::Agy, root, &data));
    }

    #[test]
    fn parse_status_uses_sentinel_and_ordered_phrases() {
        let framed = |text: &str| format!("{text}\n{SENTINEL}\n");
        for text in [
            "Not logged in",
            "not signed in",
            "not authenticated",
            "logged out",
            "please log in",
            "please sign in",
            "login required",
            "{\"loggedIn\": false}",
            "{\"loggedin\":false}",
        ] {
            assert_eq!(parse_status(framed(text).as_bytes()), Some(false), "{text}");
        }
        for text in [
            "unknown command 'auth'",
            "unknown argument",
            "unrecognized option",
            "invalid command",
            "Usage: agy auth status",
        ] {
            assert_eq!(parse_status(framed(text).as_bytes()), None, "{text}");
        }
        for text in [
            "Logged in as someone",
            "signed in",
            "authenticated",
            "{\"loggedIn\": true}",
            "{\"loggedin\":true}",
        ] {
            assert_eq!(parse_status(framed(text).as_bytes()), Some(true), "{text}");
        }
        assert_eq!(parse_status(b"logged in\n"), None);
        assert_eq!(
            parse_status(format!("mystery\n{SENTINEL}\n").as_bytes()),
            None
        );
    }

    #[test]
    fn dsh_credentials_write_at_0600_and_sign_in_by_presence() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = dir.path().join("data");
        assert!(credential_files(HarnessId::Deepseek, root).is_empty());
        assert!(!write_dsh_credentials(root, "  ", "").unwrap());
        assert!(write_dsh_credentials(root, "sk-secret", "").unwrap());
        let path = root.join("root/.dsh/.credentials.yaml");
        let meta = fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let body = fs::read_to_string(&path).unwrap();
        assert_eq!(
            body,
            "api_key: \"sk-secret\"\nbase_url: \"https://api.deepseek.com\"\n"
        );
        assert_eq!(credential_files(HarnessId::Deepseek, root), vec![path]);
        assert!(is_signed_in(HarnessId::Deepseek, root, &data));
        // A custom base URL and YAML-hostile characters stay inside quotes.
        let yaml = dsh_credentials_yaml("a\"b\\c\nd", "https://x.test/v1");
        assert_eq!(
            yaml,
            "api_key: \"a\\\"b\\\\cd\"\nbase_url: \"https://x.test/v1\"\n"
        );
        clear_dsh_credentials(root).unwrap();
        clear_dsh_credentials(root).unwrap();
        assert!(credential_files(HarnessId::Deepseek, root).is_empty());
        assert!(!is_signed_in(HarnessId::Deepseek, root, &data));
        let script = status_script(HarnessId::Deepseek);
        assert!(script.contains("/root/.dsh/.credentials.yaml"), "{script}");
        assert!(script.contains("logged in"), "{script}");
        assert!(script.ends_with(&format!("echo {SENTINEL}\n")), "{script}");
        assert_eq!(parse_status(b"logged in\nMESA_HARNESS_OK\n"), Some(true));
        assert_eq!(
            parse_status(b"not logged in\nMESA_HARNESS_OK\n"),
            Some(false)
        );
    }

    #[test]
    fn status_script_guards_with_timeout_and_sentinel() {
        for id in [HarnessId::Agy, HarnessId::Claude] {
            let script = status_script(id);
            assert!(script.starts_with("set +e\n"));
            assert!(script.contains("command -v timeout"));
            assert!(script.contains("timeout -k 2 8"));
            assert!(script.contains("</dev/null 2>&1"));
            assert!(script.contains("/root/.local/bin/"));
            assert!(script.contains("auth status"));
            assert!(script.ends_with(&format!("echo {SENTINEL}\n")));
        }
    }
}

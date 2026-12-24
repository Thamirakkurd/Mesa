#!/bin/bash
# Starts the site of a project, so that a browser on this phone can open it. The project's own
# server does the work, and shows a change by itself as soon as a file is saved.
#
# Mesa sets:
#   PROJECT  the folder of the project      FOLDER  that of the site below it, or empty
#   WAY      node, vite, django, ...        FILE    the file with the app, or the script's name
#   TELLS    the words with which the server takes the port
#   NODE_IS  the first number of Node's version
#   PORT     where Mesa would like it       OUT     what is kept for this project
set -uo pipefail
JAVA=17
export HOME=/opt/mesa-android/home
source "$(dirname "$(readlink -f "$0")")/tools.sh"
AT=$PROJECT${FOLDER:+/$FOLDER}
export HOST=127.0.0.1 BROWSER=none COREPACK_ENABLE_DOWNLOAD_PROMPT=0 NEXT_TELEMETRY_DISABLED=1 \
    ASTRO_TELEMETRY_DISABLED=1 NUXT_TELEMETRY_DISABLED=1 NG_CLI_ANALYTICS=false DO_NOT_TRACK=1
# Many packages ask for a newer Node than they need.
export npm_config_engine_strict=false pnpm_config_engine_strict=false

# Work that is only done again when one of these files has changed: $1 is its name.
is_done() {
    local sum
    sum=$(cat "${@:2}" 2> /dev/null | sha256sum)
    [ "$(cat "$OUT/$1.sum" 2> /dev/null)" = "$sum" ] && return
    NOTE="$OUT/$1.sum $sum"
    return 1
}
note_done() { echo "${NOTE#* }" > "${NOTE%% *}"; }

# Settings that a project shows as an example, where the user has none of their own.
example_settings() {
    local name value
    [ -e "$AT/.env" ] || [ -e "$AT/.env.local" ] && return
    while IFS='=' read -r name value; do
        [[ $name =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
        value=${value%$'\r'} value=${value#[\"\']} value=${value%[\"\']}
        [ -n "$value" ] && [ -z "${!name:-}" ] && export "$name=$value"
    done < <(cat "$AT/.env.example" "$AT/.env.sample" 2> /dev/null)
}

# ---- JavaScript ----

LISTS=(package-lock.json npm-shrinkwrap.json pnpm-lock.yaml yarn.lock bun.lock bun.lockb)
has_list() {
    local one
    for one in "${LISTS[@]}"; do [ -e "$1/$one" ] && return; done
    return 1
}

PACKER=npm
node_packages() {
    local root=$AT
    node_tool "$NODE_IS"
    export PATH=$NODE/bin:$PATH
    # Several sites of a project share one list of packages, at its top.
    while [ "$root" != "$PROJECT" ] && ! has_list "$root"; do root=${root%/*}; done
    has_list "$root" || root=$AT
    if [ -e "$root/pnpm-lock.yaml" ]; then PACKER=pnpm
    elif [ -e "$root/yarn.lock" ]; then PACKER=yarn
    elif [ -e "$root/bun.lock" ] || [ -e "$root/bun.lockb" ]; then PACKER=bun
    fi
    case $PACKER in
        pnpm | yarn)
            # Newer ones than 24 come without it.
            command -v corepack > /dev/null || npm install -g corepack > /dev/null
            corepack enable "$PACKER" || fail "$PACKER could not be made ready"
            ;;
        bun) command -v bun > /dev/null || { say "tool Bun"; npm install -g bun > /dev/null || fail "Bun could not be installed"; } ;;
    esac
    cd "$root" || fail "The site is not there"
    if ! is_done packages package.json "${LISTS[@]}" || [ ! -d node_modules ]; then
        say "step Packages"
        # The versions that the project has chosen, or the newest that fit where it has chosen none.
        case $PACKER in
            npm) npm ci --no-audit --no-fund || npm install --no-audit --no-fund ;;
            pnpm) pnpm install --frozen-lockfile || pnpm install --no-frozen-lockfile ;;
            yarn) yarn install --immutable || yarn install --frozen-lockfile || yarn install ;;
            bun) bun install --frozen-lockfile || bun install ;;
        esac 2>&1 || fail "The packages could not be installed"
        [ -n "${NOTE:-}" ] && note_done
    fi
    cd "$AT" || fail "The site is not there"
}

node_site() {
    node_packages
    if [ "$WAY" = vite ]; then
        serve node_modules/.bin/vite $TELLS
    elif [ $PACKER = npm ]; then
        serve npm run "$FILE" ${TELLS:+-- $TELLS}
    else
        serve $PACKER run "$FILE" $TELLS
    fi
}

# ---- Python ----

python_site() {
    local own=$OUT/python list=() one
    packages python3 python3-venv python3-pip python3-dev gcc libpq-dev libffi-dev
    cd "$AT" || fail "The site is not there"
    for one in requirements.txt pyproject.toml Pipfile; do [ -e "$one" ] && list+=("$one"); done
    if ! is_done python "${list[@]}" || [ ! -x "$own/bin/python" ]; then
        say "step Packages"
        [ -x "$own/bin/python" ] || python3 -m venv "$own" || fail "Python could not be made ready"
        "$own/bin/pip" install -q --upgrade pip uv 2>&1
        if [ -e requirements.txt ]; then "$own/bin/uv" pip install --python "$own/bin/python" -r requirements.txt
        elif [ -e pyproject.toml ]; then "$own/bin/uv" pip install --python "$own/bin/python" -r pyproject.toml
        fi 2>&1 || fail "The packages could not be installed"
        "$own/bin/uv" pip install --python "$own/bin/python" "$@" 2>&1 || fail "The packages could not be installed"
        [ -n "${NOTE:-}" ] && note_done
    fi
    export PATH=$own/bin:$PATH PYTHONUNBUFFERED=1
}

# ---- others ----

release_tool() { # name, address of the archive, its sum
    [ -x "$HOME_OF_TOOLS/bin/$1" ] && return
    say "tool $1"
    mkdir -p "$HOME_OF_TOOLS/bin"
    fetch "$2" "/tmp/$1.tgz" && echo "$3  /tmp/$1.tgz" | sha256sum -c --quiet && tar -xzf "/tmp/$1.tgz" -C "$HOME_OF_TOOLS/bin" "$1" || fail "$1 could not be downloaded"
    rm "/tmp/$1.tgz"
}

# The site's own server, kept away from the network. It ends when Mesa ends this script.
serve() {
    local keeper=$OUT/loopback.so
    [ "$HERE/loopback.c" -ot "$keeper" ] ||
        gcc -O2 -U_FORTIFY_SOURCE -fno-stack-protector -shared -fPIC -nostdlib -o "$keeper" "$HERE/loopback.c" ||
        fail "The site could not be kept on the phone"
    : > "$OUT/ports"
    say "step Site"
    export MESA_PORTS=$OUT/ports LD_PRELOAD=$keeper
    exec "$@" 2>&1
}

mkdir -p "$OUT"
export PATH=$HOME_OF_TOOLS/bin:$PATH
say "step Tools"
packages ca-certificates curl git gcc libc6-dev unzip xz-utils
example_settings
# Parts of a project that lie in repositories of their own are often left out when it is cloned.
if [ -e "$PROJECT/.gitmodules" ] && git -C "$PROJECT" submodule status 2> /dev/null | grep -q '^-'; then
    say "tool Parts of the project"
    git -C "$PROJECT" submodule update --init --recursive --depth 1 2>&1
fi
TELLS=${TELLS//\$PORT/$PORT}
case $WAY in
    node | vite) node_site ;;
    files) packages python3; cd "$AT" && serve python3 -m http.server --bind 127.0.0.1 "$PORT" ;;
    django)
        python_site django
        python manage.py migrate --no-input 2>&1
        serve python manage.py runserver "127.0.0.1:$PORT"
        ;;
    flask) python_site flask; serve flask --app "$FILE" run --debug --host 127.0.0.1 --port "$PORT" ;;
    fast) python_site 'fastapi[standard]'; serve fastapi dev --host 127.0.0.1 --port "$PORT" "$FILE" ;;
    streamlit)
        python_site streamlit
        serve streamlit run "$FILE" --server.address 127.0.0.1 --server.port "$PORT" --server.headless true \
            --server.runOnSave true
        ;;
    php) packages php-cli; cd "$AT" && serve php -S "127.0.0.1:$PORT" ;;
    laravel)
        packages php-cli php-sqlite3 php-xml php-mbstring php-curl php-zip composer
        cd "$AT" || fail "The site is not there"
        if ! is_done packages composer.lock composer.json || [ ! -d vendor ]; then
            say "step Packages"
            composer install --no-interaction 2>&1 || fail "The packages could not be installed"
            [ -n "${NOTE:-}" ] && note_done
        fi
        [ -e .env ] || { cp .env.example .env && php artisan key:generate; } 2>&1
        [ -e database/database.sqlite ] || { touch database/database.sqlite && php artisan migrate --force; } 2>&1
        serve php artisan serve --host 127.0.0.1 --port "$PORT"
        ;;
    jekyll)
        packages ruby-full build-essential zlib1g-dev
        export GEM_HOME=$OUT/gems BUNDLE_PATH=$OUT/gems PATH=$OUT/gems/bin:$PATH
        cd "$AT" || fail "The site is not there"
        if ! is_done packages Gemfile Gemfile.lock || ! command -v bundle > /dev/null; then
            say "step Packages"
            { gem install bundler && bundle install; } 2>&1 || fail "The packages could not be installed"
            [ -n "${NOTE:-}" ] && note_done
        fi
        serve bundle exec jekyll serve --livereload --host 127.0.0.1 --port "$PORT" --destination "$OUT/pages"
        ;;
    hugo)
        release_tool hugo https://github.com/gohugoio/hugo/releases/download/v0.172.4/hugo_0.172.4_linux-arm64.tar.gz \
            71d0878bd8bc87d4e7ea287286cba5d2d12bb54a81f58a630323fe425eb8c0a6
        # Themes may be parts in Go, and styles may need packages.
        [ -e "$AT/go.mod" ] && packages golang-go
        [ -e "$AT/package.json" ] && node_packages
        cd "$AT" && serve hugo server --bind 127.0.0.1 --port "$PORT" --destination "$OUT/pages"
        ;;
    trunk | dioxus)
        # Rust is there from building apps, or comes now.
        packages g++ make pkg-config libssl-dev
        if [ ! -x "$HOME/.cargo/bin/rustup" ]; then
            say "tool Rust"
            fetch https://sh.rustup.rs /tmp/rustup.sh &&
                sh /tmp/rustup.sh -y -q --profile minimal --no-modify-path || fail "Rust could not be installed"
        fi
        cd "$AT" || fail "The site is not there"
        rustup target add wasm32-unknown-unknown 2>&1 || fail "Rust's part for browsers could not be downloaded"
        export CARGO_TARGET_DIR=$OUT/target
        if [ "$WAY" = trunk ]; then
            release_tool trunk https://github.com/trunk-rs/trunk/releases/download/v0.22.3/trunk-aarch64-unknown-linux-gnu.tar.gz \
                daa2bc863f4efd682f0b7497f7e2f798072e36d76a127993b5a8c37eba6fb67f
            serve trunk serve --address 127.0.0.1 --port "$PORT" --dist "$OUT/pages"
        else
            command -v dx > /dev/null || fail "Dioxus' own program (dx) is missing"
            serve dx serve --platform web --addr 127.0.0.1 --port "$PORT" --interactive false --open false
        fi
        ;;
    *) fail "Mesa does not know this kind of site" ;;
esac

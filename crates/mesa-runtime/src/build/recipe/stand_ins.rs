//! Actions that Mesa does by itself. They speak with GitHub's own computers, or they are about
//! an Intel computer.

use std::io;
use std::os::unix::fs::symlink;

use serde_json::{json, Value};

use super::expression::to_text;
use super::files;
use super::follow::{below, says_yes, Done, Follower, Guest, Words};

/// Nothing is left to do: the copy of the project stays, and no other computer is used.
const NEEDLESS: [&str; 12] = [
    "actions/cache/save",
    "swatinem/rust-cache",
    "mozilla-actions/sccache-action",
    "hendrikmuhs/ccache-action",
    "gradle/wrapper-validation-action",
    "gradle/actions/wrapper-validation",
    "jlumbroso/free-disk-space",
    "easimon/maximize-build-space",
    "endbug/version-check",
    "step-security/harden-runner",
    "softprops/action-gh-release",
    "ncipollo/release-action",
];

impl<G: Guest> Follower<'_, G> {
    /// What Mesa does in place of an action, or nothing if it has to run itself.
    pub(super) async fn stand_in(&mut self, uses: &str, with: &Words) -> io::Result<Option<Done>> {
        let name = uses.split('@').next().unwrap_or(uses).to_lowercase();
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let done = match name.as_str() {
            "actions/checkout" => self.check_out(with).await?,
            "actions/cache" | "actions/cache/restore" => self.cache(with).await?,
            "actions/upload-artifact" => self.take(&said("name"), &said("path"), with).await?,
            "actions/download-artifact" => self.give(with).await?,
            "android-actions/setup-android" => {
                let parts = said("packages");
                let parts = parts.split_whitespace().filter(|part| part.contains(';'));
                self.android(&parts.collect::<Vec<_>>()).await?
            }
            "nttld/setup-ndk" => {
                let folder = self.around["ANDROID_NDK_HOME"].clone();
                Ok(Words::from_iter([("ndk-path".to_owned(), folder)]))
            }
            "subosito/flutter-action" => {
                let words = ["flutter-version", "flutter-version-file", "channel"];
                self.flutter(words.map(said)).await?
            }
            // The real one downloads the same version again for each build.
            "gradle/actions/setup-gradle" | "gradle/gradle-build-action"
                if said("arguments").is_empty() && !is_moving(&said("gradle-version")) =>
            {
                self.gradle(&said("gradle-version")).await?
            }
            name if NEEDLESS.contains(&name) => Ok(Words::new()),
            _ => return Ok(None),
        };
        Ok(Some(done))
    }

    /// Some tools exist for ARM only in a kind that needs no libraries (musl), such as Dioxus'
    /// `dx`. They look for Rust's own helpers under the name of that kind.
    pub(super) fn name_rust_helpers(&self) {
        let versions = format!("{}/.rustup/toolchains", self.place.home());
        let versions = std::fs::read_dir(self.place.seen(&versions));
        for version in versions.into_iter().flatten().flatten() {
            let all = version.path().join("lib/rustlib");
            let name = all.join("aarch64-unknown-linux-musl");
            if all.join("aarch64-unknown-linux-gnu/bin").is_dir() && !name.join("bin").exists() {
                let to = "../aarch64-unknown-linux-gnu/bin";
                let made =
                    std::fs::create_dir_all(&name).and_then(|()| symlink(to, name.join("bin")));
                if let Err(err) = made {
                    log::warn!("Rust's helpers could not get a second name: {err}");
                }
            }
        }
    }

    /// The project is there already, only its parts in other places may be missing.
    async fn check_out(&mut self, with: &Words) -> io::Result<Done> {
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let source = self.place.source();
        let (other, path) = (said("repository"), said("path"));
        let own = to_text(&self.github["repository"]);
        if !other.is_empty() && !other.eq_ignore_ascii_case(&own) {
            let get = r#"cd "$1" && rm -rf "${3:-.other}" &&
                git clone -q --depth 1 ${4:+--branch "$4"} "https://github.com/$2" "${3:-.other}""#;
            self.script(get, &[&source, &other, &path, &said("ref")])
                .await
        } else if !path.is_empty() && path != "." {
            // The steps after it look for the project there.
            let link = r#"cd "$1" && mkdir -p "$(dirname "$2")" && ln -sfnT "$1" "$2""#;
            self.script(link, &[&source, path.trim_end_matches('/')])
                .await
        } else if says_yes(with, "submodules") {
            let get = r#"cd "$1" && git submodule update --init --recursive --depth 1"#;
            self.script(get, &[&source]).await
        } else {
            Ok(Ok(Words::new()))
        }
    }

    /// Files that stay from build to build. They are still here, so it only has to be known
    /// whether they are the right ones.
    async fn cache(&mut self, with: &Words) -> io::Result<Done> {
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let (key, source) = (said("key"), self.place.source());
        let all = said("path");
        let paths = all.lines().map(str::trim);
        let paths = paths.filter(|path| !path.is_empty() && !path.starts_with('!'));
        let paths: Vec<String> = paths.map(|path| self.whole(path)).collect();
        let note = format!("{}/caches/{}", self.place.out, files::number(&all));
        let note = self.place.seen(&note);
        let last = std::fs::read_to_string(&note).unwrap_or_default();
        let is_there = paths
            .iter()
            .all(|path| path.contains('*') || self.place.seen(path).exists());
        let is_same = last == key && is_there;
        if !is_same {
            // Something older is only good if the recipe says so.
            let older = said("restore-keys");
            let mut older = older
                .lines()
                .map(str::trim)
                .filter(|start| !start.is_empty());
            let is_good = !last.is_empty() && older.any(|start| last.starts_with(start));
            let inside = format!("{source}/");
            let old: Vec<&str> = paths.iter().map(String::as_str).collect();
            if !is_good
                && old
                    .iter()
                    .all(|path| path.starts_with(&inside) && !path.contains('*'))
            {
                if let Err(why) = self.script("rm -rf -- \"$@\"", &old).await? {
                    return Ok(Err(why));
                }
            }
            self.kept.push((note, key.clone()));
        }
        let outputs = [
            ("cache-hit", is_same.to_string()),
            ("cache-primary-key", key),
        ];
        let outputs = outputs.map(|(name, value)| (name.to_owned(), json!(value)));
        Ok(Ok(Words::from_iter(outputs)))
    }

    /// `upload-artifact`: files for another job.
    async fn take(&mut self, name: &str, path: &str, with: &Words) -> io::Result<Done> {
        let patterns = path.lines().map(str::trim).filter(|line| !line.is_empty());
        let patterns: Vec<String> = patterns
            .map(|line| match line.strip_prefix('!') {
                Some(line) => format!("!{}", self.whole(line)),
                None => self.whole(line),
            })
            .collect();
        let root = self.place.seen("/");
        let found = files::find(&root, &patterns);
        if found.is_empty() {
            let must_be = with.get("if-no-files-found").map(to_text);
            return Ok(match must_be.as_deref() {
                Some("error") => Err(vec![format!("There is nothing at {path}")]),
                _ => Ok(Words::new()),
            });
        }
        // One folder is handed over with what is in it, several with what they have in common.
        let mut starts = patterns
            .iter()
            .filter(|one| !one.starts_with('!'))
            .map(|pattern| {
                let parts = pattern
                    .split('/')
                    .take_while(|part| !part.contains(['*', '?', '[']));
                parts.collect::<Vec<_>>()
            });
        let mut base = starts.next().unwrap_or_default();
        for start in starts {
            let same = base
                .iter()
                .zip(&start)
                .take_while(|(one, other)| one == other);
            base.truncate(same.count());
        }
        let mut base = base.join("/");
        if self.place.seen(&base).is_file() {
            base.truncate(base.rfind('/').unwrap_or(0));
        }
        let base = if base.is_empty() {
            "/".to_owned()
        } else {
            base
        };
        let seen = self.place.seen(&base);
        let names = found
            .iter()
            .filter_map(|file| file.strip_prefix(&seen).ok());
        let names: Vec<u8> = names
            .flat_map(|name| [name.to_string_lossy().as_bytes(), b"\0"].concat())
            .collect();
        let list = format!("{}/files", self.run_folder());
        std::fs::write(self.place.seen(&list), names)?;
        let to = self.shelf(if name.is_empty() { "artifact" } else { name });
        let copy = r#"rm -rf "$3" && mkdir -p "$3" &&
            tar -C "$1" -chf - --null -T "$2" | tar -C "$3" -xf -"#;
        self.script(copy, &[&base, &list, &to]).await
    }

    /// `download-artifact`: what another job has handed over.
    async fn give(&mut self, with: &Words) -> io::Result<Done> {
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let to = self.whole(&said("path"));
        let name = said("name");
        let mut wanted = vec![(self.shelf(&name), to.clone())];
        if name.is_empty() {
            let pattern = Some(said("pattern")).filter(|pattern| !pattern.is_empty());
            let pattern = pattern.as_deref().unwrap_or("*");
            let is_flat = says_yes(with, "merge-multiple");
            let shelf = std::fs::read_dir(self.place.seen(&self.shelf("")));
            let names = shelf
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name());
            let names = names.map(|name| name.to_string_lossy().into_owned());
            let names = names.filter(|name| files::fits_name(pattern, name));
            let place = |name: &str| {
                if is_flat {
                    to.clone()
                } else {
                    format!("{to}/{name}")
                }
            };
            wanted = names
                .map(|name| (self.shelf(&name), place(&name)))
                .collect();
        }
        for (from, to) in wanted {
            let copy = "mkdir -p \"$2\" && cp -a \"$1/.\" \"$2/\"";
            if let Err(why) = self.script(copy, &[&from, &to]).await? {
                return Ok(Err(why));
            }
        }
        Ok(Ok(Words::from_iter([(
            "download-path".to_owned(),
            Value::String(to),
        )])))
    }

    /// A path of a recipe as a whole one.
    fn whole(&self, path: &str) -> String {
        match path.strip_prefix('~') {
            Some(rest) => self.place.home() + rest.trim_end_matches('/'),
            None => below(&self.place.source(), path),
        }
    }

    /// Where files for other jobs wait.
    fn shelf(&self, name: &str) -> String {
        format!("{}/artifacts/{}", self.place.out, name.replace('/', "-"))
    }

    async fn gradle(&mut self, version: &str) -> io::Result<Done> {
        if matches!(version, "" | "wrapper") {
            return Ok(Ok(Words::new()));
        }
        let get = r#"JAVA=17 GRADLE=$1
            source "$2/own/tools.sh" && gradle_tool && echo "$2/gradle-$1/bin" >> "$GITHUB_PATH""#;
        let tools = self.place.tools.clone();
        self.script(get, &[version, &tools]).await
    }

    /// The real one knows no Flutter for ARM computers.
    async fn flutter(&mut self, [version, file, channel]: [String; 3]) -> io::Result<Done> {
        let get = r#"JAVA=17
            source "$1/own/tools.sh"; cd "$2"; version=${3#v}
            case $4 in
                '') ;;
                *.yaml) version=$(sed -nE 's/^ +flutter: *["'\'']?[>=^ ]*([0-9.]+).*/\1/p' "$4" | head -n 1) ;;
                *) version=$(jq -r '.flutter // .flutterSdkVersion' "$4") ;;
            esac
            case $version in '' | any) version=${5:-stable} ;; esac
            flutter_tool "$version"
            printf '%s\n' "$FLUTTER/bin" "$FLUTTER/mesa" "$HOME/.pub-cache/bin" >> "$GITHUB_PATH"
            echo "FLUTTER_ROOT=$FLUTTER" >> "$GITHUB_ENV""#;
        let (tools, source) = (self.place.tools.clone(), self.place.source());
        self.script(get, &[&tools, &source, &version, &file, &channel])
            .await
    }

    async fn android(&mut self, parts: &[&str]) -> io::Result<Done> {
        if parts.is_empty() {
            return Ok(Ok(Words::new()));
        }
        self.script("sdkmanager \"$@\"", parts).await
    }
}

/// Whether a version of Gradle is a word such as `current`, which means another one each month.
fn is_moving(version: &str) -> bool {
    version != "wrapper" && version.starts_with(char::is_alphabetic)
}

//! Actions that Mesa does by itself. They speak with GitHub's own computers, or they are about
//! an Intel computer.

use std::io;

use serde_json::{json, Value};

use super::expression::to_text;
use super::files;
use super::follow::{says_yes, Done, Follower, Guest, Level, Words};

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
    pub(super) async fn stand_in(
        &mut self,
        uses: &str,
        with: &Words,
        _level: &Level,
        _env: &Words,
    ) -> io::Result<Option<Result<Done, String>>> {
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
                let folder = to_text(&self.around["ANDROID_NDK_HOME"]);
                let mut done = Done::well();
                done.outputs.insert("ndk-path".to_owned(), json!(folder));
                done
            }
            name if NEEDLESS.contains(&name) => Done::well(),
            _ => return Ok(None),
        };
        Ok(Some(Ok(done)))
    }

    /// The project is there already, only its parts in other places may be missing.
    async fn check_out(&mut self, with: &Words) -> io::Result<Done> {
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let source = self.place.source();
        let (other, path) = (said("repository"), said("path"));
        let own = to_text(&self.github["repository"]);
        let is_well = if !other.is_empty() && !other.eq_ignore_ascii_case(&own) {
            let get = r#"cd "$1" && rm -rf "${3:-.other}" &&
                git clone -q --depth 1 ${4:+--branch "$4"} "https://github.com/$2" "${3:-.other}""#;
            self.script(get, &[&source, &other, &path, &said("ref")]).await?
        } else if !path.is_empty() && path != "." {
            // The steps after it look for the project there.
            let link = r#"cd "$1" && mkdir -p "$(dirname "$2")" && ln -sfnT "$1" "$2""#;
            self.script(link, &[&source, path.trim_end_matches('/')]).await?
        } else if says_yes(with, "submodules") {
            let get = r#"cd "$1" && git submodule update --init --recursive --depth 1"#;
            self.script(get, &[&source]).await?
        } else {
            true
        };
        Ok(Done { is_well, outputs: Words::new() })
    }

    /// Files that stay from build to build. They are still here, so it only has to be known
    /// whether they are the right ones.
    async fn cache(&mut self, with: &Words) -> io::Result<Done> {
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let (key, source) = (said("key"), self.place.source());
        let all = said("path");
        let paths = all.lines().map(str::trim);
        let paths = paths.filter(|path| !path.is_empty() && !path.starts_with('!'));
        let paths: Vec<String> = paths.map(|path| absolute(&source, path)).collect();
        let note = format!("{}/caches/{}", self.place.out, files::number(&all));
        let note = self.place.seen(&note);
        let last = std::fs::read_to_string(&note).unwrap_or_default();
        let is_there = paths.iter().all(|path| path.contains('*') || self.place.seen(path).exists());
        let is_same = last == key && is_there;
        if !is_same {
            // Something older is only good if the recipe says so.
            let older = said("restore-keys");
            let mut older = older.lines().map(str::trim).filter(|start| !start.is_empty());
            let is_good = !last.is_empty() && older.any(|start| last.starts_with(start));
            let inside = format!("{source}/");
            let old: Vec<&str> = paths.iter().map(String::as_str).collect();
            if !is_good && old.iter().all(|path| path.starts_with(&inside) && !path.contains('*')) {
                self.script("rm -rf -- \"$@\"", &old).await?;
            }
            self.kept.push((note, key.clone()));
        }
        let mut done = Done::well();
        done.outputs.insert("cache-hit".to_owned(), json!(is_same.to_string()));
        done.outputs.insert("cache-primary-key".to_owned(), Value::String(key));
        Ok(done)
    }

    /// `upload-artifact`: files for another job.
    async fn take(&mut self, name: &str, path: &str, with: &Words) -> io::Result<Done> {
        let source = self.place.source();
        let patterns = path.lines().map(str::trim).filter(|line| !line.is_empty());
        let patterns: Vec<String> = patterns
            .map(|line| match line.strip_prefix('!') {
                Some(line) => format!("!{}", absolute(&source, line)),
                None => absolute(&source, line),
            })
            .collect();
        let root = self.place.seen("/");
        let found = files::find(&root, &patterns);
        let missing = with.get("if-no-files-found").map(to_text);
        if found.is_empty() {
            let is_well = missing.as_deref() != Some("error");
            return Ok(Done { is_well, outputs: Words::new() });
        }
        // One folder is handed over with what is in it, several with what they have in common.
        let mut starts = patterns.iter().filter(|one| !one.starts_with('!')).map(|pattern| {
            let parts = pattern.split('/').take_while(|part| !part.contains(['*', '?', '[']));
            parts.collect::<Vec<_>>()
        });
        let mut base = starts.next().unwrap_or_default();
        for start in starts {
            let same = base.iter().zip(&start).take_while(|(one, other)| one == other);
            base.truncate(same.count());
        }
        let mut base = base.join("/");
        if self.place.seen(&base).is_file() {
            base.truncate(base.rfind('/').unwrap_or(0));
        }
        let base = if base.is_empty() { "/".to_owned() } else { base };
        let seen = self.place.seen(&base);
        let names = found.iter().filter_map(|file| file.strip_prefix(&seen).ok());
        let names: Vec<u8> = names
            .flat_map(|name| [name.to_string_lossy().as_bytes(), b"\0"].concat())
            .collect();
        let list = format!("{}/files", self.run_folder());
        std::fs::write(self.place.seen(&list), names)?;
        let to = self.shelf(if name.is_empty() { "artifact" } else { name });
        let copy = r#"rm -rf "$3" && mkdir -p "$3" &&
            tar -C "$1" -chf - --null -T "$2" | tar -C "$3" -xf -"#;
        let is_well = self.script(copy, &[&base, &list, &to]).await?;
        Ok(Done { is_well, outputs: Words::new() })
    }

    /// `download-artifact`: what another job has handed over.
    async fn give(&mut self, with: &Words) -> io::Result<Done> {
        let said = |word: &str| with.get(word).map(to_text).unwrap_or_default();
        let to = absolute(&self.place.source(), &said("path"));
        let name = said("name");
        let is_well = if name.is_empty() {
            let pattern = Some(said("pattern")).filter(|pattern| !pattern.is_empty());
            let is_flat = says_yes(with, "merge-multiple");
            let shelf = std::fs::read_dir(self.place.seen(&self.shelf("")));
            let names = shelf.into_iter().flatten().flatten().map(|entry| entry.file_name());
            let names = names.map(|name| name.to_string_lossy().into_owned());
            let fits = |name: &String| files::fits_name(pattern.as_deref().unwrap_or("*"), name);
            let mut is_well = true;
            for name in names.filter(fits).collect::<Vec<_>>() {
                let to = if is_flat { to.clone() } else { format!("{to}/{name}") };
                is_well &= self.copy(&self.shelf(&name), &to).await?;
            }
            is_well
        } else {
            self.copy(&self.shelf(&name), &to).await?
        };
        let mut done = Done::well();
        done.is_well = is_well;
        done.outputs.insert("download-path".to_owned(), Value::String(to));
        Ok(done)
    }

    async fn copy(&mut self, from: &str, to: &str) -> io::Result<bool> {
        self.script("mkdir -p \"$2\" && cp -a \"$1/.\" \"$2/\"", &[from, to]).await
    }

    /// Where files for other jobs wait.
    fn shelf(&self, name: &str) -> String {
        format!("{}/artifacts/{}", self.place.out, name.replace('/', "-"))
    }

    async fn android(&mut self, parts: &[&str]) -> io::Result<Done> {
        let is_well = parts.is_empty() || self.script("sdkmanager \"$@\"", parts).await?;
        Ok(Done { is_well, outputs: Words::new() })
    }
}

/// A path of a recipe as a whole one.
fn absolute(source: &str, path: &str) -> String {
    let path = path.trim_start_matches("./").trim_end_matches('/');
    match path.strip_prefix('~') {
        Some(rest) => format!("/root{rest}"),
        None if path.starts_with('/') => path.to_owned(),
        None if path.is_empty() || path == "." => source.to_owned(),
        None => format!("{source}/{path}"),
    }
}

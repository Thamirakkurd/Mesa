//! What Mesa stores, and what of that can go without losing anything.

use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_proto::{ResourcePart, StorageReport};

use crate::devtools::WHISPER_MODELS_DIR;
use crate::tts::TTS_VOICES_DIR;
use crate::ubuntu::{links, ubuntu_archive, ubuntu_ready, ubuntu_rootfs_dir};

/// A phone whose storage is full to the last byte no longer works well.
const SPARE: u64 = 500_000_000;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Free storage where this folder is, and all of it.
pub fn free_and_total(folder: &Path) -> Option<(u64, u64)> {
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut about = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path ends with a zero, and `about` is only read after success.
    let about = unsafe {
        if libc::statvfs(path.as_ptr(), about.as_mut_ptr()) != 0 {
            return None;
        }
        about.assume_init()
    };
    let block = about.f_frsize as u64;
    Some((about.f_bavail as u64 * block, about.f_blocks as u64 * block))
}

/// Whether so many bytes still fit. If not, the text says what is missing.
pub fn check_room(folder: &Path, needed: u64) -> Result<(), String> {
    match free_and_total(folder) {
        Some((free, _)) => fits(free, needed),
        None => Ok(()),
    }
}

fn fits(free: u64, needed: u64) -> Result<(), String> {
    if free >= needed + SPARE {
        return Ok(());
    }
    let megabytes = |bytes: u64| bytes.div_ceil(1_000_000);
    Err(format!(
        "Not enough storage. This needs {} MB, and {} MB are free. Settings, under Storage and memory, shows what can go.",
        megabytes(needed + SPARE),
        free / 1_000_000,
    ))
}

/// The size in a label such as "~148 MB · balanced".
pub fn labelled_mb(label: &str) -> u64 {
    let number = label.trim_start_matches('~').split(' ').next();
    number.and_then(|number| number.parse().ok()).unwrap_or(100)
}

fn children(folder: &Path) -> impl Iterator<Item = PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.path())
}

fn is_older_than(path: &Path, age: Duration) -> bool {
    let changed = path.symlink_metadata().and_then(|about| about.modified());
    changed.is_ok_and(|changed| changed.elapsed().is_ok_and(|since| since > age))
}

/// The names of what is running now, such as "apt-get".
fn running() -> HashSet<String> {
    let mut names = HashSet::new();
    for process in children(Path::new("/proc")) {
        let command = std::fs::read(process.join("cmdline")).unwrap_or_default();
        let command = String::from_utf8_lossy(&command);
        // The program, and the script that it runs.
        for word in command.split(['\0', ' ']).take(3) {
            let name = word.rsplit('/').next().unwrap_or_default();
            names.insert(name.to_owned());
        }
    }
    names
}

/// Files that nothing needs any more. Installers keep what they have downloaded, and
/// download it again should they need it. Nothing of a program that is running now.
/// `all` also takes what only a person should decide about.
fn leftovers(data: &Path, running: &HashSet<String>, all: bool) -> Vec<PathBuf> {
    let ubuntu = ubuntu_rootfs_dir(data);
    let idle = |names: &[&str]| !names.iter().any(|name| running.contains(*name));
    let mut found = Vec::new();
    if idle(&["apt", "apt-get", "dpkg"]) {
        let apt = ubuntu.join("var/cache/apt");
        found.extend(["pkgcache.bin", "srcpkgcache.bin"].map(|name| apt.join(name)));
        let is_package = |path: &PathBuf| path.extension().is_some_and(|end| end == "deb");
        found.extend(children(&apt.join("archives")).filter(is_package));
        found.extend(children(&apt.join("archives/partial")));
    }
    if idle(&["npm", "npx", "npm-cli.js"]) {
        found.push(ubuntu.join("root/.npm/_cacache"));
    }
    if idle(&["pip", "pip3"]) {
        found.push(ubuntu.join("root/.cache/pip"));
    }
    if all {
        if ubuntu_ready(data) {
            found.push(ubuntu_archive(data));
        }
        // An app update that is installed by now, and chats that were handed out.
        for folder in ["updates", "cache/exports"] {
            let old = children(&data.join(folder)).filter(|path| is_older_than(path, DAY));
            found.extend(old);
        }
        // Downloads that stopped on the way and were not continued for a week.
        for folder in [ubuntu.join(MODELS), data.join(SPEECH)] {
            let is_part = |path: &PathBuf| path.extension().is_some_and(|end| end == "part");
            let stale = children(&folder).filter(is_part);
            found.extend(stale.filter(|path| is_older_than(path, 7 * DAY)));
        }
    }
    found.retain(|path| path.symlink_metadata().is_ok());
    found
}

/// Where the parts are, seen from Ubuntu or from Mesa's own folder.
const MODELS: &str = "root/.mesa/models";
const SPEECH: &str = "assistant-speech";

/// Delete what installs left behind. Says how many bytes that were.
pub fn clean(data: &Path, all: bool) -> u64 {
    let mut counter = Counter::default();
    let mut freed = 0;
    for path in leftovers(data, &running(), all) {
        let size = counter.count(&path);
        let gone = match path.is_dir() && !path.is_symlink() {
            true => links::remove_tree(&ubuntu_rootfs_dir(data), &path),
            false => std::fs::remove_file(&path).map(|()| 0),
        };
        freed += gone.map_or(0, |linked| size + linked);
    }
    freed
}

/// What a folder takes on the phone.
pub fn size(folder: &Path) -> u64 {
    Counter::default().count(folder)
}

/// Adds up files. What was counted once does not count again.
#[derive(Default)]
struct Counter {
    seen: HashSet<(u64, u64)>,
}

impl Counter {
    fn count(&mut self, path: &Path) -> u64 {
        let mut total = 0;
        let mut left = vec![path.to_owned()];
        while let Some(path) = left.pop() {
            let Ok(about) = path.symlink_metadata() else {
                continue;
            };
            if !self.seen.insert((about.dev(), about.ino())) {
                continue;
            }
            total += about.blocks() * 512;
            if about.is_dir() {
                left.extend(children(&path));
            }
        }
        total
    }
}

/// Count everything, with the folders `around` as parts of Mesa itself. This looks at
/// every file, so it takes a moment.
pub fn report(data: &Path, around: &[PathBuf]) -> StorageReport {
    let mut counter = Counter::default();
    let mut count = |paths: &[PathBuf]| -> u64 { paths.iter().map(|p| counter.count(p)).sum() };
    let ubuntu = ubuntu_rootfs_dir(data);
    // Folders inside of Ubuntu begin with a slash.
    let guest = |folder: &str| ubuntu.join(folder.trim_start_matches('/'));
    let leftovers = count(&leftovers(data, &running(), true));
    // From the inside to the outside, because everything counts once.
    let parts = [
        ("AI models", "", count(&[guest(MODELS)])),
        (
            "Speech recognition",
            "",
            count(&[data.join(SPEECH), guest(WHISPER_MODELS_DIR)]),
        ),
        ("Voices that speak", "", count(&[guest(TTS_VOICES_DIR)])),
        ("Chats and pictures", "", count(&chats(data))),
        ("Projects", "", count(&[data.join("workspace")])),
        (
            StorageReport::BUILD_TOOLS,
            "",
            count(&[guest(crate::build::TOOLS)]),
        ),
        (
            "Ubuntu",
            "With all tools for the AIs",
            count(std::slice::from_ref(&ubuntu)),
        ),
        (
            "The Ubuntu before",
            "For the way back",
            count(&Vec::from_iter(crate::ubuntu::ubuntu_before(data))),
        ),
        (
            "Programs",
            "Under Tools you can remove each of them",
            count(&[crate::programs::folder(data)]),
        ),
        ("Mesa itself", "", count(&[data.to_owned()]) + count(around)),
    ];
    let mut parts: Vec<ResourcePart> = parts
        .into_iter()
        .filter(|(.., bytes)| *bytes > 0)
        .map(|(name, about, bytes)| ResourcePart {
            name: name.to_owned(),
            about: about.to_owned(),
            bytes,
        })
        .collect();
    parts.sort_by_key(|part| std::cmp::Reverse(part.bytes));
    StorageReport {
        parts,
        leftovers,
        ..StorageReport::default()
    }
}

fn chats(data: &Path) -> Vec<PathBuf> {
    let database = children(data).filter(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.contains(".sqlite3") || name.contains(".db")
    });
    let folders = [
        "workspace/.mesa/attachments",
        "chat-files",
        "pilot",
        "backups",
    ];
    database
        .chain(folders.map(|folder| data.join(folder)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(data: &Path, name: &str) -> PathBuf {
        let path = data.join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
        std::fs::write(&path, vec![1; 10_000]).expect("a file");
        path
    }

    #[test]
    fn a_download_leaves_some_storage_free() {
        assert!(fits(2_000_000_000, 1_500_000_000).is_ok());
        let problem = fits(700_400_000, 464_000_000).expect_err("too little");
        assert!(
            problem.contains("needs 964 MB, and 700 MB are free"),
            "{problem}"
        );
        assert!(free_and_total(Path::new("/")).is_some_and(|(free, all)| free <= all));
        assert_eq!(free_and_total(Path::new("/no/such/folder")), None);
        assert!(check_room(Path::new("/no/such/folder"), u64::MAX / 2).is_ok());
        assert_eq!(labelled_mb("~148 MB · balanced"), 148);
        assert_eq!(labelled_mb("unknown"), 100);
    }

    #[test]
    fn only_leftovers_are_deleted() {
        let folder = tempfile::tempdir().expect("a folder");
        let data = folder.path();
        let gone = [
            "ubuntu/var/cache/apt/archives/git_2.43_arm64.deb",
            "ubuntu/var/cache/apt/archives/partial/half.deb",
            "ubuntu/var/cache/apt/pkgcache.bin",
            "ubuntu/root/.npm/_cacache/content-v2/ab/cd",
            "ubuntu/root/.cache/pip/http-v2/x",
        ]
        .map(|name| put(data, name));
        let kept = [
            "ubuntu/var/cache/apt/archives/lock",
            "ubuntu/var/lib/apt/lists/packages",
            "ubuntu/root/.npm/_npx/server/package.json",
            "ubuntu/root/.mesa/models/a.gguf",
            "ubuntu/root/.mesa/models/b.gguf.part",
            "ubuntu/root/.cache/uv/x",
            "updates/mesa-arm64.apk",
            "workspace/demo/x.deb",
            "mesa.sqlite3",
        ]
        .map(|name| put(data, name));
        let nothing_runs = HashSet::new();
        assert_eq!(leftovers(data, &nothing_runs, true).len(), gone.len());
        // `clean` looks at what really runs here, which may be apt.
        for path in leftovers(data, &nothing_runs, true) {
            assert!(gone.iter().any(|file| file.starts_with(&path)), "{path:?}");
        }
        let busy = HashSet::from(["apt-get".to_owned(), "npm".to_owned()]);
        let left = leftovers(data, &busy, true);
        assert_eq!(left, [data.join("ubuntu/root/.cache/pip")]);
        clean(data, true);
        assert!(kept.iter().all(|path| path.is_file()));
        assert!(!gone[4].exists());
    }

    #[test]
    fn everything_counts_once() {
        let folder = tempfile::tempdir().expect("a folder");
        let data = folder.path();
        let model = put(data, "ubuntu/root/.mesa/models/a.gguf");
        put(data, "ubuntu/usr/bin/git");
        put(data, "mesa.sqlite3");
        put(
            data,
            "chat-files/ses_1/workspace/.mesa/attachments/ses_1/clip.mp4",
        );
        put(data, "workspace/demo/main.rs");
        std::fs::hard_link(&model, data.join("ubuntu/root/again.gguf")).expect("a link");
        let report = report(data, &[]);
        let of = |name: &str| {
            let part = report.parts.iter().find(|part| part.name == name);
            part.map_or(0, |part| part.bytes)
        };
        let all: u64 = report.parts.iter().map(|part| part.bytes).sum();
        assert_eq!(all, Counter::default().count(data));
        for name in ["AI models", "Ubuntu", "Projects", "Chats and pictures"] {
            assert!(of(name) >= 10_000, "{name}: {report:?}");
        }
        assert!(of("AI models") < 30_000);
        assert_eq!((of("Voices that speak"), report.leftovers), (0, 0));
    }
}

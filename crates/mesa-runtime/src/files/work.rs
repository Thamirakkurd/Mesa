//! Copying, moving, renaming and deleting for the Files tab.
//!
//! Only the user reaches this and [`super::pack`]. Models work through tools and shells that see one project, so
//! this is the only way from one project into another.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use mesa_proto::SameName;

use super::tree::{clean_rel, safe_join};

/// Files and folders that lie in one folder of a project.
pub struct Picked {
    pub root: PathBuf,
    pub rel: String,
    pub names: Vec<String>,
}

impl Picked {
    /// The folder they are in, and each of them. A link stands for itself, not for what it
    /// points to.
    pub(super) fn paths(&self) -> Result<Vec<PathBuf>, String> {
        let folder = safe_join(&self.root, &self.rel)?;
        let one = |name: &String| {
            check_name(name)?;
            if name == ".git" && clean_rel(&self.rel).is_empty() {
                return Err("“.git” holds the history of this project and stays".to_owned());
            }
            Ok(folder.join(name))
        };
        self.names.iter().map(one).collect()
    }
}

/// The names that the folder `rel` of the project at `root` already has.
pub fn taken(picked: &Picked, root: &Path, rel: &str) -> Result<Vec<String>, String> {
    let folder = safe_join(root, rel)?;
    let mut names = Vec::new();
    for (from, name) in picked.paths()?.iter().zip(&picked.names) {
        let to = folder.join(name);
        if *from != to && is_there(&to) {
            names.push(name.clone());
        }
    }
    Ok(names)
}

/// Copy or move them into the folder `rel` of the project at `root`. Returns how many.
pub fn bring(
    picked: &Picked,
    root: &Path,
    rel: &str,
    moving: bool,
    same: SameName,
) -> Result<usize, String> {
    let folder = safe_join(root, rel)?;
    if !folder.is_dir() {
        return Err(format!("“{}” is not a folder", clean_rel(rel)));
    }
    let mut count = 0;
    for (from, name) in picked.paths()?.iter().zip(&picked.names) {
        if folder.starts_with(from) {
            return Err(format!("“{name}” cannot go into itself"));
        }
        let mut to = folder.join(name);
        let here = *from == to;
        if here && moving {
            continue;
        }
        if is_there(&to) {
            // A copy beside the file itself can only have another name.
            let same = if here { SameName::KeepBoth } else { same };
            match same {
                SameName::KeepBoth => to = free_name(&to),
                SameName::Ask | SameName::Skip => continue,
                SameName::Replace if from.starts_with(&to) => {
                    return Err(format!("“{name}” cannot replace the folder that it is in"));
                }
                SameName::Replace => {}
            }
        }
        let done = if moving {
            settle(from, &to)
        } else {
            copy(from, &to)
        };
        done.map_err(|err| format!("“{name}”: {err}"))?;
        count += 1;
    }
    Ok(count)
}

pub fn rename(picked: &Picked, name: &str) -> Result<(), String> {
    check_name(name)?;
    for from in picked.paths()? {
        let to = from.with_file_name(name);
        if from == to {
            continue;
        }
        if is_there(&to) {
            return Err(format!("“{name}” is already there"));
        }
        fs::rename(&from, &to).map_err(|err| format!("“{name}”: {err}"))?;
    }
    Ok(())
}

pub fn delete(picked: &Picked) -> Result<(), String> {
    for (path, name) in picked.paths()?.iter().zip(&picked.names) {
        remove(path).map_err(|err| format!("“{name}”: {err}"))?;
    }
    Ok(())
}

pub fn new_folder(root: &Path, rel: &str, name: &str) -> Result<(), String> {
    check_name(name)?;
    let path = safe_join(root, rel)?.join(name);
    if is_there(&path) {
        return Err(format!("“{name}” is already there"));
    }
    fs::create_dir(&path).map_err(|err| format!("“{name}”: {err}"))
}

/// One name, and no path that leads somewhere else.
fn check_name(name: &str) -> Result<(), String> {
    let wrong = name.trim().is_empty() || matches!(name, "." | "..") || name.contains(['/', '\0']);
    if wrong {
        return Err(format!("“{name}” cannot be a name"));
    }
    Ok(())
}

/// Also true for a link that points to nothing.
fn is_there(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// "notes.txt" becomes "notes (2).txt".
fn free_name(path: &Path) -> PathBuf {
    let text = |part: Option<&std::ffi::OsStr>| {
        let part = part.unwrap_or_default();
        part.to_string_lossy().into_owned()
    };
    let (stem, end) = match path.extension() {
        Some(end) if !path.is_dir() => (text(path.file_stem()), format!(".{}", text(Some(end)))),
        _ => (text(path.file_name()), String::new()),
    };
    let mut number = 2;
    loop {
        let next = path.with_file_name(format!("{stem} ({number}){end}"));
        if !is_there(&next) {
            return next;
        }
        number += 1;
    }
}

/// A name in the same folder that nobody uses.
fn spare(path: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".mesa-{}-{number}", std::process::id()))
}

/// The copy gets its name when it is complete, so a full phone leaves no half file behind.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let fresh = spare(to);
    let done = copy_all(from, &fresh).and_then(|()| settle(&fresh, to));
    if done.is_err() {
        let _ = remove(&fresh);
    }
    done
}

fn copy_all(from: &Path, to: &Path) -> io::Result<()> {
    match kind(from)? {
        Kind::File => fs::copy(from, to).map(drop),
        Kind::Link(target) => std::os::unix::fs::symlink(target, to),
        Kind::Folder => {
            fs::create_dir(to)?;
            for entry in fs::read_dir(from)? {
                let entry = entry?;
                copy_all(&entry.path(), &to.join(entry.file_name()))?;
            }
            Ok(())
        }
        Kind::Other => Ok(()),
    }
}

pub(super) enum Kind {
    File,
    Folder,
    /// It is not followed, because it can lead out of the project.
    Link(PathBuf),
    /// The socket of a running program. Reading it would never end.
    Other,
}

pub(super) fn kind(path: &Path) -> io::Result<Kind> {
    let found = fs::symlink_metadata(path)?.file_type();
    if found.is_symlink() {
        let target = fs::read_link(path)?;
        // Under vroot a second name of a file is a link to a hidden one. As a link, both
        // projects would share the file.
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with(".l2s.") {
            return Ok(Kind::File);
        }
        return Ok(Kind::Link(target));
    }
    Ok(if found.is_dir() {
        Kind::Folder
    } else if found.is_file() {
        Kind::File
    } else {
        Kind::Other
    })
}

/// Give `new` the place `to`. What was there goes only after that.
fn settle(new: &Path, to: &Path) -> io::Result<()> {
    if !is_there(to) {
        return fs::rename(new, to);
    }
    let old = spare(to);
    fs::rename(to, &old)?;
    if let Err(err) = fs::rename(new, to) {
        let _ = fs::rename(&old, to);
        return Err(err);
    }
    remove(&old)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::{bring, delete, fs, new_folder, rename, taken, Path, PathBuf, Picked, SameName};

    /// Two projects: `shop` with a file, a folder and a link, and the empty `game`.
    fn projects() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (shop, game) = (dir.path().join("shop"), dir.path().join("game"));
        fs::create_dir_all(shop.join("src/deep")).unwrap();
        fs::create_dir_all(&game).unwrap();
        fs::write(shop.join("a.txt"), "shop").unwrap();
        fs::write(shop.join("src/deep/b.txt"), "deep").unwrap();
        std::os::unix::fs::symlink("a.txt", shop.join("link")).unwrap();
        (dir, shop, game)
    }

    fn pick(root: &Path, rel: &str, names: &[&str]) -> Picked {
        Picked {
            root: root.to_owned(),
            rel: rel.to_owned(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn files_and_folders_go_to_another_project() {
        let (_dir, shop, game) = projects();
        let all = pick(&shop, "", &["a.txt", "src", "link"]);
        assert_eq!(bring(&all, &game, "", false, SameName::Ask), Ok(3));
        assert_eq!(text(game.join("a.txt")), "shop");
        assert_eq!(text(game.join("src/deep/b.txt")), "deep");
        let link = fs::read_link(game.join("link")).unwrap();
        assert_eq!(link, Path::new("a.txt"));
        assert!(shop.join("src/deep/b.txt").exists(), "a copy leaves it");

        new_folder(&game, "", "new").unwrap();
        let one = pick(&shop, "src", &["deep"]);
        assert_eq!(bring(&one, &game, "new", true, SameName::Ask), Ok(1));
        assert_eq!(text(game.join("new/deep/b.txt")), "deep");
        assert!(!shop.join("src/deep").exists());
        assert_eq!(
            fs::read_dir(&game).unwrap().count(),
            4,
            "nothing is left over"
        );
    }

    #[test]
    fn the_same_name_is_the_users_choice() {
        let (_dir, shop, game) = projects();
        fs::write(game.join("a.txt"), "game").unwrap();
        let one = pick(&shop, "", &["a.txt", "src"]);
        assert_eq!(taken(&one, &game, ""), Ok(vec!["a.txt".to_owned()]));

        assert_eq!(bring(&one, &game, "", false, SameName::Skip), Ok(1));
        assert_eq!(text(game.join("a.txt")), "game");
        assert_eq!(bring(&one, &game, "", false, SameName::KeepBoth), Ok(2));
        assert_eq!(text(game.join("a (2).txt")), "shop");
        assert!(game.join("src (2)/deep/b.txt").exists());

        fs::write(game.join("src/old.txt"), "old").unwrap();
        assert_eq!(bring(&one, &game, "", true, SameName::Replace), Ok(2));
        assert_eq!(text(game.join("a.txt")), "shop");
        assert!(!game.join("src/old.txt").exists());
        assert!(!shop.join("a.txt").exists());
    }

    #[test]
    fn in_its_own_folder_a_copy_gets_another_name() {
        let (_dir, shop, _) = projects();
        let one = pick(&shop, "", &["a.txt"]);
        assert_eq!(taken(&one, &shop, ""), Ok(Vec::new()));
        assert_eq!(bring(&one, &shop, "", false, SameName::Ask), Ok(1));
        assert_eq!(text(shop.join("a (2).txt")), "shop");
        assert_eq!(bring(&one, &shop, "", true, SameName::Replace), Ok(0));
        assert_eq!(text(shop.join("a.txt")), "shop");
    }

    #[test]
    fn a_folder_neither_goes_into_itself_nor_replaces_its_own() {
        let (_dir, shop, _) = projects();
        let src = pick(&shop, "", &["src"]);
        assert!(bring(&src, &shop, "src/deep", true, SameName::Ask).is_err());
        fs::create_dir(shop.join("src/src")).unwrap();
        let inner = pick(&shop, "src", &["src"]);
        assert!(bring(&inner, &shop, "", true, SameName::Replace).is_err());
        assert!(shop.join("src/deep/b.txt").exists());
    }

    #[test]
    fn a_second_name_of_a_file_becomes_a_file_of_its_own() {
        let (dir, shop, game) = projects();
        let hidden = dir.path().join(".l2s.a0001");
        fs::write(&hidden, "same").unwrap();
        std::os::unix::fs::symlink(&hidden, shop.join("twin")).unwrap();
        let twin = pick(&shop, "", &["twin"]);
        assert_eq!(bring(&twin, &game, "", false, SameName::Ask), Ok(1));
        fs::write(game.join("twin"), "changed").unwrap();
        assert_eq!(text(shop.join("twin")), "same");
    }

    #[test]
    fn renaming_and_deleting_stay_in_the_folder() {
        let (_dir, shop, _) = projects();
        let one = pick(&shop, "", &["a.txt"]);
        assert!(rename(&one, "src").is_err());
        for wrong in ["", " ", "..", "../game/a.txt"] {
            assert!(rename(&one, wrong).is_err(), "{wrong}");
        }
        rename(&one, "c.txt").unwrap();
        assert_eq!(text(shop.join("c.txt")), "shop");

        fs::write(shop.join("a.txt"), "again").unwrap();
        delete(&pick(&shop, "", &["link", "src"])).unwrap();
        assert_eq!(text(shop.join("a.txt")), "again", "only the link is gone");
        assert!(!shop.join("src").exists() && !shop.join("link").exists());
        assert!(delete(&pick(&shop, "", &["../game"])).is_err());
        assert!(delete(&pick(&shop, "../game", &["a.txt"])).is_err());
        assert!(delete(&pick(&shop, "", &[".git"])).is_err());
        assert!(new_folder(&shop, "", "a.txt").is_err());
    }
}

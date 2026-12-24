//! Files in Ubuntu that have more than one name.
//!
//! Android forbids such hard links to apps. The layer below Ubuntu (vroot or PRoot) therefore keeps
//! the file in the rootfs's `.l2s` folder, and each of its names is a link that leads there:
//! `name` → `.l2s/.l2s.name0001` → `.l2s/.l2s.name0001.0002`. The last number says how many
//! names there are. When Mesa deletes a folder without Ubuntu, it has to count the names
//! down itself, or the files stay behind where nobody sees them.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

/// Where the layer keeps the files that have more than one name.
pub const CHAINS: &str = ".l2s";

/// Delete a folder that programs in Ubuntu have written to. Returns the bytes of linked files
/// that went with it, which are not below `dir` itself.
pub fn remove_tree(rootfs: &Path, dir: &Path) -> io::Result<u64> {
    let mut names = Vec::new();
    let chains = rootfs.join(CHAINS);
    if chains.is_dir() {
        collect(dir, &mut names);
    }
    fs::remove_dir_all(dir)?;
    if names.is_empty() {
        return Ok(0);
    }
    // Programs in Ubuntu change the counts under the same lock.
    let folder = File::open(&chains)?;
    // SAFETY: the descriptor belongs to `folder`, which lives until the end of this function
    // and gives the lock back when it is closed.
    unsafe { libc::flock(folder.as_raw_fd(), libc::LOCK_EX) };
    Ok(names.iter().map(|name| release(&chains.join(name))).sum())
}

/// The chain of every linked file below `dir`.
fn collect(dir: &Path, names: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect(&entry.path(), names),
            Ok(kind) if kind.is_symlink() => {
                names.extend(fs::read_link(entry.path()).ok().and_then(chain_name));
            }
            _ => {}
        }
    }
}

/// The part after `.l2s/`, if the link is a name of a file that is kept there.
fn chain_name(target: PathBuf) -> Option<PathBuf> {
    let name = target.file_name()?;
    let kept = target.parent()?.ends_with(CHAINS) && name.to_str()?.starts_with(".l2s.");
    kept.then(|| name.into())
}

/// One name fewer. The file goes with the last one: returns its size then.
fn release(chain: &Path) -> u64 {
    let Some(file) = fs::read_link(chain).ok().and_then(chain_name) else {
        return 0;
    };
    let file = chain.with_file_name(file);
    let count = file
        .extension()
        .and_then(|count| count.to_str()?.parse::<u32>().ok());
    let Some(count) = count else {
        return 0;
    };
    if count <= 1 {
        let size = fs::metadata(&file).map_or(0, |meta| meta.len());
        let _ = fs::remove_file(chain);
        return fs::remove_file(&file).map_or(0, |()| size);
    }
    let numbered = |end: &str| {
        let mut path = chain.as_os_str().to_owned();
        path.push(end);
        PathBuf::from(path)
    };
    let next = numbered(&format!(".{:04}", count - 1));
    let link = numbered(".mesa");
    if !next.exists() && fs::rename(&file, &next).is_ok() {
        let _ = symlink(&next, &link).and_then(|()| fs::rename(&link, chain));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with these names, as vroot leaves it.
    fn linked(rootfs: &Path, chain: &str, names: &[&Path]) {
        let chain = rootfs.join(CHAINS).join(chain);
        fs::create_dir_all(rootfs.join(CHAINS)).unwrap();
        let file = format!("{}.{:04}", chain.display(), names.len());
        fs::write(&file, "content").unwrap();
        symlink(&file, &chain).unwrap();
        for name in names {
            fs::create_dir_all(name.parent().unwrap()).unwrap();
            symlink(&chain, name).unwrap();
        }
    }

    #[test]
    fn a_deleted_folder_takes_its_linked_files_along() {
        let dir = tempfile::tempdir().unwrap();
        let (rootfs, project) = (dir.path().join("ubuntu"), dir.path().join("project"));
        let (object, copy) = (project.join(".git/objects/ab/cdef"), project.join("b/copy"));
        let outside = rootfs.join("root/kept");
        linked(&rootfs, ".l2s.object.1a0001", &[&object]);
        linked(
            &rootfs,
            ".l2s.both.2b0001",
            &[&copy, &project.join("other")],
        );
        linked(
            &rootfs,
            ".l2s.shared.3c0001",
            &[&project.join("in"), &outside],
        );
        symlink("/nowhere/.l2s.odd", project.join("plain")).unwrap();

        let freed = remove_tree(&rootfs, &project).unwrap();
        assert_eq!(freed, 2 * "content".len() as u64);
        assert!(!project.exists());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "content");
        let mut left: Vec<_> = fs::read_dir(rootfs.join(CHAINS))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [".l2s.shared.3c0001", ".l2s.shared.3c0001.0001"]);
    }

    #[test]
    fn a_folder_without_such_files_is_just_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("src/a"), "a").unwrap();
        assert_eq!(
            remove_tree(&dir.path().join("ubuntu"), &project).unwrap(),
            0
        );
        assert!(!project.exists());
    }
}

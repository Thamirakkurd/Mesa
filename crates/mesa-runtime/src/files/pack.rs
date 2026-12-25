//! Getting files of a project onto the phone.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::work::{kind, Kind, Picked};

/// Put them into the folder `out`: one file as it is, anything else as a zip. `project` is the
/// name of a zip with several files.
pub fn pack(picked: &Picked, out: &Path, project: &str) -> Result<PathBuf, String> {
    let paths = picked.paths()?;
    let failed = |err: io::Error| format!("It could not be saved: {err}");
    fs::create_dir_all(out).map_err(failed)?;
    let title: &str = match picked.names.as_slice() {
        [name] => name,
        _ => project,
    };
    if let [path] = paths.as_slice() {
        match kind(path).map_err(failed)? {
            Kind::File => {
                let to = out.join(title);
                let _ = fs::remove_file(&to);
                fs::copy(path, &to).map_err(failed)?;
                return Ok(to);
            }
            Kind::Link(_) => return Err(format!("“{title}” is only a link")),
            Kind::Folder | Kind::Other => {}
        }
    }
    let to = out.join(format!("{title}.zip"));
    let done = File::create(&to).and_then(|file| {
        let mut zip = ZipWriter::new(file);
        for (path, name) in paths.iter().zip(&picked.names) {
            add(&mut zip, path, name)?;
        }
        zip.finish()?;
        Ok(())
    });
    if done.is_err() {
        let _ = fs::remove_file(&to);
    }
    done.map_err(failed)?;
    Ok(to)
}

/// `name` is the path inside the zip. Links stay out of it: they can lead out of the project.
fn add(zip: &mut ZipWriter<File>, path: &Path, name: &str) -> io::Result<()> {
    let options = SimpleFileOptions::default();
    match kind(path)? {
        Kind::File => {
            let mut file = File::open(path)?;
            let huge = file.metadata()?.len() > u64::from(u32::MAX);
            zip.start_file(name, options.large_file(huge))?;
            io::copy(&mut file, zip)?;
        }
        Kind::Folder => {
            zip.add_directory(name, options)?;
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let inside = format!("{name}/{}", entry.file_name().to_string_lossy());
                add(zip, &entry.path(), &inside)?;
            }
        }
        Kind::Link(_) | Kind::Other => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{fs, pack, File, Picked};

    #[test]
    fn one_file_stays_a_file_and_the_rest_becomes_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        let (shop, out) = (dir.path().join("shop"), dir.path().join("out"));
        fs::create_dir_all(shop.join("src/deep")).unwrap();
        fs::write(shop.join("a.txt"), "shop").unwrap();
        fs::write(shop.join("src/deep/b.txt"), "deep").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", shop.join("src/link")).unwrap();
        let pick = |rel: &str, names: &[&str]| Picked {
            root: shop.clone(),
            rel: rel.to_owned(),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        };

        let file = pack(&pick("", &["a.txt"]), &out, "shop").unwrap();
        assert_eq!(file, out.join("a.txt"));
        assert_eq!(fs::read_to_string(file).unwrap(), "shop");
        assert!(pack(&pick("src", &["link"]), &out, "shop").is_err());

        let both = pack(&pick("", &["a.txt", "src"]), &out, "shop").unwrap();
        assert_eq!(both, out.join("shop.zip"));
        let mut zip = zip::ZipArchive::new(File::open(both).unwrap()).unwrap();
        let text = std::io::read_to_string(zip.by_name("src/deep/b.txt").unwrap()).unwrap();
        assert_eq!(text, "deep");
        assert!(zip.by_name("src/link").is_err());
        let folder = pack(&pick("", &["src"]), &out, "shop").unwrap();
        assert_eq!(folder, out.join("src.zip"));
    }
}

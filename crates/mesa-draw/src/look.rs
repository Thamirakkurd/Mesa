//! Fonts and pictures of an app, written into its styles, because a design loads nothing.

use std::fs;
use std::path::{Path, PathBuf};

/// Bigger files are left out.
const MOST_BYTES: u64 = 3_000_000;

/// `styles` with the files that `url(…)` names.
pub fn with_files(styles: &str, from: &Path, home: &Path) -> String {
    let mut all = String::with_capacity(styles.len());
    let mut rest = styles;
    while let Some(at) = rest.find("url(") {
        let (before, after) = rest.split_at(at + 4);
        all.push_str(before);
        let end = after.find(')').unwrap_or(after.len());
        let path = after[..end].trim().trim_matches(['"', '\'']);
        let dir = from.parent().unwrap_or(home);
        let data = find(path, dir, home).and_then(|file| as_data(&file));
        match data {
            Some(data) => all.push_str(&data),
            None => all.push_str(&after[..end]),
        }
        rest = &after[end..];
    }
    all.push_str(rest);
    all
}

/// The file that `path` means: beside `dir`, from the start of the app, or the only one with
/// this name.
pub fn find(path: &str, dir: &Path, home: &Path) -> Option<PathBuf> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    if path.is_empty() || path.contains(':') || path.contains("..") {
        return None;
    }
    let short = path.trim_start_matches('/');
    let near = [
        dir.join(short),
        home.join(short),
        home.join("public").join(short),
    ];
    if let Some(found) = near.into_iter().find(|file| file.is_file()) {
        return Some(found);
    }
    let name = Path::new(short).file_name()?;
    search(home, name, 5)
}

fn search(dir: &Path, name: &std::ffi::OsStr, deep: usize) -> Option<PathBuf> {
    let entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    let here = entries
        .iter()
        .find(|path| path.file_name() == Some(name) && path.is_file());
    if let Some(found) = here {
        return Some(found.clone());
    }
    let folders = entries.iter().filter(|path| {
        let hidden = path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.'));
        !hidden && !path.ends_with("target") && !path.ends_with("node_modules") && path.is_dir()
    });
    if deep == 0 {
        return None;
    }
    folders
        .into_iter()
        .find_map(|folder| search(folder, name, deep - 1))
}

/// A file as a `data:` address.
pub fn as_data(file: &Path) -> Option<String> {
    let ending = file.extension()?.to_string_lossy().to_lowercase();
    let kind = match &*ending {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => return None,
    };
    if fs::metadata(file).ok()?.len() > MOST_BYTES {
        return None;
    }
    Some(data_of(kind, &fs::read(file).ok()?))
}

/// Bytes as a `data:` address.
pub fn data_of(kind: &str, bytes: &[u8]) -> String {
    format!("data:{kind};base64,{}", base64(bytes))
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut all = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let three = part
            .iter()
            .fold(0u32, |sum, byte| (sum << 8) | u32::from(*byte));
        let three = three << (8 * (3 - part.len()));
        for at in 0..4 {
            if at <= part.len() {
                let sign = (three >> (18 - 6 * at)) & 63;
                all.push(char::from(SIGNS[sign as usize]));
            } else {
                all.push('=');
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_with_every_length() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b""), "");
    }
}

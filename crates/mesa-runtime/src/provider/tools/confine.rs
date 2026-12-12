//! Guest path confinement for the built-in tools.

use super::*;

/// Confine one model-supplied path to the project root.
///
/// Absolute paths must already live under `guest_cwd` (`/workspace/<project>`
/// on the guest, or the host twin under the Direct test launcher); relative
/// paths are normalised segment by segment. Any `..` that would climb above
/// the root is rejected instead of silently clamped.
pub fn confine_path(guest_cwd: &str, raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(".".to_owned());
    }
    if raw.contains('\0') {
        return Err("path contains a NUL byte".to_owned());
    }
    let root = guest_cwd.trim_end_matches('/');
    let relative = if raw.starts_with('/') {
        if raw == root {
            ""
        } else {
            match raw
                .strip_prefix(root)
                .and_then(|tail| tail.strip_prefix('/'))
            {
                Some(tail) => tail,
                None => {
                    return Err(format!("path '{raw}' is outside the project workspace"));
                }
            }
        }
    } else {
        raw
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(format!("path '{raw}' escapes the project workspace"));
                }
            }
            segment => segments.push(segment),
        }
    }
    if segments.is_empty() {
        Ok(".".to_owned())
    } else {
        Ok(segments.join("/"))
    }
}

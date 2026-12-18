//! Host-side file tools: list, read, grep, write and edit.

use super::*;

/// `list_dir`: immediate host entries, sorted, directories suffixed `/`.
pub(super) fn tool_list_dir(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let raw = optional_str(&call.arguments, "path").unwrap_or_default();
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let dir = match host_path(workspace, &rel) {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let read = match fs::read_dir(&dir) {
        Ok(read) => read,
        Err(reason) => return err(call, format!("cannot list '{rel}': {reason}")),
    };
    let mut lines: Vec<String> = Vec::new();
    for entry in read {
        let entry = match entry {
            Ok(entry) => entry,
            Err(reason) => return err(call, format!("cannot list '{rel}': {reason}")),
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".mesa" {
            continue;
        }
        // `file_type()` comes from the directory entry itself: a symlink to a
        // directory must not be listed as one (it is not followed).
        if entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            lines.push(format!("{name}/"));
        } else {
            lines.push(name);
        }
    }
    if lines.is_empty() {
        return ok(call, "(empty)".to_owned());
    }
    lines.sort();
    let truncated = lines.len() > MAX_LISTING_ENTRIES;
    lines.truncate(MAX_LISTING_ENTRIES);
    if truncated {
        lines.push(format!("[truncated at {MAX_LISTING_ENTRIES} entries]"));
    }
    ok(call, lines.join("\n"))
}

/// Read one confined host file's bytes, bounded at [`MAX_FILE_BYTES`].
pub(super) fn read_host_bytes(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
) -> Result<Vec<u8>, ToolResultData> {
    let target = host_path(workspace, rel).map_err(|reason| err(call, reason))?;
    let meta = fs::metadata(&target)
        .map_err(|reason| err(call, format!("cannot read '{rel}': {reason}")))?;
    if !meta.is_file() {
        return Err(err(call, format!("'{rel}' is not a file")));
    }
    if meta.len() > MAX_FILE_BYTES as u64 {
        return Err(err(call, "file exceeds the 1 MiB tool limit"));
    }
    let file = fs::File::open(&target)
        .map_err(|reason| err(call, format!("cannot read '{rel}': {reason}")))?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|reason| err(call, format!("cannot read '{rel}': {reason}")))?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(err(call, "file exceeds the 1 MiB tool limit"));
    }
    Ok(bytes)
}

/// Decode host file bytes as UTF-8 text; binary content is a tool error the
/// model can read and work around (the old lossy decode silently mangled it).
pub(super) fn decode_host_text(
    call: &ParsedToolCall,
    bytes: Vec<u8>,
) -> Result<String, ToolResultData> {
    if bytes.contains(&0) {
        return Err(err(call, "file is binary or not valid UTF-8 text"));
    }
    String::from_utf8(bytes).map_err(|_| err(call, "file is binary or not valid UTF-8 text"))
}

/// `read_file`: host read bounded as a whole before truncation.
pub(super) fn tool_read_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let raw = match required_str(&call.arguments, "path") {
        Ok(raw) => raw,
        Err(reason) => return err(call, reason),
    };
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let bytes = match read_host_bytes(call, workspace, &rel) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let text = match decode_host_text(call, bytes) {
        Ok(text) => text,
        Err(result) => return result,
    };
    match slice_line_range(call, &text) {
        Ok(view) => ok(call, view),
        Err(result) => result,
    }
}

/// Optional `start_line`/`end_line` window of `read_file` (1-based,
/// inclusive, clamped to the file). No arguments returns the whole text;
/// an inverted range is a tool error the model can correct.
pub(super) fn slice_line_range(
    call: &ParsedToolCall,
    text: &str,
) -> Result<String, ToolResultData> {
    let start_arg = call.arguments.get("start_line").and_then(Value::as_u64);
    let end_arg = call.arguments.get("end_line").and_then(Value::as_u64);
    if start_arg.is_none() && end_arg.is_none() {
        return Ok(text.to_owned());
    }
    let lines: Vec<&str> = text.lines().collect();
    // Reject impossible windows before clamping: clamping would silently
    // turn `end_line=0` or an inverted range into a plausible-looking slice.
    if end_arg == Some(0) {
        return Err(err(call, "end_line must be >= 1"));
    }
    if let (Some(start), Some(end)) = (start_arg, end_arg) {
        if end < start {
            return Err(err(call, "end_line must be >= start_line"));
        }
    }
    let start = usize::try_from(start_arg.unwrap_or(1))
        .unwrap_or(usize::MAX)
        .max(1);
    let end = usize::try_from(end_arg.unwrap_or(lines.len() as u64))
        .unwrap_or(usize::MAX)
        .min(lines.len());
    if start > lines.len() || lines.is_empty() || end == 0 {
        return Ok(String::new());
    }
    let selected = &lines[start - 1..end];
    if selected.is_empty() {
        return Ok(String::new());
    }
    let mut view = selected.join("\n");
    if end < lines.len() || text.ends_with('\n') {
        view.push('\n');
    }
    Ok(view)
}

/// `grep_search`: pure-Rust recursive fixed-string search over host text.
///
/// Walks the confined start path, skipping `.git`, `node_modules` and
/// `target` directories, symlinks, binary files and files over the read
/// cap. Matches render as `path:line: text` (project-relative), capped at
/// [`MAX_GREP_MATCHES`]; the set's output cap compacts the result as usual.
pub(super) fn tool_grep_search(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let pattern = match required_str(&call.arguments, "pattern") {
        Ok(pattern) => pattern,
        Err(reason) => return err(call, reason),
    };
    let raw = optional_str(&call.arguments, "path").unwrap_or_default();
    let rel = match confined_arg(call, workspace, &raw) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let start = match host_path(workspace, &rel) {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let meta = match fs::metadata(&start) {
        Ok(meta) => meta,
        Err(reason) => return err(call, format!("cannot search '{rel}': {reason}")),
    };
    let mut matches: Vec<String> = Vec::new();
    if meta.is_file() {
        grep_file(&start, &rel, &pattern, &mut matches);
    } else if meta.is_dir() {
        let prefix = if rel == "." {
            String::new()
        } else {
            rel.clone()
        };
        grep_dir(&start, &prefix, &pattern, &mut matches, 0);
    } else {
        return err(call, format!("'{rel}' is not a file or directory"));
    }
    if matches.is_empty() {
        ok(call, "(no matches)".to_owned())
    } else {
        ok(call, matches.join("\n"))
    }
}

/// Recursive grep walk; returns true once the match cap stops the walk.
/// Entries are visited in name order so results are deterministic, and
/// symlinks are never followed (the confined start may itself resolve
/// through one, which `safe_join` already verified stays inside).
pub(super) fn grep_dir(
    dir: &Path,
    prefix: &str,
    pattern: &str,
    matches: &mut Vec<String>,
    depth: usize,
) -> bool {
    if depth > 64 {
        return false;
    }
    let mut entries: Vec<fs::DirEntry> = match fs::read_dir(dir) {
        Ok(read) => read.filter_map(Result::ok).collect(),
        Err(_) => return false,
    };
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if matches.len() >= MAX_GREP_MATCHES {
            return true;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if file_type.is_dir() {
            if GREP_SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            if grep_dir(&entry.path(), &rel_path, pattern, matches, depth + 1) {
                return true;
            }
        } else if file_type.is_file() {
            grep_file(&entry.path(), &rel_path, pattern, matches);
        }
    }
    false
}

/// Search one host file line by line, appending `path:line: text` matches
/// until the cap. Binary (NUL-bearing or non-UTF-8) and oversized files are
/// skipped silently, mirroring `grep` refusing to treat them as text.
pub(super) fn grep_file(path: &Path, rel_path: &str, pattern: &str, matches: &mut Vec<String>) {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(_) => return,
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
        return;
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return,
    };
    if bytes.contains(&0) {
        return;
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return,
    };
    for (index, line) in text.lines().enumerate() {
        if line.contains(pattern) {
            matches.push(format!("{rel_path}:{}: {line}", index + 1));
            if matches.len() >= MAX_GREP_MATCHES {
                return;
            }
        }
    }
}

/// Write bytes to one confined host file atomically (temp file + rename).
///
/// Parents are created inside the project root, then the target is
/// re-confined through `safe_join` so a pre-planted symlink component can
/// never redirect the write. The temp file lives in the target directory,
/// is created exclusively, fsynced, given the previous file's permissions
/// when it had any, and renamed over the target.
pub(super) fn write_host_file(
    call: &ParsedToolCall,
    workspace: &ToolWorkspace,
    rel: &str,
    bytes: &[u8],
) -> Result<(), ToolResultData> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(err(call, "content exceeds the 1 MiB tool limit"));
    }
    let root = workspace.host_project_dir();
    fs::create_dir_all(&root)
        .map_err(|reason| err(call, format!("cannot create project folder: {reason}")))?;
    let target = host_path(workspace, rel).map_err(|reason| err(call, reason))?;
    if target.is_dir() {
        return Err(err(call, "path is a directory"));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|reason| err(call, format!("cannot create folder for '{rel}': {reason}")))?;
    }
    let target = host_path(workspace, rel).map_err(|reason| err(call, reason))?;
    if target.is_dir() {
        return Err(err(call, "path is a directory"));
    }
    write_atomic(&target, bytes)
        .map_err(|reason| err(call, format!("cannot write '{rel}': {reason}")))?;
    Ok(())
}

/// Temp-file-plus-rename write; see [`write_host_file`] for the confinement
/// contract. Retries exclusively-created temp names a few times so a stale
/// temp from a crashed write can never block a later one.
pub(super) fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let missing = || io::Error::new(io::ErrorKind::InvalidInput, "target has no parent");
    let dir = target.parent().ok_or_else(missing)?;
    let name = target
        .file_name()
        .ok_or_else(missing)?
        .to_string_lossy()
        .into_owned();
    let mut last_err: Option<io::Error> = None;
    for _ in 0..16 {
        let temp = dir.join(format!(
            ".{name}.mesa-tmp-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(reason) if reason.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(reason) => return Err(reason),
        };
        let written = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if let Err(reason) = written {
            let _ = fs::remove_file(&temp);
            return Err(reason);
        }
        if let Ok(meta) = fs::metadata(target) {
            let _ = fs::set_permissions(&temp, meta.permissions());
        }
        match fs::rename(&temp, target) {
            Ok(()) => return Ok(()),
            Err(reason) => {
                last_err = Some(reason);
                let _ = fs::remove_file(&temp);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a temporary file",
        )
    }))
}

/// `write_file`: confined atomic host write.
pub(super) fn tool_write_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let path = match required_str(&call.arguments, "path") {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let content = match required_str(&call.arguments, "content") {
        Ok(content) => content,
        Err(reason) => return err(call, reason),
    };
    let rel = match confined_arg(call, workspace, &path) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    if rel == "." {
        return err(call, "path is a directory");
    }
    match write_host_file(call, workspace, &rel, content.as_bytes()) {
        Ok(()) => ok(call, format!("wrote {rel} ({} bytes)", content.len())),
        Err(result) => result,
    }
}

/// `edit_file`: host read, exact Rust replacement, host rewrite.
///
/// Replacement semantics are unchanged from the guest implementation: an
/// exact `old_string` match is required, `replace_all` rewrites every
/// occurrence, otherwise only the first occurrence is replaced.
pub(super) fn tool_edit_file(call: &ParsedToolCall, workspace: &ToolWorkspace) -> ToolResultData {
    let path = match required_str(&call.arguments, "path") {
        Ok(path) => path,
        Err(reason) => return err(call, reason),
    };
    let old = match required_str(&call.arguments, "old_string") {
        Ok(old) => old,
        Err(reason) => return err(call, reason),
    };
    let new = match required_str(&call.arguments, "new_string") {
        Ok(new) => new,
        Err(reason) => return err(call, reason),
    };
    if old.is_empty() {
        return err(call, "old_string must not be empty");
    }
    let rel = match confined_arg(call, workspace, &path) {
        Ok(rel) => rel,
        Err(result) => return result,
    };
    let original_bytes = match read_host_bytes(call, workspace, &rel) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let original = match decode_host_text(call, original_bytes) {
        Ok(text) => text,
        Err(result) => return result,
    };
    let replace_all = call
        .arguments
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let edited = if replace_all {
        if !original.contains(&old) {
            return err(call, format!("old_string not found in {rel}"));
        }
        original.replace(&old, &new)
    } else {
        match original.find(&old) {
            Some(_) => original.replacen(&old, &new, 1),
            None => return err(call, format!("old_string not found in {rel}")),
        }
    };
    match write_host_file(call, workspace, &rel, edited.as_bytes()) {
        Ok(()) => ok(call, format!("edited {rel}")),
        Err(result) => result,
    }
}

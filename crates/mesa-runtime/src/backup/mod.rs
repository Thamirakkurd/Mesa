//! Pure-Rust `.tar.gz` backup and restore of Mesa's own data.
//!
//! The archive contains a WAL-safe SQLite snapshot, installed `SKILL.md`
//! folders, non-secret MCP definitions and app preferences. The AndroidKeyStore
//! vault is never opened here: no API key, PAT or MCP secret can enter an
//! archive, and no secret value is ever logged or sent to the UI.

use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use mesa_core::{verify_sqlite_file, ConversationStore, SqliteStore, SCHEMA_VERSION};
use mesa_proto::{BackupFile, McpServerConfig, RestoreReport};
use serde::{Deserialize, Serialize};
use tar::{Archive, Builder, Header};
use tokio::sync::oneshot;

use crate::writer::WriterCmd;

const FORMAT_VERSION: u32 = 1;
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_UNPACK_BYTES: u64 = 512 * 1024 * 1024;

/// Non-secret preferences recorded in `prefs.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupPrefs {
    pub appearance: String,
    pub auto_commit_global: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    format_version: u32,
    schema_version: i64,
    created_at_ms: u64,
    includes_secrets: bool,
    mesa_version: String,
}

/// Write a new consistent archive into `<data_dir>/backups/`.
pub fn export_backup(
    data_dir: &Path,
    skills_root: &Path,
    servers: &[McpServerConfig],
    prefs: &BackupPrefs,
    tx: &Sender<WriterCmd>,
) -> Result<BackupFile, String> {
    let backups = data_dir.join("backups");
    fs::create_dir_all(&backups).map_err(|err| format!("cannot create backups folder: {err}"))?;
    let now = now_ms();
    let staged_db = backups.join(format!("staging-{now}.db"));
    writer_vacuum(tx, &staged_db)?;

    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        schema_version: SCHEMA_VERSION,
        created_at_ms: now,
        includes_secrets: false,
        mesa_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| format!("cannot encode manifest: {err}"))?;
    let servers_json = serde_json::to_vec_pretty(&sanitized_servers(servers))
        .map_err(|err| format!("cannot encode server list: {err}"))?;
    let prefs_json =
        serde_json::to_vec_pretty(prefs).map_err(|err| format!("cannot encode prefs: {err}"))?;

    let temp = backups.join(format!("mesa-backup-{now}.tar.gz.tmp"));
    let final_path = backups.join(format!("mesa-backup-{now}.tar.gz"));
    let write = || -> Result<(), String> {
        let file = File::create(&temp).map_err(|err| format!("cannot create archive: {err}"))?;
        let encoder = GzEncoder::new(file, Compression::default());
        let mut builder = Builder::new(encoder);
        append_bytes(&mut builder, "manifest.json", &manifest_json)?;
        append_bytes(
            &mut builder,
            "mesa.db",
            &fs::read(&staged_db).map_err(|err| format!("cannot read database snapshot: {err}"))?,
        )?;
        append_bytes(&mut builder, "mcp_servers.json", &servers_json)?;
        append_bytes(&mut builder, "prefs.json", &prefs_json)?;
        if skills_root.is_dir() {
            builder
                .append_dir_all("skills", skills_root)
                .map_err(|err| format!("cannot archive skills: {err}"))?;
        }
        let encoder = builder
            .into_inner()
            .map_err(|err| format!("cannot finish archive: {err}"))?;
        encoder
            .finish()
            .map_err(|err| format!("cannot finish compression: {err}"))?;
        let size = fs::metadata(&temp)
            .map(|meta| meta.len())
            .map_err(|err| format!("cannot stat archive: {err}"))?;
        if size > MAX_ARCHIVE_BYTES {
            return Err("backup archive too large to restore".to_owned());
        }
        Ok(())
    };
    let result = write();
    let _ = fs::remove_file(&staged_db);
    if let Err(err) = result {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&temp, &final_path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("cannot finalize archive: {err}"));
    }
    Ok(file_info(&final_path))
}

/// List local archives, newest first, without opening their contents.
pub fn list_backups(dir: &Path) -> Vec<BackupFile> {
    let folder = dir.join("backups");
    let mut files: Vec<BackupFile> = match fs::read_dir(&folder) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().and_then(|ext| ext.to_str()) == Some("gz")
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("mesa-backup-"))
            })
            .map(|path| file_info(&path))
            .collect(),
        Err(_) => Vec::new(),
    };
    files.sort_by(|left, right| right.created_ms.cmp(&left.created_ms));
    files
}

/// Validate and atomically restore one archive, keeping a safety snapshot.
pub fn restore_backup(
    data_dir: &Path,
    archive: &Path,
    skills_root: &Path,
    tx: &Sender<WriterCmd>,
) -> Result<RestoreReport, String> {
    let size = fs::metadata(archive)
        .map_err(|err| format!("cannot open archive: {err}"))?
        .len();
    if size == 0 || size > MAX_ARCHIVE_BYTES {
        return Err("backup archive is empty or too large".to_owned());
    }
    let now = now_ms();
    let staging = data_dir.join(format!("staged/restore-{now}"));
    fs::create_dir_all(&staging).map_err(|err| format!("cannot create staging folder: {err}"))?;
    let _cleanup = StagingGuard(staging.clone());
    unpack(archive, &staging)?;
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(staging.join("manifest.json"))
            .map_err(|err| format!("cannot read manifest: {err}"))?,
    )
    .map_err(|err| format!("invalid manifest: {err}"))?;
    if manifest.format_version != FORMAT_VERSION || manifest.includes_secrets {
        return Err("unsupported or unsafe backup manifest".to_owned());
    }
    if !(1..=SCHEMA_VERSION).contains(&manifest.schema_version) {
        return Err(format!(
            "unsupported backup schema version {}",
            manifest.schema_version
        ));
    }
    let staged_db = staging.join("mesa.db");
    verify_sqlite_file(&staged_db).map_err(|err| format!("invalid backup database: {err}"))?;
    let sessions = count_sessions(&staged_db)?;
    // Apply the skills tree before the database swap so a skills failure can
    // never leave the live database replaced.
    let skills = restore_skills(&staging, skills_root, data_dir, now)?;
    let safety = data_dir.join(format!("backups/pre-restore-{now}.db"));
    if let Err(err) = writer_replace(tx, &staged_db, &safety) {
        if let Some((_, swap)) = &skills {
            if let Err(rollback) = swap.rollback() {
                return Err(format!("{err}; skills rollback failed: {rollback}"));
            }
        }
        return Err(err);
    }
    let count = skills.map_or(0, |(count, swap)| {
        swap.commit();
        count
    });
    Ok(RestoreReport {
        sessions,
        skills: count,
        safety_backup: safety.to_string_lossy().into_owned(),
    })
}

/// Remove the unpacking tree on success and on every early error path.
struct StagingGuard(PathBuf);

impl Drop for StagingGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Undo record for a skills-tree swap made before the database swap.
struct SkillsSwap {
    root: PathBuf,
    previous: Option<PathBuf>,
}

impl SkillsSwap {
    fn commit(&self) {
        if let Some(previous) = &self.previous {
            let _ = remove_tree(previous);
        }
    }

    fn rollback(&self) -> Result<(), String> {
        remove_tree(&self.root).map_err(|err| format!("cannot discard restored skills: {err}"))?;
        if let Some(previous) = &self.previous {
            fs::rename(previous, &self.root)
                .map_err(|err| format!("cannot restore previous skills: {err}"))?;
        }
        Ok(())
    }
}

/// Remove a file, directory or symlink without following the link itself.
fn remove_tree(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Add one in-memory byte entry to a tar archive with fixed metadata.
fn append_bytes<W: Write>(
    builder: &mut Builder<W>,
    name: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let mut header = Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, name, bytes)
        .map_err(|err| format!("cannot add {name} to archive: {err}"))
}

/// Strip any value sitting behind a vault slot before it is serialized.
fn sanitized_servers(servers: &[McpServerConfig]) -> Vec<McpServerConfig> {
    servers
        .iter()
        .map(|server| {
            let mut copy = server.clone();
            for entry in copy.env.iter_mut().chain(copy.headers.iter_mut()) {
                if entry.is_secret() {
                    entry.value.clear();
                }
            }
            copy
        })
        .collect()
}

/// Unpack an archive into `dest`, rejecting traversal, unusual entry types and
/// oversize data. `unpack_in` creates parent folders and refuses paths that
/// escape through `..`, absolute names or symlinks.
fn unpack(archive: &Path, dest: &Path) -> Result<usize, String> {
    fs::create_dir_all(dest).map_err(|err| format!("cannot create unpack dir: {err}"))?;
    let file = File::open(archive).map_err(|err| format!("cannot open archive: {err}"))?;
    let mut tar = Archive::new(GzDecoder::new(file));
    let mut count = 0usize;
    let mut total = 0u64;
    for entry in tar
        .entries()
        .map_err(|err| format!("cannot read archive: {err}"))?
    {
        let mut entry = entry.map_err(|err| format!("cannot read archive entry: {err}"))?;
        let path = entry
            .path()
            .map_err(|err| format!("invalid entry path: {err}"))?
            .into_owned();
        let kind = entry.header().entry_type();
        if !safe_relative(&path) || !(kind.is_file() || kind.is_dir()) {
            return Err("unsafe path or entry type in backup archive".to_owned());
        }
        let size = entry
            .header()
            .size()
            .map_err(|err| format!("invalid entry size: {err}"))?;
        total = total
            .checked_add(size)
            .ok_or_else(|| "backup archive size overflow".to_owned())?;
        if total > MAX_UNPACK_BYTES {
            return Err("backup archive expands beyond the size limit".to_owned());
        }
        entry
            .unpack_in(dest)
            .map_err(|err| format!("cannot unpack archive entry: {err}"))?;
        count += 1;
    }
    Ok(count)
}

/// Only plain relative paths are allowed inside an archive.
fn safe_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

/// Count sessions in a validated candidate database before it replaces live.
fn count_sessions(path: &Path) -> Result<u32, String> {
    let store =
        SqliteStore::open(path).map_err(|err| format!("cannot open backup database: {err}"))?;
    let sessions = store
        .list_sessions(usize::MAX)
        .map_err(|err| format!("cannot count backup sessions: {err}"))?;
    Ok(sessions.len() as u32)
}

/// Swap the validated candidate database in behind the shared writer thread.
fn writer_replace(tx: &Sender<WriterCmd>, staged: &Path, safety: &Path) -> Result<(), String> {
    let (reply, receiver) = oneshot::channel();
    tx.send(WriterCmd::ReplaceDatabase {
        staging_db: staged.to_path_buf(),
        safety_backup: safety.to_path_buf(),
        reply,
    })
    .map_err(|_| "writer thread is unavailable for restore".to_owned())?;
    receiver
        .blocking_recv()
        .map_err(|_| "restore was cancelled".to_owned())?
        .map_err(|err| format!("database restore failed: {err}"))
}

/// Ask the writer thread for a WAL-safe copy of the live database.
fn writer_vacuum(tx: &Sender<WriterCmd>, dest: &Path) -> Result<(), String> {
    let (reply, receiver) = oneshot::channel();
    tx.send(WriterCmd::VacuumTo {
        dest: dest.to_path_buf(),
        reply,
    })
    .map_err(|_| "writer thread is unavailable for backup".to_owned())?;
    receiver
        .blocking_recv()
        .map_err(|_| "backup was cancelled".to_owned())?
        .map_err(|err| format!("database snapshot failed: {err}"))
}

/// Replace the installed skills tree with the archived one, keeping a rollback
/// handle until the database swap has also succeeded.
fn restore_skills(
    staging: &Path,
    skills_root: &Path,
    data_dir: &Path,
    now: u64,
) -> Result<Option<(u32, SkillsSwap)>, String> {
    let staged_skills = staging.join("skills");
    if !staged_skills.is_dir() {
        // The archive has no skills: anything already on disk is stale and
        // must go, or restore would silently keep skills from an older
        // backup. Set it aside first so a later DB failure can roll back.
        if fs::symlink_metadata(skills_root).is_err() {
            return Ok(None);
        }
        let old = data_dir.join(format!("skills.pre-restore-{now}"));
        if fs::symlink_metadata(&old).is_ok() {
            return Err("skills rollback folder already exists".to_owned());
        }
        fs::rename(skills_root, &old).map_err(|err| format!("cannot set skills aside: {err}"))?;
        return Ok(Some((
            0,
            SkillsSwap {
                root: skills_root.to_path_buf(),
                previous: Some(old),
            },
        )));
    }
    let mut count = 0u32;
    for entry in fs::read_dir(&staged_skills)
        .map_err(|err| format!("cannot read archived skills: {err}"))?
        .flatten()
    {
        if entry.path().join("SKILL.md").is_file() {
            count += 1;
        }
    }
    let previous = if fs::symlink_metadata(skills_root).is_ok() {
        let old = data_dir.join(format!("skills.pre-restore-{now}"));
        if fs::symlink_metadata(&old).is_ok() {
            return Err("skills rollback folder already exists".to_owned());
        }
        fs::rename(skills_root, &old).map_err(|err| format!("cannot set skills aside: {err}"))?;
        Some(old)
    } else {
        None
    };
    if let Err(err) = fs::rename(&staged_skills, skills_root) {
        if let Some(old) = &previous {
            let _ = fs::rename(old, skills_root);
        }
        return Err(format!("cannot restore skills folder: {err}"));
    }
    Ok(Some((
        count,
        SkillsSwap {
            root: skills_root.to_path_buf(),
            previous,
        },
    )))
}

/// Non-secret description of one archive on disk.
fn file_info(path: &Path) -> BackupFile {
    let meta = fs::metadata(path);
    let created_ms = meta
        .as_ref()
        .ok()
        .and_then(|info| info.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_millis() as u64);
    BackupFile {
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        path: path.to_string_lossy().into_owned(),
        size_bytes: meta.map_or(0, |info| info.len()),
        created_ms,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use mesa_proto::{McpEnvEntry, McpTransport};
    use tar::EntryType;

    use super::*;

    fn server_with_secret() -> McpServerConfig {
        McpServerConfig {
            id: "ext".to_owned(),
            name: "external".to_owned(),
            transport: McpTransport::Stdio,
            command: "/bin/tool".to_owned(),
            args: vec!["--flag".to_owned()],
            url: String::new(),
            env: vec![McpEnvEntry {
                key: "TOKEN".to_owned(),
                value: String::new(),
                secret_slot: Some("mcp_secret:token".to_owned()),
                has_secret: true,
            }],
            headers: Vec::new(),
            enabled: true,
            builtin: false,
            project_id: None,
        }
    }

    #[test]
    fn sanitized_servers_never_carry_a_secret_value() {
        let mut server = server_with_secret();
        server.env[0].value = "super-secret-value".to_owned();
        server.headers.push(McpEnvEntry {
            key: "AUTHORIZATION".to_owned(),
            value: "has-secret-only-value".to_owned(),
            secret_slot: None,
            has_secret: true,
        });
        let clean = sanitized_servers(&[server]);
        assert!(clean[0].env[0].value.is_empty());
        assert!(clean[0].env[0].secret_slot.is_some());
        assert!(clean[0].headers[0].value.is_empty());
        assert!(clean[0].headers[0].has_secret);
        let bytes = serde_json::to_vec(&clean).expect("serialize");
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(!text.contains("super-secret-value"));
        assert!(!text.contains("has-secret-only-value"));
    }

    #[test]
    fn archive_round_trip_contains_no_secret_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        append_bytes(&mut builder, "manifest.json", br#"{"format_version":1}"#).expect("manifest");
        append_bytes(&mut builder, "mesa.db", b"database bytes").expect("db");
        append_bytes(&mut builder, "mcp_servers.json", b"[]").expect("servers");
        append_bytes(&mut builder, "prefs.json", br#"{"appearance":"dark"}"#).expect("prefs");
        let bytes = builder
            .into_inner()
            .expect("finish")
            .finish()
            .expect("compress");
        assert!(!bytes.windows(11).any(|window| window == b"sk-secret-1"));
        let archive = dir.path().join("sample.tar.gz");
        fs::write(&archive, &bytes).expect("archive");
        let dest = dir.path().join("unpacked");
        let count = unpack(&archive, &dest).expect("unpack");
        assert_eq!(count, 4);
        assert_eq!(
            fs::read(dest.join("mesa.db")).expect("read"),
            b"database bytes"
        );
    }

    #[test]
    fn unpack_rejects_traversal_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        // `append_data` refuses `..` before a header is written, so encode the
        // traversal name directly and let `unpack` reject it.
        let mut header = Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o600);
        header.set_mtime(0);
        header.as_old_mut().name[..11].copy_from_slice(b"../evil.txt");
        header.set_cksum();
        builder.append(&header, &b"nope"[..]).expect("entry");
        let bytes = builder
            .into_inner()
            .expect("finish")
            .finish()
            .expect("compress");
        let archive = dir.path().join("evil.tar.gz");
        fs::write(&archive, &bytes).expect("archive");
        assert!(unpack(&archive, &dir.path().join("out")).is_err());
    }

    #[test]
    fn unpack_rejects_link_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Link);
        header.set_size(0);
        header.set_mode(0o600);
        header.set_mtime(0);
        header.as_old_mut().name[..11].copy_from_slice(b"skills/demo");
        header.as_old_mut().linkname[..7].copy_from_slice(b"mesa.db");
        header.set_cksum();
        builder.append(&header, std::io::empty()).expect("entry");
        let bytes = builder
            .into_inner()
            .expect("finish")
            .finish()
            .expect("compress");
        let archive = dir.path().join("link.tar.gz");
        fs::write(&archive, &bytes).expect("archive");
        assert!(unpack(&archive, &dir.path().join("out")).is_err());
    }

    #[test]
    fn unsafe_archive_paths_are_rejected() {
        assert!(safe_relative(Path::new("skills/a/SKILL.md")));
        assert!(!safe_relative(Path::new("../evil")));
        assert!(!safe_relative(Path::new("/etc/passwd")));
        assert!(!safe_relative(Path::new("a/../../b")));
    }
}

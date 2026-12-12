//! Backup dry-run probes.

use super::*;

/// (f) Backup dry run: export into a temp data dir on a blocking thread,
/// verify the gzip/tar entries plus the extracted database integrity,
/// then delete the temp dir (cleanup happens on every path).
pub(super) async fn backup_probe(ctx: &SelfTestContext) -> StepOutcome {
    let data_dir = ctx.shared.data_dir().to_path_buf();
    let tx = ctx.writer_tx.clone();
    let joined = tokio::task::spawn_blocking(move || backup_dry_run(&data_dir, &tx)).await;
    match joined {
        Ok(Ok(detail)) => StepOutcome::Pass(detail),
        Ok(Err(err)) => StepOutcome::Fail(err),
        Err(_) => StepOutcome::Fail("backup probe task failed".to_owned()),
    }
}

/// Synchronous dry-run export + verification under a temp directory
/// (the temp dir is removed on every path, success or failure).
pub(super) fn backup_dry_run(data_dir: &Path, tx: &StdSender<WriterCmd>) -> Result<String, String> {
    let temp = std::env::temp_dir().join(format!("mesa-selftest-backup-{}", now_ms()));
    std::fs::create_dir_all(&temp).map_err(|err| format!("cannot create temp dir: {err}"))?;
    let result = backup_dry_run_in_temp(&temp, &data_dir.join("skills"), tx);
    let _ = std::fs::remove_dir_all(&temp);
    result
}

/// Export into the temp dir (never the live `backups/` folder — the
/// export's data-dir slot is the temp root), then verify the entries
/// and the extracted database's integrity.
pub(super) fn backup_dry_run_in_temp(
    temp: &Path,
    skills_root: &Path,
    tx: &StdSender<WriterCmd>,
) -> Result<String, String> {
    let prefs = BackupPrefs {
        appearance: "dark".to_owned(),
        auto_commit_global: false,
    };
    let file = backup::export_backup(temp, skills_root, &[], &prefs, tx)?;
    let archive = std::fs::File::open(&file.path)
        .map_err(|err| format!("cannot open dry-run archive: {err}"))?;
    let decoder = GzDecoder::new(archive);
    let mut entries = 0u32;
    let mut saw_manifest = false;
    let mut db_bytes = Vec::new();
    let mut tar = Archive::new(decoder);
    for entry in tar.entries().map_err(|err| err.to_string())? {
        let mut entry = entry.map_err(|err| err.to_string())?;
        entries += 1;
        let path = entry.path().map_err(|err| err.to_string())?.to_path_buf();
        if path == Path::new("manifest.json") {
            saw_manifest = true;
        }
        if path == Path::new("mesa.db") {
            entry
                .read_to_end(&mut db_bytes)
                .map_err(|err| format!("cannot read mesa.db entry: {err}"))?;
        }
    }
    if !saw_manifest || db_bytes.is_empty() {
        return Err(format!(
            "archive missing manifest/mesa.db ({entries} entries)"
        ));
    }
    let db_path = temp.join("verify.db");
    std::fs::write(&db_path, &db_bytes).map_err(|err| format!("cannot stage db: {err}"))?;
    let schema = mesa_core::verify_sqlite_file(&db_path)
        .map_err(|err| format!("integrity check failed: {err}"))?;
    Ok(format!(
        "{entries} tar entries verified; SQLite integrity ok (schema v{schema})"
    ))
}

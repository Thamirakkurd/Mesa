//! Gathering the facts for speech setup, the install job and the smoke test.
//!
//! The probe reads the file system and, when an Ubuntu guest is set up, asks it
//! once whether `whisper-cli` exists. It never opens the microphone. The smoke
//! test runs the chosen engine on the bundled synthetic clip.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::download::{self, FetchError};
use super::engine::{self, Backend};
use super::model::{self, ModelState};
use super::{
    native_engine_path, plan, EngineKind, Facts, GuestFacts, Plan, SMOKE_FIXTURE,
    WHISPER_MODEL_BYTES, WHISPER_MODEL_SHA256, WHISPER_MODEL_URL,
};
use crate::devtools;
use crate::session::{guest_output, guest_output_full};
use crate::shell::ShellLauncher;
use crate::ubuntu::verify_sha256;

/// The guest check for `whisper-cli` must answer within this limit.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const GUEST_SMOKE_OK: &str = "MESA_SMOKE_OK";
const GUEST_SMOKE_NAME: &str = "mesa-smoke.wav";

/// What one probe concluded, for the actor to show and to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub plan: Plan,
    /// The engine that transcribes, when the plan has one.
    pub backend: Option<Backend>,
    /// The host path of the model the plan uses or would install.
    pub model_path: Option<PathBuf>,
    /// The smoke test result, when one ran.
    pub smoke: Option<Result<(), String>>,
}

impl Outcome {
    /// The plan's engine, when it has one.
    pub fn engine(&self) -> Option<EngineKind> {
        match self.plan {
            Plan::Usable(kind) | Plan::NeedModel { engine: kind, .. } => Some(kind),
            Plan::MissingEngine | Plan::MissingGuest => None,
        }
    }
}

/// Gather the facts, choose the plan and, when the plan is usable, smoke-test it.
pub async fn probe(launcher: Option<&ShellLauncher>, data_dir: &Path) -> Outcome {
    let native_binary = native_engine_path().filter(|path| is_executable(path));
    let native_model_path = model::native_model_path(data_dir);
    let guest = match launcher {
        Some(launcher) => match rootfs_of(launcher) {
            Some(rootfs) if rootfs.is_dir() => guest_facts(launcher, &rootfs).await,
            _ => GuestFacts::Unavailable,
        },
        None => GuestFacts::Unavailable,
    };
    let facts = Facts {
        native_engine: native_binary.is_some(),
        native_model: model::inspect(&native_model_path),
        guest,
    };
    let chosen = plan(facts);
    let mut outcome = Outcome {
        plan: chosen,
        backend: None,
        model_path: None,
        smoke: None,
    };
    match chosen {
        Plan::Usable(EngineKind::Native) => {
            if let Some(binary) = native_binary {
                let smoke = engine::smoke_native(
                    &binary,
                    &native_model_path,
                    &model::native_store_dir(data_dir),
                )
                .await;
                outcome.backend = Some(Backend::Native {
                    binary,
                    model: native_model_path.clone(),
                });
                outcome.smoke = Some(smoke);
            }
            outcome.model_path = Some(native_model_path);
        }
        Plan::Usable(EngineKind::Guest) => {
            if let (Some(launcher), Some(rootfs)) = (launcher, launcher.and_then(rootfs_of)) {
                outcome.smoke = Some(smoke_guest(launcher, &rootfs).await);
                outcome.backend = Some(Backend::Guest);
                outcome.model_path = Some(model::guest_model_host_path(&rootfs));
            }
        }
        Plan::NeedModel {
            engine: EngineKind::Native,
            ..
        } => outcome.model_path = Some(native_model_path),
        Plan::NeedModel {
            engine: EngineKind::Guest,
            ..
        } => {
            outcome.model_path = launcher
                .and_then(rootfs_of)
                .map(|rootfs| model::guest_model_host_path(&rootfs));
        }
        Plan::MissingEngine | Plan::MissingGuest => {}
    }
    outcome
}

/// Ask the guest once whether `whisper-cli` exists, and inspect its model from
/// the host. `Unavailable` when the guest does not answer.
async fn guest_facts(launcher: &ShellLauncher, rootfs: &Path) -> GuestFacts {
    let raw = guest_output(
        launcher,
        &devtools::whisper_cli_probe_script(),
        PROBE_TIMEOUT,
        None,
    )
    .await;
    let Some(raw) = raw else {
        return GuestFacts::Unavailable;
    };
    GuestFacts::Present {
        cli: devtools::parse_whisper_detection(&String::from_utf8_lossy(&raw)),
        model: model::inspect(&model::guest_model_host_path(rootfs)),
    }
}

/// Transcribe the bundled clip with the guest `whisper-cli`. The clip is staged
/// in the guest's `/tmp` and removed afterwards, whatever the result.
async fn smoke_guest(launcher: &ShellLauncher, rootfs: &Path) -> Result<(), String> {
    let tmp = rootfs.join("tmp");
    let staged = tmp.join(GUEST_SMOKE_NAME);
    std::fs::create_dir_all(&tmp)
        .map_err(|_| "Could not stage the speech test clip.".to_owned())?;
    std::fs::write(&staged, SMOKE_FIXTURE)
        .map_err(|_| "Could not stage the speech test clip.".to_owned())?;
    let transcribe = devtools::whisper_transcribe_script(
        devtools::WHISPER_MODEL_PATH,
        &format!("/tmp/{GUEST_SMOKE_NAME}"),
    );
    let script = format!("{} && echo {GUEST_SMOKE_OK}\n", transcribe.trim_end());
    let run = guest_output_full(launcher, &script, engine::SMOKE_TIMEOUT, None).await;
    let _ = std::fs::remove_file(&staged);
    match run {
        Some((stdout, _)) if String::from_utf8_lossy(&stdout).contains(GUEST_SMOKE_OK) => Ok(()),
        Some((_, stderr)) => Err(format!(
            "The speech engine failed: {}",
            super::clip(engine::first_line(&String::from_utf8_lossy(&stderr)))
        )),
        None => Err("The speech engine did not finish in time.".to_owned()),
    }
}

/// What a retry does with the model file after a failed smoke test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairAction {
    /// The file matches the pinned SHA-256. The engine failed, not the file.
    Keep,
    /// The file has the right size and magic but not the pinned hash: set it aside.
    Replace,
    /// No usable file: download the pinned model.
    Download,
}

/// Decide the retry from the file's state and, for a file that looks valid, its
/// full hash. A healthy model is never downloaded again.
pub fn repair_action(state: ModelState, intact: bool) -> RepairAction {
    match state {
        ModelState::Valid if intact => RepairAction::Keep,
        ModelState::Valid => RepairAction::Replace,
        ModelState::Invalid | ModelState::Missing => RepairAction::Download,
    }
}

/// Retry after a failed smoke test. The whole file is checked against the pinned
/// SHA-256 before anything is kept: an intact model is kept (the caller re-runs
/// the smoke test and reports the engine error), a damaged one is set aside and
/// replaced by a verified download. Cancel keeps the partial file as usual.
pub async fn repair<F>(
    target: &Path,
    cancel: &CancellationToken,
    progress: F,
) -> Result<(), FetchError>
where
    F: FnMut(u64, u64) + Send,
{
    let state = model::inspect(target);
    let intact = state == ModelState::Valid && model_is_intact(target).await;
    match repair_action(state, intact) {
        RepairAction::Keep => Ok(()),
        RepairAction::Replace => {
            model::set_aside_invalid(target).map_err(|_| {
                FetchError::Failed("Could not replace the damaged speech model.".to_owned())
            })?;
            install(target, cancel, progress).await
        }
        RepairAction::Download => install(target, cancel, progress).await,
    }
}

/// Hash the whole file against the pinned SHA-256, off the async runtime. A
/// failed or cancelled hash counts as not intact, so the file is replaced.
async fn model_is_intact(target: &Path) -> bool {
    let path = target.to_path_buf();
    tokio::task::spawn_blocking(move || verify_sha256(&path, WHISPER_MODEL_SHA256).is_ok())
        .await
        .unwrap_or(false)
}

/// Install the pinned model at `target`. A good file is kept as it is, a damaged
/// one is set aside, the space is checked, and the download is verified before
/// it is renamed into place. A partial file is resumed.
pub async fn install<F>(
    target: &Path,
    cancel: &CancellationToken,
    progress: F,
) -> Result<(), FetchError>
where
    F: FnMut(u64, u64) + Send,
{
    let parent = target.parent().unwrap_or(target);
    std::fs::create_dir_all(parent)
        .map_err(|_| FetchError::Failed("Could not create the speech folder.".to_owned()))?;
    match model::inspect(target) {
        ModelState::Valid => return Ok(()),
        ModelState::Invalid => model::set_aside_invalid(target).map_err(|_| {
            FetchError::Failed("Could not replace the damaged speech model.".to_owned())
        })?,
        ModelState::Missing => {}
    }
    let have = std::fs::metadata(download::part_path(target))
        .map(|meta| meta.len())
        .unwrap_or(0);
    let needed = model::bytes_still_needed(WHISPER_MODEL_BYTES, have);
    model::check_space(needed, model::available_bytes(parent)).map_err(FetchError::Failed)?;
    let client = download::client().map_err(FetchError::Failed)?;
    download::fetch_verified(
        &client,
        WHISPER_MODEL_URL,
        target,
        WHISPER_MODEL_BYTES,
        WHISPER_MODEL_SHA256,
        cancel,
        progress,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{repair_action, RepairAction};
    use crate::speech::model::ModelState;

    #[test]
    fn a_healthy_model_is_kept_and_a_damaged_one_is_replaced() {
        assert_eq!(
            repair_action(ModelState::Valid, true),
            RepairAction::Keep,
            "an intact model is never downloaded again"
        );
        assert_eq!(
            repair_action(ModelState::Valid, false),
            RepairAction::Replace,
            "the right size and magic are not enough"
        );
        assert_eq!(
            repair_action(ModelState::Invalid, false),
            RepairAction::Download
        );
        assert_eq!(
            repair_action(ModelState::Missing, false),
            RepairAction::Download
        );
    }
}

/// The rootfs of a PRoot launcher. Direct launchers (host tests) have none.
fn rootfs_of(launcher: &ShellLauncher) -> Option<PathBuf> {
    match launcher {
        ShellLauncher::Proot { rootfs, .. } => Some(rootfs.clone()),
        _ => None,
    }
}

/// A regular file with an execute bit set.
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.permissions().mode() & 0o111 != 0
}

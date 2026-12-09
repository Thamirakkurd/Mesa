//! Android-only JNI entrypoints for the Spike 2 Kotlin facade.
//!
//! These mirror the launcher, rootfs, host-status and session-control calls
//! made by `MesaNative.kt`. Every export is panic-safe and logs before
//! returning a failure sentinel, because a panic crossing the JNI boundary
//! would abort the JVM instead of failing one HUD action.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::shell::ShellLauncher;
use crate::{global, rootfs, HostStatus, OsExitReason};

/// Decode a short Java string (a host path or HUD label) to owned UTF-8.
fn text(env: &mut JNIEnv<'_>, value: &JString<'_>) -> Result<String, jni::errors::Error> {
    Ok(env.get_string(value)?.into())
}

/// Install the PRoot paths for the next shell; `false` without a daemon.
fn configure(
    env: &mut JNIEnv<'_>,
    proot: &JString<'_>,
    loader: &JString<'_>,
    rootfs_path: &JString<'_>,
    tmp_dir: &JString<'_>,
) -> Result<bool, jni::errors::Error> {
    let proot = PathBuf::from(text(env, proot)?);
    let loader = PathBuf::from(text(env, loader)?);
    let root = PathBuf::from(text(env, rootfs_path)?);
    let tmp = PathBuf::from(text(env, tmp_dir)?);
    let Some(daemon) = global::current() else {
        log::warn!("nativeConfigureShell ignored: daemon not started");
        return Ok(false);
    };
    daemon.configure_shell(ShellLauncher::Proot {
        proot,
        loader,
        rootfs: root,
        tmp_dir: tmp,
    });
    Ok(true)
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeConfigureShell(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    proot_path: JString<'_>,
    loader_path: JString<'_>,
    rootfs_path: JString<'_>,
    tmp_dir: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        configure(&mut env, &proot_path, &loader_path, &rootfs_path, &tmp_dir)
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            log::error!("nativeConfigureShell failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeConfigureShell panicked");
            JNI_FALSE
        }
    }
}

/// Extract the bundled minirootfs once; an already-current tree is success.
fn extract(
    env: &mut JNIEnv<'_>,
    tar_gz_path: &JString<'_>,
    dest_dir: &JString<'_>,
    version: &JString<'_>,
) -> Result<(), String> {
    let archive = text(env, tar_gz_path).map_err(|err| err.to_string())?;
    let dest = text(env, dest_dir).map_err(|err| err.to_string())?;
    let version = text(env, version).map_err(|err| err.to_string())?;
    let _changed = rootfs::extract_rootfs(Path::new(&archive), Path::new(&dest), &version)
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeExtractRootfs(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    tar_gz_path: JString<'_>,
    dest_dir: JString<'_>,
    version: JString<'_>,
) -> jstring {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        extract(&mut env, &tar_gz_path, &dest_dir, &version)
    }));
    let text = match result {
        Ok(Ok(())) => String::new(),
        Ok(Err(err)) => {
            log::error!("nativeExtractRootfs failed: {err}");
            err
        }
        Err(_) => {
            log::error!("nativeExtractRootfs panicked");
            "panicked".to_owned()
        }
    };
    env.new_string(text)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// Mirror Kotlin's rootfs/launcher setup progress into the HUD; `false` when
/// the daemon is not running yet.
fn report_shell_setup(
    env: &mut JNIEnv<'_>,
    status: &JString<'_>,
) -> Result<bool, jni::errors::Error> {
    let status = text(env, status)?;
    let Some(daemon) = global::current() else {
        log::warn!("nativeReportShellSetup ignored: daemon not started");
        return Ok(false);
    };
    daemon.report_shell_setup(status);
    Ok(true)
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeReportShellSetup(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    status: JString<'_>,
) -> jboolean {
    let result =
        std::panic::catch_unwind(AssertUnwindSafe(|| report_shell_setup(&mut env, &status)));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            log::error!("nativeReportShellSetup failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeReportShellSetup panicked");
            JNI_FALSE
        }
    }
}

/// Report the result of an Android host action; no secret data is accepted.
fn report_host_notice(
    env: &mut JNIEnv<'_>,
    scope: &JString<'_>,
    ok: jboolean,
    notice: &JString<'_>,
) -> Result<bool, jni::errors::Error> {
    let scope = text(env, scope)?;
    let notice = text(env, notice)?;
    let Some(daemon) = global::current() else {
        log::warn!("nativeReportHostNotice ignored: daemon not started");
        return Ok(false);
    };
    Ok(daemon.report_host_notice(scope, ok != JNI_FALSE, notice))
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeReportHostNotice(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    scope: JString<'_>,
    ok: jboolean,
    notice: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        report_host_notice(&mut env, &scope, ok, &notice)
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            log::error!("nativeReportHostNotice failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeReportHostNotice panicked");
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeReportHostStatus(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    ui_foreground: jboolean,
    battery_exempt: jboolean,
    fgs_active: jboolean,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        if let Some(daemon) = global::current() {
            daemon.report_host_status(HostStatus {
                ui_foreground: ui_foreground != JNI_FALSE,
                battery_exempt: battery_exempt != JNI_FALSE,
                fgs_active: fgs_active != JNI_FALSE,
            });
        }
    }));
    if result.is_err() {
        log::error!("nativeReportHostStatus panicked");
    }
}

/// Load a host-decrypted key into the daemon's in-memory vault. The key is
/// never logged and never re-persisted by the daemon.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeSetProviderKey(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    provider_id: JString<'_>,
    api_key: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let provider_id = text(&mut env, &provider_id)?;
        let api_key = text(&mut env, &api_key)?;
        let Some(daemon) = global::current() else {
            return Ok(false);
        };
        Ok::<bool, jni::errors::Error>(daemon.set_provider_key(&provider_id, &api_key))
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            log::error!("nativeSetProviderKey failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeSetProviderKey panicked");
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeRecordExitReason(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    reason: jint,
    status: jint,
    timestamp_ms: jlong,
    description: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let description = text(&mut env, &description)?;
        let at_ms = u64::try_from(timestamp_ms).unwrap_or(0);
        if let Some(daemon) = global::current() {
            daemon.record_os_exit_reason(OsExitReason {
                reason,
                status,
                at_ms,
                description,
            });
        }
        Ok::<(), jni::errors::Error>(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativeRecordExitReason failed: {err}"),
        Err(_) => log::error!("nativeRecordExitReason panicked"),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeStopSessions(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        global::current().and_then(|daemon| daemon.stop_sessions())
    }));
    match result {
        Ok(Some(survivors)) => survivors as jint,
        Ok(None) => {
            log::warn!("nativeStopSessions: no daemon or teardown timed out");
            -1
        }
        Err(_) => {
            log::error!("nativeStopSessions panicked");
            -1
        }
    }
}

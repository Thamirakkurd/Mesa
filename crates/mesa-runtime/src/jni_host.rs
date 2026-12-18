//! Android-only JNI entrypoints for the Kotlin facade.
//!
//! These mirror the HUD/status, host-notice and session-control calls made by
//! `MesaNative.kt`. Rootfs staging and PRoot launcher assembly live in
//! `jni_bootstrap` over the host-testable `bootstrap` module; native launcher
//! and PTY plumbing live in `shell`. Every export is panic-safe and logs before
//! returning a failure sentinel, because a panic crossing the JNI boundary
//! would abort the JVM instead of failing one HUD action.

use std::panic::AssertUnwindSafe;

use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jboolean, jint, jlong, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::{global, HostStatus, OsExitReason};

/// Decode a short Java string (a host path or HUD label) to owned UTF-8.
fn text(env: &mut JNIEnv<'_>, value: &JString<'_>) -> Result<String, jni::errors::Error> {
    Ok(env.get_string(value)?.into())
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

/// Store the concrete application id (`com.thamir.mesa` or the `.dev` one).
///
/// The daemon rewrites the generated `rish` script for the new id and
/// republishes the snapshot so the `.dev` badge appears immediately.
fn set_app_id(env: &mut JNIEnv<'_>, app_id: &JString<'_>) -> Result<bool, jni::errors::Error> {
    let app_id = text(env, app_id)?;
    let Some(daemon) = global::current() else {
        // `MesaService` reports the flavor id before `nativeStart`; buffer
        // it so daemon creation applies it instead of dropping the call.
        global::set_pending_app_id(&app_id);
        return Ok(true);
    };
    daemon.set_app_id(&app_id);
    Ok(true)
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeSetAppId(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    app_id: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| set_app_id(&mut env, &app_id)));
    match result {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => log::error!("nativeSetAppId failed: {err}"),
        Err(_) => log::error!("nativeSetAppId panicked"),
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

/// Forward a SAF-picked file from Kotlin; the bytes are already staged by the
/// shell and only non-secret paths and labels cross this boundary.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeOnFilePicked(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    request_id: JString<'_>,
    path: JString<'_>,
    name: JString<'_>,
    mime: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let request_id = text(&mut env, &request_id)?;
        let path = text(&mut env, &path)?;
        let name = text(&mut env, &name)?;
        let mime = text(&mut env, &mime)?;
        let Some(daemon) = global::current() else {
            return Ok(false);
        };
        daemon.report_file_picked(request_id, path, name, mime);
        Ok::<bool, jni::errors::Error>(true)
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            log::error!("nativeOnFilePicked failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeOnFilePicked panicked");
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

/// Forward a pilot notification/pill action (`stop` / `back_to_mesa`); the
/// string crosses verbatim and the daemon decides what it means.
fn pilot_action(env: &mut JNIEnv<'_>, action: &JString<'_>) -> Result<(), jni::errors::Error> {
    let action = text(env, action)?;
    if let Some(daemon) = global::current() {
        daemon.pilot_action(&action);
    }
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativePilotAction(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    action: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| pilot_action(&mut env, &action)));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativePilotAction failed: {err}"),
        Err(_) => log::error!("nativePilotAction panicked"),
    }
}

/// Forward one preview-console line from the shim WebView; the string crosses
/// verbatim and the actor decides how to bound and relay it.
fn preview_console(env: &mut JNIEnv<'_>, lines: &JString<'_>) -> Result<(), jni::errors::Error> {
    let lines = text(env, lines)?;
    if let Some(daemon) = global::current() {
        daemon.preview_console(vec![lines]);
    }
    Ok(())
}

/// Forward one speech-recognition callback (`partial` | `final` | `error`);
/// both strings cross verbatim and the actor bounds and relays them.
fn speech_event(
    env: &mut JNIEnv<'_>,
    kind_in: &JString<'_>,
    text_in: &JString<'_>,
) -> Result<(), jni::errors::Error> {
    let kind = text(env, kind_in)?;
    let text = text(env, text_in)?;
    if let Some(daemon) = global::current() {
        daemon.speech_event(&kind, &text);
    }
    Ok(())
}

/// Forward one Hands-free microphone chunk: the run id and its PCM bytes. The
/// actor checks the run and the size, so nothing here interprets the audio.
fn pilot_audio(
    env: &mut JNIEnv<'_>,
    run_id_in: &JString<'_>,
    capture: jlong,
    pcm_in: &JByteArray<'_>,
) -> Result<(), jni::errors::Error> {
    let run_id = text(env, run_id_in)?;
    let pcm = env.convert_byte_array(pcm_in)?;
    if let Some(daemon) = global::current() {
        // A negative id is never one Rust minted, so it is stale audio.
        daemon.pilot_audio(run_id, u64::try_from(capture).unwrap_or(0), pcm);
    }
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativePilotAudio(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    run_id: JString<'_>,
    capture: jlong,
    pcm: JByteArray<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        pilot_audio(&mut env, &run_id, capture, &pcm)
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativePilotAudio failed: {err}"),
        Err(_) => log::error!("nativePilotAudio panicked"),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeSpeechEvent(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    kind: JString<'_>,
    text: JString<'_>,
) {
    let result =
        std::panic::catch_unwind(AssertUnwindSafe(|| speech_event(&mut env, &kind, &text)));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativeSpeechEvent failed: {err}"),
        Err(_) => log::error!("nativeSpeechEvent panicked"),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativePreviewConsole(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    lines: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| preview_console(&mut env, &lines)));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativePreviewConsole failed: {err}"),
        Err(_) => log::error!("nativePreviewConsole panicked"),
    }
}

/// Forward one Full Device Self-Test host-probe verdict (`keystore` /
/// `frames`); the detail is a non-secret verdict/counts string and the
/// daemon delivers it to the waiting probe task.
fn device_selftest_result(
    env: &mut JNIEnv<'_>,
    kind_in: &JString<'_>,
    ok: jboolean,
    detail_in: &JString<'_>,
) -> Result<(), jni::errors::Error> {
    let kind = text(env, kind_in)?;
    let detail = text(env, detail_in)?;
    if let Some(daemon) = global::current() {
        daemon.device_selftest_result(&kind, ok == JNI_TRUE, &detail);
    }
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeDeviceSelfTestResult(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    kind: JString<'_>,
    ok: jboolean,
    detail: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        device_selftest_result(&mut env, &kind, ok, &detail)
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativeDeviceSelfTestResult failed: {err}"),
        Err(_) => log::error!("nativeDeviceSelfTestResult panicked"),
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

/// Forward one assistant surface event: its kind, the invocation it belongs to
/// and a bounded payload. The actor drops any event whose invocation is not live.
fn assistant_event(
    env: &mut JNIEnv<'_>,
    kind_in: &JString<'_>,
    invocation_in: &JString<'_>,
    payload_in: &JString<'_>,
) -> Result<(), jni::errors::Error> {
    let kind = text(env, kind_in)?;
    let invocation = text(env, invocation_in)?;
    let payload = text(env, payload_in)?;
    if let Some(daemon) = global::current() {
        daemon.assistant_event(&kind, &invocation, &payload);
    }
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAssistantEvent(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    kind: JString<'_>,
    invocation: JString<'_>,
    payload: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        assistant_event(&mut env, &kind, &invocation, &payload)
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativeAssistantEvent failed: {err}"),
        Err(_) => log::error!("nativeAssistantEvent panicked"),
    }
}

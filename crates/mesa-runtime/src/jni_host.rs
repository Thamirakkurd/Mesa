//! Android-only JNI entrypoints for the Kotlin facade.
//!
//! These mirror the HUD/status, host-notice and session-control calls made by
//! `MesaNative.kt`. Rootfs staging and vroot launcher assembly live in
//! `jni_bootstrap` over the host-testable `bootstrap` module; native launcher
//! and PTY plumbing live in `shell`. Every export is panic-safe and logs before
//! returning a failure sentinel, because a panic crossing the JNI boundary
//! would abort the JVM instead of failing one HUD action.

use std::panic::AssertUnwindSafe;

use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jboolean, jint, jlong, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::session::LiveNews;
use crate::{global, HostStatus, OsExitReason};

/// Decode a short Java string (a host path or HUD label) to owned UTF-8.
fn text(env: &mut JNIEnv<'_>, value: &JString<'_>) -> Result<String, jni::errors::Error> {
    Ok(env.get_string(value)?.into())
}

/// Clear a pending Java exception so it never leaks into the next JNI call.
fn clear_exc(env: &mut JNIEnv<'_>) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
}

/// Mirror Kotlin's rootfs/launcher setup progress into the HUD; `false` when
/// the daemon is not running yet.
fn report_shell_setup(
    env: &mut JNIEnv<'_>,
    status: &JString<'_>,
) -> Result<bool, jni::errors::Error> {
    let status = match text(env, status) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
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
    let app_id = match text(env, app_id) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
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

/// The version of the app that is installed. Comes before `nativeStart`.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeSetVersion(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    code: jint,
    name: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| text(&mut env, &name)));
    match result {
        Ok(Ok(name)) => crate::config::set_app_version(code.max(0) as u32, name),
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeSetVersion failed: {err}");
        }
        Err(_) => log::error!("nativeSetVersion panicked"),
    }
}

/// Report the result of an Android host action; no secret data is accepted.
fn report_host_notice(
    env: &mut JNIEnv<'_>,
    scope: &JString<'_>,
    ok: jboolean,
    notice: &JString<'_>,
) -> Result<bool, jni::errors::Error> {
    let scope = match text(env, scope) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
    let notice = match text(env, notice) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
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
    let action = match text(env, action) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
    // Route device replies and accessibility changes directly to the waiting step
    // so they cannot get stuck behind work in the session queue.
    if crate::pilot::a11y::take_message(&action) || crate::pilot::prompt::take_reply(&action) {
        return Ok(());
    }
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

/// Upper bound on one microphone chunk from the audio shim.
const MAX_AUDIO_CHUNK_BYTES: i32 = 64 * 1024;
/// Upper bound on one MediaProjection frame.
const MAX_ASSISTANT_FRAME_BYTES: i32 = 4 * 1024 * 1024;

/// Copy a bounded Java byte array; `None` when empty or over the cap.
fn bounded_bytes(
    env: &mut JNIEnv<'_>,
    array: &JByteArray<'_>,
    cap: i32,
    what: &str,
) -> Result<Option<Vec<u8>>, jni::errors::Error> {
    let len = env.get_array_length(array)?;
    if len <= 0 || len > cap {
        log::error!("{what} rejected {len} bytes");
        return Ok(None);
    }
    Ok(Some(env.convert_byte_array(array)?))
}

/// Microphone audio from `AssistantAudioShim`, 16 kHz PCM16, and how many milliseconds of the
/// assistant's voice the speaker has played so far.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAssistantAudioIn(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    pcm: JByteArray<'_>,
    spoken_ms: jint,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let spoken_ms = usize::try_from(spoken_ms).unwrap_or_default();
        let Some(bytes) = bounded_bytes(&mut env, &pcm, MAX_AUDIO_CHUNK_BYTES, "assistant audio")?
        else {
            return Ok::<bool, jni::errors::Error>(false);
        };
        Ok(global::current().is_some_and(|daemon| daemon.assistant_audio_in(bytes, spoken_ms)))
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeAssistantAudioIn failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeAssistantAudioIn panicked");
            JNI_FALSE
        }
    }
}

/// One screen frame from MediaProjection (JPEG).
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAssistantFrame(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    jpeg: JByteArray<'_>,
    width: jint,
    height: jint,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let Some(bytes) = bounded_bytes(
            &mut env,
            &jpeg,
            MAX_ASSISTANT_FRAME_BYTES,
            "assistant frame",
        )?
        else {
            return Ok::<bool, jni::errors::Error>(false);
        };
        let (width, height) = (width.max(0) as u32, height.max(0) as u32);
        Ok(global::current().is_some_and(|daemon| daemon.assistant_frame(bytes, width, height)))
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeAssistantFrame failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeAssistantFrame panicked");
            JNI_FALSE
        }
    }
}

/// The user's answer to a risky-action confirmation.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAssistantConfirm(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    confirm_id: JString<'_>,
    approved: jboolean,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let confirm_id = match text(&mut env, &confirm_id) {
            Ok(value) => value,
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        if let Some(daemon) = global::current() {
            daemon.assistant_confirm_reply(confirm_id, approved != JNI_FALSE);
        }
        Ok(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativeAssistantConfirm failed: {err}"),
        Err(_) => log::error!("nativeAssistantConfirm panicked"),
    }
}

/// Report real Android microphone / AudioRecord state directly to the session actor.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAssistantAudioState(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    run_id: jlong,
    request_id: jlong,
    state: JString<'_>,
    message: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let state = match text(&mut env, &state) {
            Ok(value) => value,
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        let message = match text(&mut env, &message) {
            Ok(value) => value,
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        if let Some(daemon) = global::current() {
            daemon.assistant_audio_state(
                run_id.max(0) as u64,
                request_id.max(0) as u64,
                state,
                message,
            );
        }
        Ok(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log::error!("nativeAssistantAudioState failed: {err}"),
        Err(_) => log::error!("nativeAssistantAudioState panicked"),
    }
}

/// Text typed or dictated in the floating dock; forwarded to the assistant.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAssistantText(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    text_in: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let text_in = match text(&mut env, &text_in) {
            Ok(value) => value,
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        match global::current() {
            Some(daemon) if daemon.assistant_text(text_in) => Ok(true),
            _ => Ok(false),
        }
    }));
    match result {
        Ok(Ok(sent)) => {
            if sent {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        }
        Ok(Err(err)) => {
            log::error!("nativeAssistantText failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeAssistantText panicked");
            JNI_FALSE
        }
    }
}

/// Forward one speech-recognition callback (`partial` | `final` | `error`);
/// both strings cross verbatim and the actor bounds and relays them.
fn speech_event(
    env: &mut JNIEnv<'_>,
    kind_in: &JString<'_>,
    text_in: &JString<'_>,
) -> Result<(), jni::errors::Error> {
    let kind = match text(env, kind_in) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
    let text = match text(env, text_in) {
        Ok(value) => value,
        Err(err) => {
            clear_exc(env);
            return Err(err);
        }
    };
    if let Some(daemon) = global::current() {
        daemon.speech_event(&kind, &text);
    }
    Ok(())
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

/// Forward one non-secret Kling WebView event (`status` | `trace` | `notice` | `error`).
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeKlingEvent(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    kind: JString<'_>,
    payload: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let kind = text(&mut env, &kind)?;
        let payload = text(&mut env, &payload)?;
        if let Some(daemon) = global::current() {
            daemon.kling_event(&kind, &payload);
        }
        Ok::<(), jni::errors::Error>(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeKlingEvent failed: {err}");
        }
        Err(_) => log::error!("nativeKlingEvent panicked"),
    }
}

/// Forward one non-secret Reddit/X/YouTube WebView event (`status` | `notice` | `error`).
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeWebMcpEvent(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    site: JString<'_>,
    kind: JString<'_>,
    payload: JString<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let site = text(&mut env, &site)?;
        let kind = text(&mut env, &kind)?;
        let payload = text(&mut env, &payload)?;
        if let Some(daemon) = global::current() {
            daemon.web_mcp_event(&site, &kind, &payload);
        }
        Ok::<(), jni::errors::Error>(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeWebMcpEvent failed: {err}");
        }
        Err(_) => log::error!("nativeWebMcpEvent panicked"),
    }
}

/// Complete one pending Reddit/X/YouTube WebView RPC call.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeWebMcpRpcResult(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    req_id: JString<'_>,
    ok: jboolean,
    payload: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let req_id = text(&mut env, &req_id)?;
        let payload = text(&mut env, &payload)?;
        let delivered = global::current()
            .is_some_and(|daemon| daemon.web_mcp_rpc_result(&req_id, ok != JNI_FALSE, payload));
        Ok::<bool, jni::errors::Error>(delivered)
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeWebMcpRpcResult failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeWebMcpRpcResult panicked");
            JNI_FALSE
        }
    }
}

/// Something happened with the app or website in Draft UI. `picture` is a JPEG, or empty.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeLiveNews(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    what: JString<'_>,
    words: JString<'_>,
    number: jint,
    picture: JByteArray<'_>,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let news = LiveNews {
            what: text(&mut env, &what)?,
            text: text(&mut env, &words)?,
            number: number.max(0) as u32,
            picture: env.convert_byte_array(&picture)?,
        };
        if let Some(daemon) = global::current() {
            daemon.live_news(news);
        }
        Ok::<(), jni::errors::Error>(())
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            clear_exc(&mut env);
            log::error!("nativeLiveNews failed: {err}");
        }
        Err(_) => log::error!("nativeLiveNews panicked"),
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

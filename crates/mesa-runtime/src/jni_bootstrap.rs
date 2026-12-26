//! Android-only JNI entrypoints for the rootfs bootstrap.
//!
//! These are thin bridges over the host-testable [`crate::bootstrap`] module:
//! decode JNI strings, hand the directory roots to Rust, mirror progress into
//! the daemon and encode the single result string (or null on JNI failure).
//! Every export is panic-safe because a panic crossing the JNI boundary would
//! abort the JVM instead of failing one HUD action.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;

use crate::bootstrap::{self, HostDirs};
use crate::global;

/// Decode a short Java string (an Android host path) to owned UTF-8.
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

/// Ask Rust whether the bundled Alpine tree must be staged from the APK asset.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeBundledRootfsNeeded(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    files_dir: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let files_dir = match text(&mut env, &files_dir) {
            Ok(value) => value,
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        Ok::<bool, jni::errors::Error>(bootstrap::bundled_rootfs_needed(Path::new(&files_dir)))
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            log::error!("nativeBundledRootfsNeeded failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeBundledRootfsNeeded panicked");
            JNI_FALSE
        }
    }
}

/// Write the numbers that the user has found in the test app of a game into its project.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeKeepNumbers(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    files_dir: JString<'_>,
    app: JString<'_>,
    numbers: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut read = |value: &JString<'_>| {
            text(&mut env, value).map_err(|err| {
                clear_exc(&mut env);
                err.to_string()
            })
        };
        let (files_dir, app, numbers) = (read(&files_dir)?, read(&app)?, read(&numbers)?);
        crate::build::keep_numbers(Path::new(&files_dir), &app, &numbers)
    }));
    match result {
        Ok(Ok(())) => JNI_TRUE,
        Ok(Err(err)) => {
            log::warn!("the numbers of a game were not kept: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeKeepNumbers panicked");
            JNI_FALSE
        }
    }
}

/// Run the Rust bootstrap and install the resulting launcher into the daemon.
fn bootstrap_shell(dirs: &HostDirs) -> String {
    let mut report = |msg: &str| {
        log::info!("shell setup: {msg}");
        if let Some(daemon) = global::current() {
            daemon.report_shell_setup(msg.to_owned());
        }
    };
    match bootstrap::bootstrap_shell(dirs, &mut report) {
        Ok(launcher) => {
            let Some(daemon) = global::current() else {
                const FAILURE: &str = "configure failed: daemon not running";
                report(FAILURE);
                return FAILURE.to_owned();
            };
            daemon.configure_shell(launcher);
            report("ready");
            String::new()
        }
        Err(err) => {
            report(&err);
            err
        }
    }
}

/// Stage/extract the rootfs (when needed) and configure the vroot shell.
///
/// An empty Java string means ready; any other text is an error; null signals a
/// JNI/string failure.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeBootstrapShell(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    native_lib_dir: JString<'_>,
    files_dir: JString<'_>,
    cache_dir: JString<'_>,
) -> jstring {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let native_lib_dir = match text(&mut env, &native_lib_dir) {
            Ok(value) => PathBuf::from(value),
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        let files_dir = match text(&mut env, &files_dir) {
            Ok(value) => PathBuf::from(value),
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        let cache_dir = match text(&mut env, &cache_dir) {
            Ok(value) => PathBuf::from(value),
            Err(err) => {
                clear_exc(&mut env);
                return Err(err);
            }
        };
        crate::local_llm::set_native_dir(&native_lib_dir);
        let dirs = HostDirs {
            native_lib_dir,
            files_dir,
            cache_dir,
        };
        let message = bootstrap_shell(&dirs);
        // Built inside the closure so a panic cannot cross `extern "system"`.
        match env.new_string(message) {
            Ok(value) => Ok::<jstring, jni::errors::Error>(value.into_raw()),
            Err(err) => {
                clear_exc(&mut env);
                Err(err)
            }
        }
    }));
    match result {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(err)) => {
            log::error!("nativeBootstrapShell failed: {err}");
            std::ptr::null_mut()
        }
        Err(_) => {
            log::error!("nativeBootstrapShell panicked");
            std::ptr::null_mut()
        }
    }
}

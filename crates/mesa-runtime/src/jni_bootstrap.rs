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

/// Ask Rust whether the bundled Alpine tree must be staged from the APK asset.
#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeBundledRootfsNeeded(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    files_dir: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let files_dir = text(&mut env, &files_dir)?;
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

/// Run the Rust bootstrap and install the resulting launcher into the daemon.
fn bootstrap_shell(dirs: &HostDirs) -> String {
    // The native speech engine ships beside libproot.so in the same library dir.
    crate::speech::set_native_lib_dir(dirs.native_lib_dir.clone());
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

/// Stage/extract the rootfs (when needed) and configure the PRoot shell.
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
        let native_lib_dir = PathBuf::from(text(&mut env, &native_lib_dir)?);
        let files_dir = PathBuf::from(text(&mut env, &files_dir)?);
        let cache_dir = PathBuf::from(text(&mut env, &cache_dir)?);
        let dirs = HostDirs {
            native_lib_dir,
            files_dir,
            cache_dir,
        };
        Ok::<String, jni::errors::Error>(bootstrap_shell(&dirs))
    }));
    let message = match result {
        Ok(Ok(message)) => message,
        Ok(Err(err)) => {
            log::error!("nativeBootstrapShell failed: {err}");
            return std::ptr::null_mut();
        }
        Err(_) => {
            log::error!("nativeBootstrapShell panicked");
            return std::ptr::null_mut();
        }
    };
    env.new_string(message)
        .map(|value| value.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

//! Android JNI entrypoints and the binary callback transport.
//!
//! Compiled only for `aarch64-linux-android`. Method IDs and the service
//! `GlobalRef` are cached on start; outbound Tokio threads attach themselves
//! as JVM daemon threads and delete their local byte-array references.

use std::fmt::Display;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::Arc;

use android_logger::Config;
use jni::objects::{GlobalRef, JByteArray, JClass, JMethodID, JObject, JString, JValue};
use jni::signature::{Primitive, ReturnType};
use jni::sys::{jboolean, jlong, jvalue, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use log::LevelFilter;
use thiserror::Error;

use crate::{global, DaemonError, Transport, TransportError};

fn host(err: impl Display) -> TransportError {
    TransportError::Host(err.to_string())
}

impl From<jni::errors::Error> for TransportError {
    fn from(err: jni::errors::Error) -> Self {
        host(err)
    }
}

/// Cached JavaVM, service reference and callback method IDs.
struct JniTransport {
    vm: JavaVM,
    service: GlobalRef,
    on_frame: JMethodID,
    on_crash: JMethodID,
    on_host_event: JMethodID,
    on_persist_key: JMethodID,
    on_host_request: JMethodID,
}

impl JniTransport {
    /// Invoke a void service callback and clear/describe any Java exception.
    fn call_void(
        &self,
        env: &mut JNIEnv<'_>,
        method: JMethodID,
        args: &[jvalue],
        exception: &str,
    ) -> Result<(), TransportError> {
        let result = unsafe {
            env.call_method_unchecked(
                &self.service,
                method,
                ReturnType::Primitive(Primitive::Void),
                args,
            )
        };
        match result {
            Ok(_) => {
                if take_exception(env) {
                    Err(TransportError::Host(exception.to_owned()))
                } else {
                    Ok(())
                }
            }
            Err(err) => {
                take_exception(env);
                Err(host(err))
            }
        }
    }
}

impl Transport for JniTransport {
    fn send(&self, frame: &[u8]) -> Result<(), TransportError> {
        let mut env = self.vm.attach_current_thread_as_daemon().map_err(host)?;
        env.with_local_frame(8, |env| -> Result<(), TransportError> {
            let arr = match env.byte_array_from_slice(frame) {
                Ok(arr) => arr,
                Err(err) => {
                    take_exception(env);
                    return Err(host(err));
                }
            };
            let args = [JValue::Object(&arr).as_jni()];
            self.call_void(
                env,
                self.on_frame,
                &args,
                "onDaemonFrame raised an exception",
            )
        })
    }

    fn request_renderer_crash(&self) -> Result<(), TransportError> {
        let mut env = self.vm.attach_current_thread_as_daemon().map_err(host)?;
        env.with_local_frame(8, |env| -> Result<(), TransportError> {
            self.call_void(env, self.on_crash, &[], "onRendererCrashRequested raised")
        })
    }

    fn host_event(&self, kind: u32, value: u32) -> Result<(), TransportError> {
        let mut env = self.vm.attach_current_thread_as_daemon().map_err(host)?;
        env.with_local_frame(8, |env| -> Result<(), TransportError> {
            let args = [
                JValue::Int(kind as i32).as_jni(),
                JValue::Int(value as i32).as_jni(),
            ];
            self.call_void(
                env,
                self.on_host_event,
                &args,
                "onHostEvent raised an exception",
            )
        })
    }

    fn host_request(&self, kind: &str, payload: &str) -> Result<(), TransportError> {
        let mut env = self.vm.attach_current_thread_as_daemon().map_err(host)?;
        env.with_local_frame(8, |env| -> Result<(), TransportError> {
            let kind_ref = match env.new_string(kind) {
                Ok(r) => r,
                Err(err) => {
                    take_exception(env);
                    return Err(host(err));
                }
            };
            let payload_ref = match env.new_string(payload) {
                Ok(r) => r,
                Err(err) => {
                    take_exception(env);
                    return Err(host(err));
                }
            };
            let args = [
                JValue::Object(&kind_ref).as_jni(),
                JValue::Object(&payload_ref).as_jni(),
            ];
            self.call_void(
                env,
                self.on_host_request,
                &args,
                "onHostRequest raised an exception",
            )
        })
    }

    fn persist_provider_key(&self, provider_id: &str, api_key: &str) -> Result<(), TransportError> {
        let mut env = self.vm.attach_current_thread_as_daemon().map_err(host)?;
        env.with_local_frame(8, |env| -> Result<(), TransportError> {
            let id = match env.new_string(provider_id) {
                Ok(r) => r,
                Err(err) => {
                    take_exception(env);
                    return Err(host(err));
                }
            };
            let key = match env.new_string(api_key) {
                Ok(r) => r,
                Err(err) => {
                    take_exception(env);
                    return Err(host(err));
                }
            };
            let args = [JValue::Object(&id).as_jni(), JValue::Object(&key).as_jni()];
            self.call_void(
                env,
                self.on_persist_key,
                &args,
                "onPersistProviderKey raised an exception",
            )
        })
    }
}

/// Describe and clear a pending Java exception; `true` when one was pending.
fn take_exception(env: &mut JNIEnv<'_>) -> bool {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
        true
    } else {
        false
    }
}

#[derive(Debug, Error)]
enum StartError {
    #[error("jni failure: {0}")]
    Jni(#[from] jni::errors::Error),
    #[error("daemon failure: {0}")]
    Daemon(#[from] DaemonError),
}

fn start_daemon(
    env: &mut JNIEnv<'_>,
    service: &JObject<'_>,
    db_path: &JString<'_>,
) -> Result<(), StartError> {
    android_logger::init_once(
        Config::default()
            .with_max_level(LevelFilter::Debug)
            .with_tag("mesa"),
    );
    let path: String = env.get_string(db_path)?.into();
    let vm = env.get_java_vm()?;
    let service_ref = env.new_global_ref(service)?;
    let class = env.get_object_class(service)?;
    let on_frame = env.get_method_id(&class, "onDaemonFrame", "([B)V")?;
    let on_crash = env.get_method_id(&class, "onRendererCrashRequested", "()V")?;
    let on_host_event = env.get_method_id(&class, "onHostEvent", "(II)V")?;
    let on_persist_key = env.get_method_id(
        &class,
        "onPersistProviderKey",
        "(Ljava/lang/String;Ljava/lang/String;)V",
    )?;
    let on_host_request = env.get_method_id(
        &class,
        "onHostRequest",
        "(Ljava/lang/String;Ljava/lang/String;)V",
    )?;
    let transport = Arc::new(JniTransport {
        vm,
        service: service_ref,
        on_frame,
        on_crash,
        on_host_event,
        on_persist_key,
        on_host_request,
    });
    if !global::start(Path::new(&path), transport)? {
        log::info!("mesa daemon was already running");
    }
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeStart(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    service: JObject<'_>,
    db_path: JString<'_>,
) -> jboolean {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        start_daemon(&mut env, &service, &db_path)
    }));
    match result {
        Ok(Ok(())) => JNI_TRUE,
        Ok(Err(err)) => {
            take_exception(&mut env);
            log::error!("nativeStart failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeStart panicked");
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeStop(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) {
    if std::panic::catch_unwind(AssertUnwindSafe(global::stop)).is_err() {
        log::error!("nativeStop panicked");
    }
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeAttachClient(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jlong {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        global::current().map_or(0, |daemon| daemon.attach_client() as jlong)
    }));
    result.unwrap_or(0)
}

#[no_mangle]
pub extern "system" fn Java_com_thamir_mesa_MesaNative_nativeOnMessage(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    frame: JByteArray<'_>,
) -> jboolean {
    /// Upper bound on a single inbound WebMessagePort frame.
    const MAX_INBOUND_FRAME_BYTES: i32 = 16 * 1024 * 1024;
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let len = env.get_array_length(&frame)?;
        if len <= 0 || len > MAX_INBOUND_FRAME_BYTES {
            log::error!("nativeOnMessage rejected frame of {len} bytes");
            return Ok::<bool, jni::errors::Error>(false);
        }
        let bytes = env.convert_byte_array(&frame)?;
        Ok::<bool, jni::errors::Error>(
            global::current().is_some_and(|daemon| daemon.on_message(bytes)),
        )
    }));
    match result {
        Ok(Ok(true)) => JNI_TRUE,
        Ok(Ok(false)) => JNI_FALSE,
        Ok(Err(err)) => {
            take_exception(&mut env);
            log::error!("nativeOnMessage failed: {err}");
            JNI_FALSE
        }
        Err(_) => {
            log::error!("nativeOnMessage panicked");
            JNI_FALSE
        }
    }
}

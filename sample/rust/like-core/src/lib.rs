use jni::{objects::JObject, sys::jstring, JNIEnv};
#[no_mangle]
pub extern "system" fn Java_com_example_like_MainActivity_version(env: JNIEnv, _: JObject) -> jstring {
    env.new_string(rusqlite::version()).unwrap().into_raw()
}

#[no_mangle]
pub extern "system" fn Java_com_star_Main_add(_: *mut (), _: *mut (), one: i32, other: i32) -> i32 {
    one + other
}

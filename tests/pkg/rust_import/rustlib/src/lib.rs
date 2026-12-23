//! A crate with a C surface: `[dependencies.rust]` builds it as a staticlib
//! and binds the header its `#[no_mangle] extern "C"` functions declare.

#[repr(C)]
pub struct Pair {
    pub sum: i32,
    pub product: i32,
}

#[no_mangle]
pub extern "C" fn rust_add(a: i32, b: i32) -> i32 {
    a + b
}

#[no_mangle]
pub extern "C" fn rust_pair(a: i32, b: i32, out: *mut Pair) {
    unsafe {
        *out = Pair {
            sum: a + b,
            product: a * b,
        };
    }
}

#[no_mangle]
pub extern "C" fn rust_scale(value: f64) -> f64 {
    value * 1.5
}

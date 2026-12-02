mod examples;

use examples::ExamplesEngine;
use std::{
    env,
    ffi::{c_char, c_int, c_void, CStr, CString},
    process,
    sync::Arc,
};

const FALLBACK_QML: &str = include_str!("../qml/api_examples.qml");

extern "C" {
    fn examples_run_qt(
        argc: c_int,
        argv: *mut *mut c_char,
        ctx: *mut c_void,
        fallback_qml: *const c_char,
        fallback_qml_len: usize,
    ) -> c_int;
}

/// # Safety
/// `ctx` must point to a live `ExamplesEngine` for the duration of the Qt event loop.
#[no_mangle]
pub unsafe extern "C" fn examples_poll_snapshot_json(ctx: *mut c_void) -> *mut c_char {
    if ctx.is_null() {
        return std::ptr::null_mut();
    }
    let engine = unsafe { &*(ctx as *const ExamplesEngine) };
    let json = engine.snapshot_json();
    match CString::new(json) {
        Ok(cstr) => cstr.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// # Safety
/// `ctx` must point to a live `ExamplesEngine`, `json_cmd` must be a valid NUL-terminated UTF-8 string,
/// and `out_err` must be null or point to writable `*mut c_char` freed via `examples_free_string`.
#[no_mangle]
pub unsafe extern "C" fn examples_send_command_json(
    ctx: *mut c_void,
    json_cmd: *const c_char,
    out_err: *mut *mut c_char,
) -> bool {
    if ctx.is_null() || json_cmd.is_null() {
        return false;
    }
    let engine = unsafe { &*(ctx as *const ExamplesEngine) };
    let raw = unsafe { CStr::from_ptr(json_cmd) }.to_string_lossy();
    match engine.dispatch_json(&raw) {
        Ok(()) => true,
        Err(err) => {
            if !out_err.is_null() {
                if let Ok(cstr) = CString::new(err) {
                    unsafe { *out_err = cstr.into_raw() };
                }
            }
            false
        }
    }
}

/// # Safety
/// `ptr` must be null or a pointer previously returned via `CString::into_raw`.
#[no_mangle]
pub unsafe extern "C" fn examples_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}

fn to_cstring(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap())
}

fn main() {
    let engine = Arc::new(ExamplesEngine::new());
    engine.start_monitors();
    let c_args: Vec<CString> = env::args().map(|arg| to_cstring(&arg)).collect();
    let mut ptrs: Vec<*mut c_char> = c_args
        .iter()
        .map(|arg| arg.as_ptr() as *mut c_char)
        .collect();
    let ctx = Arc::as_ptr(&engine) as *mut c_void;
    let code = unsafe {
        examples_run_qt(
            ptrs.len() as c_int,
            ptrs.as_mut_ptr(),
            ctx,
            FALLBACK_QML.as_ptr() as *const c_char,
            FALLBACK_QML.len(),
        )
    };
    drop(engine);
    if code != 0 {
        process::exit(code);
    }
}

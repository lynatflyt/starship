//! C FFI bridge between the Rust `BenchEngine` and the native Qt 6 Widgets `IPhoneWindow`.

use crate::{
    control::{SimCommand, SimReply},
    BenchEngine,
};
use anyhow::{bail, Result};
use std::ffi::{c_char, c_int, c_void, CStr, CString};

extern "C" {
    fn iphone_bench_run_qt(argc: c_int, argv: *mut *mut c_char, ctx: *mut c_void) -> c_int;
}

/// # Safety
/// `ctx` must be a valid pointer to a live `BenchEngine` for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn iphone_bench_poll_snapshot_json(ctx: *mut c_void) -> *mut c_char {
    if ctx.is_null() {
        return std::ptr::null_mut();
    }
    let engine = unsafe { &*(ctx as *const BenchEngine) };
    let json = engine.snapshot_json();
    match CString::new(json) {
        Ok(cstr) => cstr.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// # Safety
/// `ctx` must point to a live `BenchEngine`, `json_cmd` must be a valid NUL-terminated UTF-8 string,
/// and `out_detail` must be either null or a valid pointer to receive an owned string freed via
/// `iphone_bench_free_string`.
#[no_mangle]
pub unsafe extern "C" fn iphone_bench_send_command_json(
    ctx: *mut c_void,
    json_cmd: *const c_char,
    out_detail: *mut *mut c_char,
) -> bool {
    if ctx.is_null() || json_cmd.is_null() {
        return false;
    }
    let engine = unsafe { &*(ctx as *const BenchEngine) };
    let cmd_str = unsafe { CStr::from_ptr(json_cmd) }.to_string_lossy();
    let result = serde_json::from_str::<SimCommand>(&cmd_str)
        .map_err(|e| format!("invalid command JSON: {e}"))
        .and_then(|cmd| engine.send_command(cmd));

    let set_detail = |text: String| {
        if !out_detail.is_null() {
            if let Ok(cstr) = CString::new(text) {
                unsafe { *out_detail = cstr.into_raw() };
            }
        }
    };

    match result {
        Ok(SimReply::Ok { detail }) => {
            set_detail(detail);
            true
        }
        Ok(SimReply::Status { .. }) => true,
        Ok(SimReply::Err { message }) => {
            set_detail(message);
            false
        }
        Err(err) => {
            set_detail(err);
            false
        }
    }
}

/// # Safety
/// `ptr` must be null or a pointer previously returned by this library via `CString::into_raw`.
#[no_mangle]
pub unsafe extern "C" fn iphone_bench_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}

/// Runs the Qt 6 Widgets `iPhone Bench` window on the main OS thread until closed.
pub fn run_qt_gui(engine: &BenchEngine) -> Result<()> {
    let prog = CString::new("iphone-sim")?;
    let mut argv = [prog.as_ptr() as *mut c_char, std::ptr::null_mut()];
    let ctx = (engine as *const BenchEngine) as *mut c_void;
    let code = unsafe { iphone_bench_run_qt(1, argv.as_mut_ptr(), ctx) };
    if code != 0 {
        bail!("Qt event loop exited with status {code}");
    }
    Ok(())
}

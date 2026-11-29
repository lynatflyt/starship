mod cli;
mod engine;
mod ipc;
mod trace;

use cli::Options;
use engine::{BenchEngine, CommandUpdate};
use std::ffi::{c_char, c_int, c_void, CStr, CString};

extern "C" {
    fn bench_run_qt(argc: c_int, argv: *mut *mut c_char, ctx: *mut c_void) -> c_int;
}

/// # Safety
/// `ctx` must be a valid pointer to a live `BenchEngine` for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn bench_poll_snapshot_json(ctx: *mut c_void) -> *mut c_char {
    if ctx.is_null() {
        return std::ptr::null_mut();
    }
    let engine = unsafe { &*(ctx as *const BenchEngine) };
    let json = engine.shared.snapshot_json();
    match CString::new(json) {
        Ok(cstr) => cstr.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// # Safety
/// `ctx` must point to a live `BenchEngine`, `json_cmd` must be a valid NUL-terminated UTF-8 string,
/// and `out_err` must be either null or a valid pointer to receive an owned string freed via `bench_free_string`.
#[no_mangle]
pub unsafe extern "C" fn bench_send_command_json(
    ctx: *mut c_void,
    json_cmd: *const c_char,
    out_err: *mut *mut c_char,
) -> bool {
    if ctx.is_null() || json_cmd.is_null() {
        return false;
    }
    let engine = unsafe { &*(ctx as *const BenchEngine) };
    let cmd_str = unsafe { CStr::from_ptr(json_cmd) }.to_string_lossy();
    let result = serde_json::from_str::<CommandUpdate>(&cmd_str)
        .map_err(|e| e.to_string())
        .and_then(|upd| engine.send_command(upd));

    match result {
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
/// `ptr` must be null or a pointer previously returned by this library via `CString::into_raw`.
#[no_mangle]
pub unsafe extern "C" fn bench_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}

fn main() -> anyhow::Result<()> {
    let opts = Options::parse()?;
    let engine = BenchEngine::start(&opts)?;

    let prog = CString::new("protostar-bench")?;
    let mut argv = [prog.as_ptr() as *mut c_char, std::ptr::null_mut()];
    let ctx = (&engine as *const BenchEngine) as *mut c_void;
    let code = unsafe { bench_run_qt(1, argv.as_mut_ptr(), ctx) };
    drop(engine);
    if code != 0 {
        anyhow::bail!("Qt event loop exited with status {code}");
    }
    Ok(())
}

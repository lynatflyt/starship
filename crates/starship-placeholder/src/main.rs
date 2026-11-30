use std::{
    ffi::{c_char, c_int, CString},
    process,
};

extern "C" {
    fn placeholder_run_qt(argc: c_int, argv: *mut *mut c_char, label: *const c_char) -> c_int;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let label = args.next().ok_or("usage: starship-placeholder LABEL")?;
    if args.next().is_some() {
        return Err("usage: starship-placeholder LABEL".into());
    }

    let c_args: Vec<CString> = std::env::args()
        .map(|arg| {
            CString::new(arg).unwrap_or_else(|_| CString::new("starship-placeholder").unwrap())
        })
        .collect();
    let mut ptrs: Vec<*mut c_char> = c_args
        .iter()
        .map(|arg| arg.as_ptr() as *mut c_char)
        .collect();
    let c_label = CString::new(label)?;

    let code =
        unsafe { placeholder_run_qt(ptrs.len() as c_int, ptrs.as_mut_ptr(), c_label.as_ptr()) };
    if code != 0 {
        process::exit(code);
    }
    Ok(())
}

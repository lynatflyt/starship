use std::{env, path::PathBuf, process::Command};

fn find_moc() -> String {
    if let Ok(moc) = env::var("QT6_MOC") {
        return moc;
    }
    for candidate in [
        "/usr/lib/qt6/moc",
        "/usr/lib/qt6/libexec/moc",
        "/usr/libexec/qt6/moc",
        "moc",
    ] {
        if Command::new(candidate).arg("-v").output().is_ok() {
            return candidate.to_owned();
        }
    }
    if let Ok(out) = Command::new("qmake6")
        .args(["-query", "QT_HOST_LIBEXECS"])
        .output()
    {
        if out.status.success() {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let path = PathBuf::from(dir).join("moc");
            if path.is_file() {
                return path.to_string_lossy().into_owned();
            }
        }
    }
    panic!("Qt 6 moc compiler not found; set QT6_MOC or install Qt 6 development tools");
}

fn run_moc(moc: &str, header: &str, out_path: &PathBuf) {
    let status = Command::new(moc)
        .arg(header)
        .arg("-o")
        .arg(out_path)
        .status()
        .expect("run Qt 6 moc");
    assert!(
        status.success(),
        "Qt 6 moc failed on {header} with {status}"
    );
}

fn main() {
    for file in [
        "cpp/examples_bridge.h",
        "cpp/examples_window.hpp",
        "cpp/examples_window.cpp",
        "cpp/widget_bridge.h",
        "cpp/widget_window.hpp",
        "cpp/widget_window.cpp",
        "qml/api_examples.qml",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    println!("cargo:rerun-if-env-changed=QT6_MOC");

    let qt = pkg_config::Config::new()
        .probe("Qt6Quick")
        .expect("Qt6Quick pkg-config package is required");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let moc = find_moc();

    let moc_examples = out_dir.join("moc_examples_window.cpp");
    let moc_widget = out_dir.join("moc_widget_window.cpp");
    run_moc(&moc, "cpp/examples_window.hpp", &moc_examples);
    run_moc(&moc, "cpp/widget_window.hpp", &moc_widget);

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .pic(true)
        .flag_if_supported("-std=c++17")
        .include("cpp");
    for path in &qt.include_paths {
        build.include(path);
    }
    for (key, val) in &qt.defines {
        match val {
            Some(v) => build.define(key, v.as_str()),
            None => build.define(key, None),
        };
    }
    build
        .file("cpp/examples_window.cpp")
        .file("cpp/widget_window.cpp")
        .file(&moc_examples)
        .file(&moc_widget)
        .compile("starship_api_examples_qt");
}

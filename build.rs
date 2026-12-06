use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("app_res.o");

    let windres = find_windres();
    let status = Command::new(&windres)
        .args([
            "-i",
            "assets/app.rc",
            "-O",
            "coff",
            "-o",
            obj_path.to_str().expect("valid UTF-8 path"),
        ])
        .status()
        .unwrap_or_else(|e| panic!("Failed to invoke {}: {}", windres, e));

    assert!(status.success(), "windres failed compiling assets/app.rc");
    println!("cargo:rustc-link-arg-bins={}", obj_path.display());
}

fn find_windres() -> String {
    let msys_windres = r"C:\msys64\ucrt64\bin\windres.exe";
    if std::path::Path::new(msys_windres).exists() {
        return msys_windres.to_string();
    }
    "windres".to_string()
}

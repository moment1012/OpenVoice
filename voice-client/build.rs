use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=assets/voice.ico");
    println!("cargo:rerun-if-changed=assets/voice.rc");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let (mut command, file) = if env::var("CARGO_CFG_TARGET_ENV").unwrap() == "msvc" {
        let file = dir.join("voice.res");
        let mut rc = Command::new("rc.exe");
        rc.args(["/nologo", "/fo"])
            .arg(&file)
            .arg("assets/voice.rc");
        (rc, file)
    } else {
        let file = dir.join("voice.o");
        let tool = env::var_os("WINDRES").unwrap_or_else(|| {
            if cfg!(windows) {
                "windres"
            } else {
                "x86_64-w64-mingw32-windres"
            }
            .into()
        });
        let mut rc = Command::new(tool);
        if let Ok(linker) = env::var("RUSTC_LINKER") {
            if linker.contains("gcc") {
                rc.arg(format!("--preprocessor={linker}"))
                    .args(["--preprocessor-arg=-E", "--preprocessor-arg=-xc"]);
            }
        }
        rc.args(["-i", "assets/voice.rc", "-O", "coff", "-o"])
            .arg(&file);
        (rc, file)
    };
    assert!(command
        .status()
        .expect("Windows resource compiler")
        .success());
    println!("cargo:rustc-link-arg-bin=voice-client={}", file.display());
}

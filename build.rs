//! 빌드할 때 exe 안에 아이콘과 버전 정보(assets/icon.rc)를 넣는다.
//!
//! GNU 도구 모음의 `windres`가 .rc 파일을 목적 파일(.o)로 바꾸고, 링커가 그것을 exe에 붙인다.
//! windres가 없으면 아이콘 없이 빌드한다 (경고만 하고 멈추지는 않는다).
//! 아이콘 그림을 바꾸려면 assets/icon.svg 를 고친 뒤 `cargo run --example make_icon`.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "gnu" {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("fconv-res.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "windres".into());
    let status = Command::new(&windres)
        .args(["--input", "assets/icon.rc", "--input-format=rc", "--output-format=coff", "--include-dir", "assets", "--output"])
        .arg(&out)
        .status();
    match status {
        // 목적 파일을 링커에 직접 넘기면 안의 자원(.rsrc)이 그대로 exe에 들어간다
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", out.display()),
        Ok(s) => println!("cargo:warning=windres 실패({s}): exe 아이콘 없이 빌드합니다"),
        Err(e) => println!("cargo:warning=windres를 찾지 못했습니다({e}): exe 아이콘 없이 빌드합니다"),
    }
}

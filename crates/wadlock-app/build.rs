use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winres::WindowsResource::new();
    res.set_language(0x0409)
        .set("CompanyName", "Joscha Riedl")
        .set("ProductName", "WADlock")
        .set(
            "FileDescription",
            "WADlock - game library and launcher for UZDoom",
        )
        .set("OriginalFilename", "wadlock.exe")
        .set("InternalName", "wadlock")
        .set("LegalCopyright", "Copyright (c) 2026 WADlock contributors");

    let host = env::var("HOST").unwrap_or_default();
    if host.contains("windows") {
        res.compile()
            .expect("failed to compile Windows VERSIONINFO resource");
    } else {
        compile_cross_resource(&res).expect("failed to compile Windows VERSIONINFO resource");
    }
}

/// Cross-compiling from Linux/macOS has no Windows `rc.exe`/`windres` setup, so
/// generate the RC file with winres and convert it with LLVM's resource tools
/// into a COFF library the MSVC linker can consume.
fn compile_cross_resource(res: &winres::WindowsResource) -> std::io::Result<()> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let rc_path = out_dir.join("resource.rc");
    let res_path = out_dir.join("resource.res");
    let obj_path = out_dir.join("resource.obj");
    let lib_path = out_dir.join("resource.lib");
    res.write_resource_file(&rc_path)?;

    let status = Command::new("llvm-rc")
        .arg("/FO")
        .arg(&res_path)
        .arg(&rc_path)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("llvm-rc failed"));
    }

    let status = Command::new("llvm-cvtres")
        .arg("/MACHINE:X64")
        .arg(format!("/OUT:{}", obj_path.display()))
        .arg(&res_path)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("llvm-cvtres failed"));
    }

    let status = Command::new("llvm-lib")
        .arg(format!("/OUT:{}", lib_path.display()))
        .arg(&obj_path)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other("llvm-lib failed"));
    }

    // Also pass the COFF resource object directly to the linker; this works
    // with both lld-link (cargo-xwin) and MSVC link.exe.
    println!("cargo:rustc-link-arg={}", display_path(&obj_path));
    Ok(())
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Compiles the Win32 .res icon resources and links each one into its bin.
//!
//! Icons come from `WSA_NEXT_ICON` / `WSA_ICON` / `TWRP_ICON` (set by
//! scripts\build.ps1 after converting assets\icon.png), falling back to
//! assets\icon.ico and assets\twrp.ico for plain `cargo build`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(rc) = env::var("RC") {
        let p = PathBuf::from(&rc);
        if p.is_file() {
            return Some(p);
        }
        if let Ok(found) = which(&rc) {
            return Some(found);
        }
    }
    if let Ok(sdk) = env::var("WindowsSdkDir") {
        let ver = env::var("WindowsSDKVersion").unwrap_or_default();
        let candidates = [
            Path::new(&sdk).join("bin").join(&ver).join("x64").join("rc.exe"),
            Path::new(&sdk).join("bin").join(ver.trim_end_matches('\\')).join("x64").join("rc.exe"),
        ];
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }
    if let Ok(found) = which("rc.exe") {
        return Some(found);
    }
    let kits = Path::new(&env::var("ProgramFiles(x86)").ok()?)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(&kits)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("x64").join("rc.exe").is_file())
        .collect();
    versions.sort();
    versions.pop().map(|v| v.join("x64").join("rc.exe"))
}

fn which(name: &str) -> Result<PathBuf, ()> {
    if let Ok(path) = env::var("PATH") {
        for dir in env::split_paths(&path) {
            let p = dir.join(name);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err(())
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=WSA_NEXT_ICON");
    println!("cargo:rerun-if-env-changed=WSA_ICON");
    println!("cargo:rerun-if-env-changed=TWRP_ICON");
    println!("cargo:rerun-if-env-changed=WSA_NEXT_SETUP_ICON");
    println!("cargo:rerun-if-changed=assets/icon.png");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/twrp.ico");

    let rc = match find_rc() {
        Some(rc) => rc,
        None => {
            println!("cargo:warning=rc.exe not found; exe icon resources skipped");
            return;
        }
    };

    let targets = [
        ("wsa-next", "WSA_NEXT_ICON", "icon.ico"),
        ("wsa", "WSA_ICON", "icon.ico"),
        ("twrp", "TWRP_ICON", "twrp.ico"),
        ("wsa-next-setup", "WSA_NEXT_SETUP_ICON", "icon.ico"),
    ];

    for (bin, var, fallback) in targets {
        let icon = env::var(var)
            .map(PathBuf::from)
            .ok()
            .filter(|p| p.is_file())
            .unwrap_or_else(|| manifest.join("assets").join(fallback));
        if !icon.is_file() {
            println!("cargo:warning=icon for {bin} missing: {}", icon.display());
            continue;
        }
        let icon_abs = fs::canonicalize(&icon).unwrap_or(icon);
        let rc_path = out_dir.join(format!("{bin}.rc"));
        let res_path = out_dir.join(format!("{bin}.res"));
        let escaped = icon_abs.to_string_lossy().replace('\\', "\\\\");
        let rc_text = format!("1 ICON \"{}\"\n", escaped);
        if fs::write(&rc_path, rc_text).is_err() {
            continue;
        }
        let status = Command::new(&rc)
            .arg("/nologo")
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status();
        match status {
            Ok(s) if s.success() => {
                println!("cargo:rustc-link-arg-bin={bin}={}", res_path.display());
            }
            Ok(s) => println!("cargo:warning=rc.exe failed for {bin} (exit {s})"),
            Err(e) => println!("cargo:warning=rc.exe could not run for {bin}: {e}"),
        }
    }
}

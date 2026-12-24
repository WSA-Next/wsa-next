// SPDX-License-Identifier: GPL-3.0-or-later
//! wsa.rs — WSL-like WSA + Termux experience (standalone, compile to WSA.exe)
//!
//! Direct port of wsa.py. Console, print-only, no GUI.

#![windows_subsystem = "console"]

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;

const MARKER_VAR: &str = "WSA_HOME";

type Hkey = *mut core::ffi::c_void;

const HKEY_CURRENT_USER: Hkey = 0x8000_0001u32 as usize as Hkey;
const KEY_ALL_ACCESS: u32 = 0x000F_003F;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_MORE_DATA: i32 = 234;
const HWND_BROADCAST: usize = 0xFFFF;
const WM_SETTINGCHANGE: u32 = 0x001A;
const SMTO_ABORTIFHUNG: u32 = 0x0002;
const FORMAT_MESSAGE_FROM_SYSTEM: u32 = 0x0000_1000;
const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x0000_0200;

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        hkey: Hkey,
        subkey: *const u16,
        options: u32,
        sam: u32,
        result: *mut Hkey,
    ) -> i32;
    fn RegQueryValueExW(
        hkey: Hkey,
        value_name: *const u16,
        reserved: *mut u32,
        value_type: *mut u32,
        data: *mut u8,
        data_len: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: Hkey,
        value_name: *const u16,
        reserved: u32,
        value_type: u32,
        data: *const u8,
        data_len: u32,
    ) -> i32;
    fn RegCloseKey(hkey: Hkey) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn SendMessageTimeoutW(
        hwnd: usize,
        msg: u32,
        wparam: usize,
        lparam: isize,
        flags: u32,
        timeout: u32,
        result: *mut usize,
    ) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn FormatMessageW(
        flags: u32,
        source: *const core::ffi::c_void,
        message_id: u32,
        language_id: u32,
        buffer: *mut u16,
        size: u32,
        args: *const core::ffi::c_void,
    ) -> u32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win_error(code: i32) -> String {
    let code = if code < 0 {
        (code as u32) & 0xFFFF
    } else {
        code as u32
    };
    let mut buf = [0u16; 512];
    let n = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            ptr::null(),
            code,
            0,
            buf.as_mut_ptr(),
            buf.len() as u32,
            ptr::null(),
        )
    };
    let msg = if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
            .trim()
            .trim_end_matches('.')
            .to_string()
    } else {
        format!("error {code}")
    };
    format!("[WinError {code}] {msg}")
}

fn normalize_path(p: &str) -> String {
    // os.path.normcase(os.path.normpath(p.rstrip("\\/")))
    let trimmed = p.trim_end_matches(['\\', '/']);
    let norm = normalize_win(trimmed);
    norm.to_lowercase()
}

fn normalize_win(p: &str) -> String {
    // Approximates ntpath.normpath: separators to backslash, collapse "." and "..".
    let p = p.replace('/', "\\");
    if p.is_empty() {
        return ".".to_string();
    }
    let (prefix, rest) = if let Some(r) = p.strip_prefix("\\\\") {
        // UNC or \\?\ prefix: keep the leading double backslash.
        let mut parts = r.splitn(2, '\\');
        let server = parts.next().unwrap_or("");
        let tail = parts.next().unwrap_or("");
        (format!("\\\\{server}"), tail.to_string())
    } else if p.len() >= 2 && p.as_bytes()[1] == b':' {
        (p[..2].to_string(), p[2..].trim_start_matches('\\').to_string())
    } else if let Some(r) = p.strip_prefix('\\') {
        ("\\".to_string(), r.to_string())
    } else {
        (String::new(), p.clone())
    };
    let absolute = prefix.ends_with(':') || prefix.starts_with('\\');
    let mut out: Vec<&str> = Vec::new();
    for comp in rest.split('\\') {
        match comp {
            "" | "." => {}
            ".." => {
                if let Some(last) = out.last() {
                    if *last != ".." {
                        out.pop();
                        continue;
                    }
                }
                if !absolute {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    let joined = out.join("\\");
    if prefix.is_empty() {
        if joined.is_empty() {
            ".".to_string()
        } else {
            joined
        }
    } else if prefix == "\\" {
        format!("\\{joined}")
    } else if prefix.ends_with(':') {
        if joined.is_empty() {
            format!("{prefix}\\")
        } else {
            format!("{prefix}\\{joined}")
        }
    } else {
        format!("{prefix}\\{joined}")
    }
}

fn get_wsa_launcher_file() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WSA.exe"));
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let s = exe.to_string_lossy().to_string();
    strip_verbatim(&s)
}

fn strip_verbatim(p: &str) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        p.to_string()
    }
}

fn get_wsa_launcher_dir() -> String {
    let file = get_wsa_launcher_file();
    match Path::new(&file).parent() {
        Some(p) => p.to_string_lossy().to_string(),
        None => String::new(),
    }
}

fn dirname(p: &str) -> String {
    let normalized = p.replace('/', "\\");
    match normalized.rfind('\\') {
        Some(idx) => {
            if idx == 0 {
                "\\".to_string()
            } else {
                normalized[..idx].to_string()
            }
        }
        None => String::new(),
    }
}

fn query_value(hkey: Hkey, name: &str) -> Result<Option<(Vec<u8>, u32)>, String> {
    let name_w = wide(name);
    let mut value_type: u32 = 0;
    let mut size: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            ptr::null_mut(),
            &mut value_type,
            ptr::null_mut(),
            &mut size,
        )
    };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if rc != ERROR_SUCCESS {
        return Err(win_error(rc));
    }
    let mut buf = vec![0u8; size as usize];
    loop {
        let mut len = buf.len() as u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null_mut(),
                &mut value_type,
                if buf.is_empty() { ptr::null_mut() } else { buf.as_mut_ptr() },
                &mut len,
            )
        };
        if rc == ERROR_MORE_DATA {
            buf.resize(len as usize, 0);
            continue;
        }
        if rc != ERROR_SUCCESS {
            return Err(win_error(rc));
        }
        buf.truncate(len as usize);
        return Ok(Some((buf, value_type)));
    }
}

fn utf16_bytes_to_string(bytes: &[u8]) -> String {
    let mut units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

fn string_to_utf16_bytes(s: &str) -> Vec<u8> {
    let mut units: Vec<u16> = s.encode_utf16().collect();
    units.push(0);
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for u in units {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes
}

fn register_wsa_in_user_path() {
    if let Err(exc) = try_register_wsa_in_user_path() {
        println!("[WSA] PATH registration failed: {exc}");
    }
}

fn try_register_wsa_in_user_path() -> Result<(), String> {
    let new_file = get_wsa_launcher_file();
    let new_dir = get_wsa_launcher_dir();
    let new_dir_norm = normalize_path(&new_dir);

    let subkey = wide("Environment");
    let mut reg_key: Hkey = ptr::null_mut();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_ALL_ACCESS,
            &mut reg_key,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(win_error(rc));
    }

    let result = (|| -> Result<(), String> {
        let old_wsa_home = match query_value(reg_key, MARKER_VAR)? {
            Some((bytes, _)) => Some(utf16_bytes_to_string(&bytes)),
            None => None,
        };

        let current_path = match query_value(reg_key, "Path")? {
            Some((bytes, _)) => utf16_bytes_to_string(&bytes),
            None => String::new(),
        };

        let mut entries: Vec<String> = current_path
            .split(';')
            .filter(|e| !e.trim().is_empty())
            .map(|e| e.to_string())
            .collect();

        if let Some(old_home) = old_wsa_home.as_deref() {
            if !old_home.is_empty() {
                let old_dir_norm = normalize_path(&dirname(old_home));
                entries.retain(|e| normalize_path(e) != old_dir_norm);
            }
        }

        let already_present = entries.iter().any(|e| normalize_path(e) == new_dir_norm);
        if !already_present {
            entries.push(new_dir.clone());
        }

        let new_path = format!("{};", entries.join(";"));

        let path_w = wide("Path");
        let path_bytes = string_to_utf16_bytes(&new_path);
        let rc = unsafe {
            RegSetValueExW(
                reg_key,
                path_w.as_ptr(),
                0,
                REG_EXPAND_SZ,
                path_bytes.as_ptr(),
                path_bytes.len() as u32,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win_error(rc));
        }

        let marker_w = wide(MARKER_VAR);
        let marker_bytes = string_to_utf16_bytes(&new_file);
        let rc = unsafe {
            RegSetValueExW(
                reg_key,
                marker_w.as_ptr(),
                0,
                REG_SZ,
                marker_bytes.as_ptr(),
                marker_bytes.len() as u32,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win_error(rc));
        }

        Ok(())
    })();

    unsafe {
        RegCloseKey(reg_key);
    }
    result?;

    let env_w = wide("Environment");
    let mut sm_result: usize = 0;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_w.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            5000,
            &mut sm_result,
        );
    }
    Ok(())
}

#[allow(dead_code)]
fn get_python_exe() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WSA.exe"));
    std::fs::canonicalize(&exe)
        .unwrap_or(exe)
        .to_string_lossy()
        .to_string()
}

#[allow(dead_code)]
fn resource_path(relative_path: &str) -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WSA.exe"));
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();

    if let Ok(meipass) = std::env::var("_MEIPASS") {
        if !meipass.is_empty() {
            let p = Path::new(&meipass).join(relative_path);
            if p.exists() {
                return p.to_string_lossy().to_string();
            }
        }
    }
    let p = exe_dir.join(relative_path);
    if p.exists() {
        return p.to_string_lossy().to_string();
    }
    let internal_path = exe_dir.join("_internal").join(relative_path);
    if internal_path.exists() {
        return internal_path.to_string_lossy().to_string();
    }
    let local_base = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    local_base.join(relative_path).to_string_lossy().to_string()
}

fn main() {
    register_wsa_in_user_path();
    println!("WSA — WSL-like WSA + Termux experience");
    println!("Run 'WSA.exe' or type 'wsa' in Windows Terminal for the full experience.");
    println!("See wsa.rs for implementation status — under development.");
    std::process::exit(0);
}

#[allow(dead_code)]
fn _keep_imports(_: OsString) {
    let _ = OsString::from_wide(&[0u16]);
    let _ = Path::new("x").as_os_str().encode_wide();
}

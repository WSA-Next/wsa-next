//! ```cargo
//! [package]
//! edition = "2021"
//! version = "1.2.0"
//! [dependencies]
//! eframe = { version = "0.31.1", default-features = false, features = ["glow", "default_fonts"] }
//! flate2 = "1.1"
//! png = "0.18"
//! ```
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! WSA Next Setup — the project's own Rust installer/uninstaller wizard.
//!
//! Follows the NectarLink setup window (GPL-3.0-or-later): fixed 600x480
//! frameless window, Hive palette (warm paper or charcoal), living comb
//! backdrop, welcome -> working -> done phases, desktop-shortcut toggle and
//! install folder link.
//!
//! The built exe is self-contained: `--embed <payload.7z> <exe>` appends a
//! solid LZMA2 archive (built by 7-Zip, unpacked with Windows' bundled
//! tar.exe), and `--pack <src> <exe>` remains as a pure-Rust deflate
//! fallback. At run time setup reads that payload, elevates through
//! ShellExecuteW("runas") when needed, extracts into Program Files (or the
//! chosen folder), writes shortcuts + the standard uninstall registry key,
//! and leaves a payload-free Uninstall.exe behind.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::f32::consts::TAU;
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    Align, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily,
    FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2,
};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;

const APP_NAME: &str = "WSA Next";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_PUBLISHER: &str = "MR CYBER";
const APP_EXE: &str = "WSA Next.exe";
const UNINSTALL_KEY: &str = r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\WSANext";
const TRAILER_MAGIC_DEFLATE: &[u8; 16] = b"WSANEXT_SETUP_PK";
const TRAILER_MAGIC_7Z: &[u8; 16] = b"WSANEXT_SETUP_7Z";
const TRAILER_LEN: u64 = 28; // u64 archive offset + u32 entry count + 16-byte magic
const ENTRY_HEADER_LEN: usize = 20; // u32 name len + u64 raw len + u64 comp len
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Win32 entry points
// ---------------------------------------------------------------------------

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(
        hwnd: *mut c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
}

fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn launch_elevated(args: &str) -> bool {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    let op = wide("runas");
    let file = wide(&exe.to_string_lossy());
    let params = wide(args);
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            1,
        )
    };
    result > 32
}

fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

// ---------------------------------------------------------------------------
// Command-line helpers
// ---------------------------------------------------------------------------

fn quote_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..=backslashes {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes {
        out.push('\\');
    }
    out.push('"');
    out
}

fn elevation_args(mode: Mode, dir: &Path, desktop: bool) -> String {
    let mut parts: Vec<String> = vec!["--elevated".into()];
    if mode == Mode::Uninstall {
        parts.push("--uninstall".into());
    } else {
        parts.push("--dir".into());
        parts.push(dir.to_string_lossy().into_owned());
        parts.push("--desktop".into());
        parts.push(if desktop { "1".into() } else { "0".into() });
    }
    parts
        .iter()
        .map(|p| quote_arg(p))
        .collect::<Vec<_>>()
        .join(" ")
}

fn default_install_dir() -> PathBuf {
    let base = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join(APP_NAME)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Install,
    Uninstall,
}

#[derive(Clone)]
struct InstallOptions {
    mode: Mode,
    dir: PathBuf,
    desktop: bool,
}

// ---------------------------------------------------------------------------
// Embedded payload: <PE bytes> [entries...] [u64 offset][u32 count][magic]
// Deflate entry = u32 name_len | u64 raw_len | u64 comp_len | name | raw deflate data
// 7z payload    = raw solid .7z archive bytes (extracted via Windows tar.exe)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum PayloadKind {
    Deflate,
    SevenZip,
}

#[derive(Clone, Copy)]
struct PayloadInfo {
    offset: u64,
    count: u32,
    kind: PayloadKind,
}

fn archive_info(exe: &Path) -> Option<PayloadInfo> {
    let mut file = File::open(exe).ok()?;
    let len = file.metadata().ok()?.len();
    if len < TRAILER_LEN {
        return None;
    }
    file.seek(SeekFrom::Start(len - TRAILER_LEN)).ok()?;
    let mut trailer = [0u8; TRAILER_LEN as usize];
    file.read_exact(&mut trailer).ok()?;
    let kind = if &trailer[12..28] == TRAILER_MAGIC_DEFLATE {
        PayloadKind::Deflate
    } else if &trailer[12..28] == TRAILER_MAGIC_7Z {
        PayloadKind::SevenZip
    } else {
        return None;
    };
    let offset = u64::from_le_bytes(trailer[0..8].try_into().ok()?);
    let count = u32::from_le_bytes(trailer[8..12].try_into().ok()?);
    if offset >= len - TRAILER_LEN || count == 0 || count > 200_000 {
        return None;
    }
    Some(PayloadInfo { offset, count, kind })
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("Could not read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| format!("Could not inspect {}: {e}", path.display()))?;
        if file_type.is_dir() {
            collect_files(base, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|_| format!("Path escaped payload root: {}", path.display()))?;
            let mut parts = Vec::new();
            for comp in rel.components() {
                match comp {
                    Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
                    _ => return Err(format!("Unsupported payload path: {}", path.display())),
                }
            }
            if parts.is_empty() {
                continue;
            }
            out.push((parts.join("/"), path));
        }
    }
    Ok(())
}

fn strip_existing_payload(target_exe: &Path) -> Result<(), String> {
    if let Some(info) = archive_info(target_exe) {
        let file = OpenOptions::new()
            .write(true)
            .open(target_exe)
            .map_err(|e| format!("{}: {e}", target_exe.display()))?;
        file.set_len(info.offset)
            .map_err(|e| format!("{}: {e}", target_exe.display()))?;
    }
    Ok(())
}

fn pack_payload(src_dir: &Path, target_exe: &Path) -> Result<usize, String> {
    if !src_dir.is_dir() {
        return Err(format!("Payload source not found: {}", src_dir.display()));
    }
    if !target_exe.is_file() {
        return Err(format!("Setup exe not found: {}", target_exe.display()));
    }
    // Re-packing the same exe: strip any old archive first.
    strip_existing_payload(target_exe)?;

    let mut files = Vec::new();
    collect_files(src_dir, src_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.is_empty() {
        return Err("Payload folder is empty.".into());
    }

    let mut out = OpenOptions::new()
        .append(true)
        .open(target_exe)
        .map_err(|e| format!("{}: {e}", target_exe.display()))?;
    let archive_offset = out
        .metadata()
        .map_err(|e| format!("{}: {e}", target_exe.display()))?
        .len();

    for (rel, path) in &files {
        let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
        encoder
            .write_all(&data)
            .map_err(|e| format!("{rel}: {e}"))?;
        let compressed = encoder.finish().map_err(|e| format!("{rel}: {e}"))?;
        let name = rel.as_bytes();
        let name_len = u32::try_from(name.len()).map_err(|_| "payload name too long")?;
        out.write_all(&name_len.to_le_bytes())
            .and_then(|_| out.write_all(&(data.len() as u64).to_le_bytes()))
            .and_then(|_| out.write_all(&(compressed.len() as u64).to_le_bytes()))
            .and_then(|_| out.write_all(name))
            .and_then(|_| out.write_all(&compressed))
            .map_err(|e| format!("{rel}: {e}"))?;
    }
    out.write_all(&archive_offset.to_le_bytes())
        .and_then(|_| out.write_all(&(files.len() as u32).to_le_bytes()))
        .and_then(|_| out.write_all(TRAILER_MAGIC_DEFLATE))
        .and_then(|_| out.flush())
        .map_err(|e| format!("{}: {e}", target_exe.display()))?;
    Ok(files.len())
}

fn tar_program() -> String {
    let system_tar = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("tar.exe");
    if system_tar.is_file() {
        system_tar.to_string_lossy().into_owned()
    } else {
        "tar".to_owned()
    }
}

/// Lists a .7z archive through Windows' bundled bsdtar and validates every
/// member path before anything is extracted. Returns the number of files.
fn validate_tar_archive(program: &str, archive: &Path) -> Result<u32, String> {
    let output = hidden_command(program)
        .arg("-tf")
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not start the archive reader: {e}"))?;
    if !output.status.success() {
        return Err("The compressed setup payload could not be read.".into());
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    let mut files = 0u32;
    for raw in listing.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let is_dir = line.ends_with('/');
        let clean = line.trim_end_matches('/');
        if clean.is_empty()
            || clean.starts_with('/')
            || clean.starts_with('\\')
            || clean.contains(':')
        {
            return Err("The setup payload contains an unsafe path.".into());
        }
        if clean
            .split(['/', '\\'])
            .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err("The setup payload contains an unsafe path.".into());
        }
        if !is_dir {
            files = files.saturating_add(1);
        }
    }
    if files == 0 {
        return Err("The setup payload archive is empty.".into());
    }
    Ok(files)
}

/// Appends a pre-built solid LZMA2 .7z archive to the setup exe.
fn embed_payload(archive: &Path, target_exe: &Path) -> Result<u32, String> {
    if !archive.is_file() {
        return Err(format!("Payload archive not found: {}", archive.display()));
    }
    if !target_exe.is_file() {
        return Err(format!("Setup exe not found: {}", target_exe.display()));
    }
    let archive_len = fs::metadata(archive)
        .map_err(|e| format!("{}: {e}", archive.display()))?
        .len();
    if archive_len == 0 || archive_len > MAX_ARCHIVE_BYTES {
        return Err(format!("Payload archive has an invalid size: {}", archive.display()));
    }
    let count = validate_tar_archive(&tar_program(), archive)?;
    strip_existing_payload(target_exe)?;

    let mut out = OpenOptions::new()
        .append(true)
        .open(target_exe)
        .map_err(|e| format!("{}: {e}", target_exe.display()))?;
    let archive_offset = out
        .metadata()
        .map_err(|e| format!("{}: {e}", target_exe.display()))?
        .len();
    let mut input = BufReader::new(
        File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?,
    );
    let copied = std::io::copy(&mut input, &mut out)
        .map_err(|e| format!("Could not embed the payload archive: {e}"))?;
    if copied != archive_len {
        return Err("Could not embed the complete payload archive.".into());
    }
    out.write_all(&archive_offset.to_le_bytes())
        .and_then(|_| out.write_all(&count.to_le_bytes()))
        .and_then(|_| out.write_all(TRAILER_MAGIC_7Z))
        .and_then(|_| out.flush())
        .map_err(|e| format!("{}: {e}", target_exe.display()))?;
    Ok(count)
}

fn safe_relative(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.len() > 1024 || name.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn extract_payload(
    exe: &Path,
    info: PayloadInfo,
    dest: &Path,
    on_progress: impl FnMut(f32),
) -> Result<(), String> {
    match info.kind {
        PayloadKind::Deflate => {
            extract_deflate_payload(exe, info.offset, info.count, dest, on_progress)
        }
        PayloadKind::SevenZip => extract_7z_payload(exe, info.offset, dest, on_progress),
    }
}

fn extract_deflate_payload(
    exe: &Path,
    archive_offset: u64,
    count: u32,
    dest: &Path,
    mut on_progress: impl FnMut(f32),
) -> Result<(), String> {
    const MAX_RAW: u64 = 1024 * 1024 * 1024;
    const MAX_COMP: u64 = 1024 * 1024 * 1024;

    let mut file = File::open(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    file.seek(SeekFrom::Start(archive_offset))
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    let mut reader = BufReader::new(file);

    for index in 0..count {
        let mut header = [0u8; ENTRY_HEADER_LEN];
        reader
            .read_exact(&mut header)
            .map_err(|_| "The setup payload is incomplete.".to_string())?;
        let name_len = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        let raw_len = u64::from_le_bytes(header[4..12].try_into().unwrap());
        let comp_len = u64::from_le_bytes(header[12..20].try_into().unwrap());
        if name_len == 0 || name_len > 1024 || raw_len > MAX_RAW || comp_len > MAX_COMP {
            return Err("The setup payload has an invalid entry.".into());
        }
        let mut name_bytes = vec![0u8; name_len];
        reader
            .read_exact(&mut name_bytes)
            .map_err(|_| "The setup payload is incomplete.".to_string())?;
        let name = String::from_utf8(name_bytes)
            .map_err(|_| "The setup payload has an invalid file name.".to_string())?;
        let rel = safe_relative(&name)
            .ok_or_else(|| format!("The setup payload contains an unsafe path: {name}"))?;

        let mut compressed = vec![0u8; comp_len as usize];
        reader
            .read_exact(&mut compressed)
            .map_err(|_| "The setup payload is incomplete.".to_string())?;

        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        }
        let mut decoder = DeflateDecoder::new(&compressed[..]);
        let mut output = BufWriter::new(
            File::create(&target).map_err(|e| format!("Could not create {}: {e}", target.display()))?,
        );
        let mut buffer = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            let n = decoder
                .read(&mut buffer)
                .map_err(|e| format!("Could not unpack {name}: {e}"))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > raw_len {
                return Err(format!("Unpacked size mismatch for {name}."));
            }
            output
                .write_all(&buffer[..n])
                .map_err(|e| format!("Could not write {}: {e}", target.display()))?;
        }
        output
            .flush()
            .map_err(|e| format!("Could not write {}: {e}", target.display()))?;
        if written != raw_len {
            return Err(format!("Unpacked size mismatch for {name}."));
        }
        let _ = &rel;
        on_progress((index + 1) as f32 / count as f32);
    }
    Ok(())
}

fn extract_7z_payload(
    exe: &Path,
    archive_offset: u64,
    dest: &Path,
    mut on_progress: impl FnMut(f32),
) -> Result<(), String> {
    let mut source = File::open(exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let total_len = source
        .metadata()
        .map_err(|e| format!("{}: {e}", exe.display()))?
        .len();
    let trailer_start = total_len
        .checked_sub(TRAILER_LEN)
        .ok_or_else(|| "The setup payload is incomplete.".to_string())?;
    if archive_offset >= trailer_start {
        return Err("The setup payload is incomplete.".into());
    }
    let archive_len = trailer_start - archive_offset;
    if archive_len == 0 || archive_len > MAX_ARCHIVE_BYTES {
        return Err("The setup payload has an invalid size.".into());
    }

    let archive_path = unique_temp("payload.7z");
    let result = (|| -> Result<(), String> {
        source
            .seek(SeekFrom::Start(archive_offset))
            .map_err(|e| format!("{}: {e}", exe.display()))?;
        {
            let mut writer = BufWriter::new(
                File::create(&archive_path)
                    .map_err(|e| format!("Could not prepare the payload archive: {e}"))?,
            );
            let mut limited = (&mut source).take(archive_len);
            let copied = std::io::copy(&mut limited, &mut writer)
                .map_err(|e| format!("Could not read the setup payload: {e}"))?;
            if copied != archive_len {
                return Err("The setup payload is incomplete.".into());
            }
            writer
                .flush()
                .map_err(|e| format!("Could not prepare the payload archive: {e}"))?;
        }

        let program = tar_program();
        let file_count = validate_tar_archive(&program, &archive_path)?;
        let _ = file_count;
        fs::create_dir_all(dest)
            .map_err(|e| format!("Could not create {}: {e}", dest.display()))?;

        let mut child = hidden_command(&program)
            .arg("-xf")
            .arg(&archive_path)
            .arg("-C")
            .arg(dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start the archive reader: {e}"))?;
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    let elapsed = started.elapsed().as_secs_f32();
                    let eased = 1.0 - (-elapsed / 2.5).exp();
                    on_progress((0.04 + 0.92 * eased).min(0.96));
                    thread::sleep(Duration::from_millis(80));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(format!("Could not wait for the archive reader: {e}"));
                }
            }
        };
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        if !status.success() {
            let detail = stderr.trim();
            return Err(if detail.is_empty() {
                "Could not unpack the compressed setup payload.".into()
            } else {
                format!("Could not unpack the compressed setup payload: {detail}")
            });
        }
        on_progress(1.0);
        Ok(())
    })();
    let _ = fs::remove_file(&archive_path);
    result
}

fn copy_dir_with_progress(
    src: &Path,
    dest: &Path,
    mut on_progress: impl FnMut(f32),
) -> Result<(), String> {
    let mut files = Vec::new();
    collect_files(src, src, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let total = files.len().max(1);
    for (index, (rel, path)) in files.iter().enumerate() {
        let rel_path = safe_relative(rel).ok_or_else(|| format!("Unsafe path: {rel}"))?;
        let target = dest.join(rel_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        }
        fs::copy(path, &target)
            .map_err(|e| format!("Could not copy {}: {e}", path.display()))?;
        on_progress((index + 1) as f32 / total as f32);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Install / uninstall worker
// ---------------------------------------------------------------------------

enum UiMsg {
    Progress(f32, String),
    Done,
    Failed(String),
}

fn send_progress(tx: &mpsc::Sender<UiMsg>, value: f32, text: &str) {
    let _ = tx.send(UiMsg::Progress(value.clamp(0.0, 1.0), text.to_owned()));
}

fn kill_apps() {
    for image in [APP_EXE, "WSA.exe", "Twrp.exe"] {
        let _ = hidden_command("taskkill")
            .args(["/F", "/IM", image, "/T"])
            .output();
    }
    thread::sleep(Duration::from_millis(300));
}

fn unique_temp(name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("wsanext-{}-{}-{name}", std::process::id(), stamp))
}

fn run_powershell(script: &str, args: &[String]) -> Result<String, String> {
    let path = unique_temp("helper.ps1");
    fs::write(&path, script).map_err(|e| format!("Could not write helper script: {e}"))?;
    let output = hidden_command("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&path)
        .args(args)
        .output();
    let _ = fs::remove_file(&path);
    let output = output.map_err(|e| format!("Could not start PowerShell: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "Windows could not create the shortcuts.".into()
        } else {
            format!("Shortcut helper failed: {stderr}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

const SHORTCUT_SCRIPT: &str = r#"param(
    [Parameter(Mandatory=$true)][string]$InstallDir,
    [string]$DesktopShortcut = '0'
)
$ErrorActionPreference = 'Stop'
$ws = New-Object -ComObject WScript.Shell
$programs = [Environment]::GetFolderPath('Programs')
$desktop = [Environment]::GetFolderPath('Desktop')
$folder = Join-Path $programs 'WSA Next'
New-Item -ItemType Directory -Force -Path $folder | Out-Null
function Add-Link([string]$Path, [string]$Target, [string]$Description) {
    $link = $ws.CreateShortcut($Path)
    $link.TargetPath = $Target
    $link.WorkingDirectory = $InstallDir
    $link.Description = $Description
    $link.IconLocation = $Target
    $link.Save()
}
Add-Link (Join-Path $folder 'WSA Next.lnk') (Join-Path $InstallDir 'WSA Next.exe') 'WSA Next'
Add-Link (Join-Path $folder 'WSA.lnk') (Join-Path $InstallDir 'WSA.exe') 'WSA for Windows Terminal'
Add-Link (Join-Path $folder 'Twrp.lnk') (Join-Path $InstallDir 'Twrp.exe') 'Twrp'
Add-Link (Join-Path $folder 'Uninstall WSA Next.lnk') (Join-Path $InstallDir 'Uninstall.exe') 'Uninstall WSA Next'
if ($DesktopShortcut -eq '1') {
    Add-Link (Join-Path $desktop 'WSA Next.lnk') (Join-Path $InstallDir 'WSA Next.exe') 'WSA Next'
}
"#;

const REMOVE_SHORTCUTS_SCRIPT: &str = r#"$ErrorActionPreference = 'SilentlyContinue'
$programs = [Environment]::GetFolderPath('Programs')
$desktop = [Environment]::GetFolderPath('Desktop')
Remove-Item -LiteralPath (Join-Path $desktop 'WSA Next.lnk') -Force
Remove-Item -LiteralPath (Join-Path $programs 'WSA Next') -Recurse -Force
exit 0
"#;

fn create_shortcuts(dir: &Path, desktop: bool) -> Result<(), String> {
    run_powershell(
        SHORTCUT_SCRIPT,
        &[
            "-InstallDir".to_owned(),
            dir.to_string_lossy().into_owned(),
            "-DesktopShortcut".to_owned(),
            if desktop { "1".into() } else { "0".into() },
        ],
    )
    .map(|_| ())
}

fn remove_shortcuts() -> Result<(), String> {
    run_powershell(REMOVE_SHORTCUTS_SCRIPT, &[]).map(|_| ())
}

fn reg_add(name: &str, kind: &str, value: &str) -> Result<(), String> {
    let status = hidden_command("reg")
        .args([
            "add",
            UNINSTALL_KEY,
            "/v",
            name,
            "/t",
            kind,
            "/d",
            value,
            "/f",
        ])
        .output()
        .map_err(|e| format!("Could not update the uninstall entry: {e}"))?;
    if !status.status.success() {
        return Err("Could not write the Apps & features entry.".into());
    }
    Ok(())
}

fn write_registry(dir: &Path, estimated_kb: u32) -> Result<(), String> {
    let uninstaller = dir.join("Uninstall.exe").to_string_lossy().into_owned();
    let quoted = format!("\"{uninstaller}\"");
    let display_icon = dir.join(APP_EXE).to_string_lossy().into_owned();
    let location = dir.to_string_lossy().into_owned();
    let size = estimated_kb.max(1).to_string();
    reg_add("DisplayName", "REG_SZ", APP_NAME)?;
    reg_add("DisplayVersion", "REG_SZ", APP_VERSION)?;
    reg_add("Publisher", "REG_SZ", APP_PUBLISHER)?;
    reg_add("InstallLocation", "REG_SZ", &location)?;
    reg_add("UninstallString", "REG_SZ", &quoted)?;
    reg_add("QuietUninstallString", "REG_SZ", &quoted)?;
    reg_add("DisplayIcon", "REG_SZ", &display_icon)?;
    reg_add("NoModify", "REG_DWORD", "1")?;
    reg_add("NoRepair", "REG_DWORD", "1")?;
    reg_add("EstimatedSize", "REG_DWORD", &size)?;
    Ok(())
}

fn delete_registry() {
    let _ = hidden_command("reg")
        .args(["delete", UNINSTALL_KEY, "/f"])
        .output();
}

fn dir_size_kb(dir: &Path) -> u32 {
    fn walk(dir: &Path, total: &mut u64) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                if let Ok(meta) = entry.metadata() {
                    if meta.is_dir() {
                        walk(&path, total);
                    } else {
                        *total = total.saturating_add(meta.len());
                    }
                }
            }
        }
    }
    let mut bytes = 0u64;
    walk(dir, &mut bytes);
    (bytes / 1024).min(u32::MAX as u64) as u32
}

fn write_uninstaller(self_exe: &Path, dir: &Path) -> Result<(), String> {
    let data = fs::read(self_exe).map_err(|e| format!("Could not read setup: {e}"))?;
    let keep_len = archive_info(self_exe)
        .map(|info| info.offset)
        .unwrap_or(data.len() as u64)
        .min(data.len() as u64) as usize;
    fs::write(dir.join("Uninstall.exe"), &data[..keep_len])
        .map_err(|e| format!("Could not write Uninstall.exe: {e}"))
}

fn run_install(opts: &InstallOptions, tx: &mpsc::Sender<UiMsg>) -> Result<(), String> {
    let dir = &opts.dir;
    send_progress(tx, 0.03, "Closing running apps...");
    kill_apps();

    if dir.parent().is_none() || dir.file_name().is_none() {
        return Err("Choose a valid install folder.".into());
    }
    if dir.exists() {
        let ours = dir.join(APP_EXE).is_file() || dir.join("Uninstall.exe").is_file();
        let empty = fs::read_dir(dir)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        let default_dir = dir == &default_install_dir();
        if !(ours || empty || default_dir) {
            return Err(format!(
                "{} already has other files in it. Pick an empty folder or the WSA Next folder.",
                dir.display()
            ));
        }
        fs::remove_dir_all(dir)
            .map_err(|e| format!("Could not clear {}: {e}", dir.display()))?;
    }
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    if !dir.is_dir() {
        return Err(format!("Could not create {}", dir.display()));
    }

    let self_exe = std::env::current_exe().map_err(|e| format!("Could not locate setup: {e}"))?;
    send_progress(tx, 0.08, "Copying program files...");
    if let Some(info) = archive_info(&self_exe) {
        let label = match info.kind {
            PayloadKind::SevenZip => "Extracting program files...",
            PayloadKind::Deflate => "Copying program files...",
        };
        send_progress(tx, 0.08, label);
        extract_payload(&self_exe, info, dir, |p| {
            send_progress(tx, 0.08 + 0.70 * p, label);
        })?;
    } else {
        let exe_dir = self_exe.parent().unwrap_or_else(|| Path::new("."));
        let sibling = exe_dir.join(APP_NAME);
        let source = if sibling.join(APP_EXE).is_file() {
            sibling
        } else if exe_dir.join(APP_EXE).is_file() && exe_dir != dir {
            exe_dir.to_path_buf()
        } else {
            return Err(
                "Setup payload is missing. Rebuild with scripts\\build.ps1 or run it next to the WSA Next folder."
                    .into(),
            );
        };
        copy_dir_with_progress(&source, dir, |p| {
            send_progress(tx, 0.08 + 0.70 * p, "Copying program files...");
        })?;
    }

    send_progress(tx, 0.80, "Adding the uninstaller...");
    write_uninstaller(&self_exe, dir)?;

    send_progress(tx, 0.86, "Creating shortcuts...");
    create_shortcuts(dir, opts.desktop)?;

    send_progress(tx, 0.94, "Registering WSA Next...");
    write_registry(dir, dir_size_kb(dir))?;

    send_progress(tx, 1.0, "Finishing up...");
    Ok(())
}

fn run_uninstall(opts: &InstallOptions, tx: &mpsc::Sender<UiMsg>) -> Result<(), String> {
    let dir = &opts.dir;
    send_progress(tx, 0.08, "Closing running apps...");
    kill_apps();

    send_progress(tx, 0.28, "Removing shortcuts...");
    let _ = remove_shortcuts();

    send_progress(tx, 0.45, "Removing registry entries...");
    delete_registry();

    send_progress(tx, 0.60, "Removing program files...");
    let self_exe = std::env::current_exe().ok();
    let self_name = self_exe
        .as_ref()
        .and_then(|p| p.file_name().map(|n| n.to_os_string()));
    let same_dir = match (&self_exe, dir.canonicalize()) {
        (Some(exe), Ok(dir_real)) => exe
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .map(|p| p == dir_real)
            .unwrap_or(false),
        _ => false,
    };
    if dir.exists() {
        if same_dir {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.filter_map(|e| e.ok()) {
                    if Some(entry.file_name()) == self_name {
                        continue;
                    }
                    let path = entry.path();
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        let _ = fs::remove_dir_all(&path);
                    } else {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        } else {
            let _ = fs::remove_dir_all(dir);
        }
    }

    send_progress(tx, 1.0, "Finishing up...");
    Ok(())
}

fn spawn_worker(opts: InstallOptions, tx: mpsc::Sender<UiMsg>) {
    thread::spawn(move || {
        let result = match opts.mode {
            Mode::Install => run_install(&opts, &tx),
            Mode::Uninstall => run_uninstall(&opts, &tx),
        };
        match result {
            Ok(()) => {
                let _ = tx.send(UiMsg::Done);
            }
            Err(message) => {
                let _ = tx.send(UiMsg::Failed(message));
            }
        }
    });
}

fn schedule_cleanup(dir: &Path) {
    let command = format!(
        "ping -n 2 127.0.0.1 >nul & rmdir /s /q \"{}\"",
        dir.display()
    );
    let _ = hidden_command("cmd").arg("/C").arg(command).spawn();
}

fn exe_inside_dir(dir: &Path) -> bool {
    let Some(exe) = std::env::current_exe().ok() else {
        return false;
    };
    let Some(parent) = exe.parent() else {
        return false;
    };
    match (parent.canonicalize(), dir.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Fonts: Windows system faces (Segoe UI + Consolas), no bundled font files
// ---------------------------------------------------------------------------

fn windows_fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts")
}

fn load_system_font(fonts: &mut FontDefinitions, key: &str, file: &str) -> bool {
    match fs::read(windows_fonts_dir().join(file)) {
        Ok(bytes) => {
            fonts
                .font_data
                .insert(key.to_owned(), Arc::new(FontData::from_owned(bytes)));
            true
        }
        Err(_) => false,
    }
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let regular = load_system_font(&mut fonts, "Segoe UI", "segoeui.ttf");
    let semibold = load_system_font(&mut fonts, "Segoe UI Semibold", "seguisb.ttf");
    let bold = load_system_font(&mut fonts, "Segoe UI Bold", "segoeuib.ttf");
    let mono = load_system_font(&mut fonts, "Consolas", "consola.ttf");

    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    if regular {
        prop.insert(0, "Segoe UI".to_owned());
    }
    let prop_fallback = prop.clone();
    for (family, loaded) in [
        ("Segoe UI Medium", semibold || regular),
        ("Segoe UI SemiBold", semibold || regular),
        ("Segoe UI Bold", bold || regular),
    ] {
        let chain = if loaded {
            vec!["Segoe UI".to_owned()]
        } else {
            prop_fallback.clone()
        };
        fonts.families.insert(FontFamily::Name(family.into()), chain);
    }
    let mono_chain = fonts.families.entry(FontFamily::Monospace).or_default();
    if mono {
        mono_chain.insert(0, "Consolas".to_owned());
    }
    ctx.set_fonts(fonts);
}

#[derive(Clone, Copy)]
enum Weight {
    Regular,
    SemiBold,
    Bold,
}

fn font(size: f32, weight: Weight) -> FontId {
    let family = match weight {
        Weight::Regular => FontFamily::Proportional,
        Weight::SemiBold => FontFamily::Name("Segoe UI SemiBold".into()),
        Weight::Bold => FontFamily::Name("Segoe UI Bold".into()),
    };
    FontId::new(size, family)
}

// ---------------------------------------------------------------------------
// Palette + comb backdrop (Hive, matching SetupWindow.qml)
// ---------------------------------------------------------------------------

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn rgba(hex: u32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (hex >> 16) as u8,
        (hex >> 8) as u8,
        hex as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

#[derive(Clone, Copy)]
struct Pal {
    bg: Color32,
    ink: Color32,
    muted: Color32,
    honey: Color32,
    on_honey: Color32,
    track: Color32,
    danger: Color32,
    panel: Color32,
    comb_line: Color32,
    comb_glow: Color32,
}

impl Pal {
    fn new(dark: bool, removing: bool) -> Self {
        if dark {
            Self {
                bg: rgb(0x121214),
                ink: rgb(0xEDE6DD),
                muted: rgb(0xA39A90),
                honey: rgb(0xFFB95F),
                on_honey: rgb(0x2C1600),
                track: Color32::from_rgba_unmultiplied(255, 255, 255, 20),
                danger: rgb(0xF0A39C),
                panel: rgb(0x1C1B1D),
                comb_line: if removing {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 23)
                } else {
                    Color32::from_rgba_unmultiplied(255, 186, 94, 56)
                },
                comb_glow: if removing {
                    Color32::from_rgba_unmultiplied(140, 133, 122, 140)
                } else {
                    Color32::from_rgba_unmultiplied(255, 158, 46, 191)
                },
            }
        } else {
            Self {
                bg: rgb(0xFFF8F3),
                ink: rgb(0x1F1B16),
                muted: rgb(0x6B5E52),
                honey: rgb(0x8A5100),
                on_honey: rgb(0xFFFFFF),
                track: Color32::from_rgba_unmultiplied(31, 26, 20, 20),
                danger: rgb(0x9E2B25),
                panel: rgb(0xFFFFFF),
                comb_line: if removing {
                    Color32::from_rgba_unmultiplied(77, 66, 56, 15)
                } else {
                    Color32::from_rgba_unmultiplied(138, 81, 0, 22)
                },
                comb_glow: if removing {
                    Color32::from_rgba_unmultiplied(184, 173, 158, 140)
                } else {
                    Color32::from_rgba_unmultiplied(255, 184, 94, 204)
                },
            }
        }
    }
}

fn detect_dark() -> bool {
    let output = hidden_command("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.contains("AppsUseLightTheme") && l.trim_end().ends_with("0x0")),
        Err(_) => false,
    }
}

struct CombBackdrop {
    tex: Option<TextureHandle>,
    start: Instant,
    last: f64,
    sig: (u32, u32, u32, u32, u32, u32, u32, bool),
}

#[derive(Clone, Copy)]
struct CombStyle {
    line: [f32; 4],
    glow: [f32; 4],
    strength: f32,
    origin: (f32, f32),
    reveal_seconds: f32,
}

impl Default for CombBackdrop {
    fn default() -> Self {
        Self {
            tex: None,
            start: Instant::now(),
            last: -1.0,
            sig: (0, 0, 0, 0, 0, 0, 0, false),
        }
    }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn fract(x: f32) -> f32 {
    x - x.floor()
}

fn hex_coords(px: f32, py: f32) -> (f32, f32, f32, f32) {
    let sx = 1.0f32;
    let sy = 1.7320508f32;
    let cx = ((px / sx) + 0.5).floor();
    let cy = ((py / sy) + 0.5).floor();
    let cx2 = (((px - 0.5) / sx) + 0.5).floor();
    let cy2 = (((py - 1.0) / sy) + 0.5).floor();
    let hx = px - cx * sx;
    let hy = py - cy * sy;
    let hx2 = px - (cx2 + 0.5) * sx;
    let hy2 = py - (cy2 + 0.5) * sy;
    if hx * hx + hy * hy < hx2 * hx2 + hy2 * hy2 {
        (hx, hy, cx, cy)
    } else {
        (hx2, hy2, cx2 + 0.5, cy2 + 0.5)
    }
}

fn hex_dist(x: f32, y: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    (ax * 0.5 + ay * 0.8660254).max(ax)
}

fn hash2(x: f32, y: f32) -> f32 {
    fract((x * 127.1 + y * 311.7).sin() * 43758.5453)
}

impl CombBackdrop {
    fn paint(&mut self, ui: &Ui, rect: Rect, style: CombStyle) {
        let now = self.start.elapsed().as_secs_f64();
        let ppp = ui.ctx().pixels_per_point();
        let max_w = 560.0;
        let scale = ((rect.width() * ppp) / max_w).max(1.0);
        let w = ((rect.width() * ppp) / scale).round().max(1.0) as usize;
        let h = ((rect.height() * ppp) / scale).round().max(1.0) as usize;
        let sig = (
            w as u32,
            h as u32,
            style
                .line
                .iter()
                .fold(0u32, |a, v| a.wrapping_mul(31).wrapping_add(v.to_bits())),
            style
                .glow
                .iter()
                .fold(0u32, |a, v| a.wrapping_mul(31).wrapping_add(v.to_bits())),
            style.strength.to_bits(),
            style.origin.0.to_bits(),
            style.origin.1.to_bits(),
            true,
        );
        let need = self.tex.is_none() || self.sig != sig || (now - self.last) >= 0.033;
        if need {
            let t = now as f32;
            let k = w as f32 / rect.width().max(1.0);
            let cell = 24.0 * k;
            let diag = ((w * w + h * h) as f32).sqrt();
            let origin = (style.origin.0 * k, style.origin.1 * k);
            let reveal = if style.reveal_seconds > 0.0 {
                let g = (t / style.reveal_seconds).clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - g).powi(3);
                eased * diag
            } else {
                diag
            };
            let reach = 0.62_f32;
            let pulse_reach = 0.75_f32;
            let mut pixels = Vec::with_capacity(w * h);
            for y in 0..h {
                for x in 0..w {
                    let px = x as f32;
                    let py = y as f32;
                    let dx = px - origin.0;
                    let dy = py - origin.1;
                    let d = (dx * dx + dy * dy).sqrt();
                    let (hx, hy, _, hz) = hex_coords(dx / cell, dy / cell);
                    let edge = 0.5 - hex_dist(hx, hy);
                    let line_width = 1.5 / cell;
                    let line = 1.0 - smoothstep(0.0, line_width, edge);
                    let grown = 1.0 - smoothstep(reveal - 90.0 * k, reveal, d);
                    let falloff = (-d / (diag * reach)).exp();
                    let breathe = 0.78 + 0.22 * (t * TAU / 6.0).sin();
                    let tt = fract(t / 4.5);
                    let ring_radius = tt * diag * pulse_reach;
                    let ring = (-((d - ring_radius) / (70.0 * k)).powi(2)).exp() * (1.0 - tt);
                    let shade = 0.75 + 0.5 * hash2(hz, hz * 1.37);
                    let line_a = line * grown * falloff * breathe * shade * 1.6
                        + line * grown * ring * 1.8;
                    let fill_a = grown * ring * 0.08 * shade;
                    let glow_a = (-d / (150.0 * k)).exp() * breathe * 0.32 * grown;
                    let l = style.line;
                    let g = style.glow;
                    let kk = style.strength;
                    let ra = (line_a * l[3] + (glow_a + fill_a) * g[3]).clamp(0.0, 1.0) * kk;
                    if ra <= 0.001 {
                        pixels.push(Color32::TRANSPARENT);
                    } else {
                        let r = (l[0] * line_a * l[3] + g[0] * (glow_a + fill_a) * g[3]) / ra;
                        let gr = (l[1] * line_a * l[3] + g[1] * (glow_a + fill_a) * g[3]) / ra;
                        let b = (l[2] * line_a * l[3] + g[2] * (glow_a + fill_a) * g[3]) / ra;
                        pixels.push(Color32::from_rgba_unmultiplied(
                            (r.clamp(0.0, 1.0) * 255.0) as u8,
                            (gr.clamp(0.0, 1.0) * 255.0) as u8,
                            (b.clamp(0.0, 1.0) * 255.0) as u8,
                            (ra * 255.0) as u8,
                        ));
                    }
                }
            }
            let bytes: Vec<u8> = pixels.iter().flat_map(|c| c.to_array()).collect();
            let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &bytes);
            if let Some(tex) = &mut self.tex {
                tex.set(image, TextureOptions::LINEAR);
            } else {
                self.tex = Some(ui.ctx().load_texture(
                    "hive-comb-setup",
                    image,
                    TextureOptions::LINEAR,
                ));
            }
            self.last = now;
            self.sig = sig;
        }
        if let Some(tex) = &self.tex {
            ui.painter().image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        ui.ctx()
            .request_repaint_after(Duration::from_millis(33));
    }
}

fn comb_style(pal: Pal, origin: (f32, f32), strength: f32) -> CombStyle {
    CombStyle {
        line: [
            pal.comb_line.r() as f32 / 255.0,
            pal.comb_line.g() as f32 / 255.0,
            pal.comb_line.b() as f32 / 255.0,
            pal.comb_line.a() as f32 / 255.0,
        ],
        glow: [
            pal.comb_glow.r() as f32 / 255.0,
            pal.comb_glow.g() as f32 / 255.0,
            pal.comb_glow.b() as f32 / 255.0,
            pal.comb_glow.a() as f32 / 255.0,
        ],
        strength,
        origin,
        reveal_seconds: 1.8,
    }
}

fn load_icon_rgba() -> Option<(u32, u32, Vec<u8>)> {
    let bytes: &[u8] = include_bytes!("../assets/icon.png");
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let pixels = &buffer[..info.buffer_size()];
    let mut rgba = Vec::with_capacity((info.width * info.height * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(pixels),
        png::ColorType::Rgb => {
            for px in pixels.chunks_exact(3) {
                rgba.extend_from_slice(px);
                rgba.push(255);
            }
        }
        png::ColorType::Grayscale => {
            for &g in pixels {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in pixels.chunks_exact(2) {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Indexed => return None,
    }
    Some((info.width, info.height, rgba))
}

// ---------------------------------------------------------------------------
// UI helpers
// ---------------------------------------------------------------------------

fn galley(
    ui: &Ui,
    text: &str,
    font_id: FontId,
    color: Color32,
    wrap_width: Option<f32>,
    center: bool,
) -> Arc<egui::Galley> {
    let mut job = LayoutJob::default();
    job.halign = if center { Align::Center } else { Align::Min };
    job.wrap.max_width = wrap_width.unwrap_or(f32::INFINITY);
    job.append(
        text,
        0.0,
        TextFormat {
            font_id,
            color,
            ..Default::default()
        },
    );
    ui.fonts(|f| f.layout_job(job))
}

/// Draws single-line text centered on `cx` with its top at `y`; returns height.
fn draw_centered_line(
    ui: &Ui,
    text: &str,
    font_id: FontId,
    color: Color32,
    cx: f32,
    y: f32,
) -> f32 {
    let g = galley(ui, text, font_id, color, None, false);
    let size = g.size();
    ui.painter()
        .galley(Pos2::new(cx - size.x / 2.0, y), g, color);
    size.y
}

/// Draws wrapped, centered text in a column of `width`; returns height.
fn draw_wrapped(
    ui: &Ui,
    text: &str,
    font_id: FontId,
    color: Color32,
    cx: f32,
    y: f32,
    width: f32,
) -> f32 {
    let g = galley(ui, text, font_id, color, Some(width), true);
    let size = g.size();
    // halign=Center puts galley.rect.center() at local 0, so `pos.x` IS the
    // centre — offsetting by width/2 here would shove the block half-width left.
    ui.painter().galley(Pos2::new(cx, y), g, color);
    size.y
}

fn elide_middle(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 5 {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let head = keep / 2;
    let tail = keep - head;
    let front: String = text.chars().take(head).collect();
    let back: String = text
        .chars()
        .skip(count.saturating_sub(tail))
        .collect::<String>();
    format!("{front}…{back}")
}

fn paint_button(
    ui: &Ui,
    rect: Rect,
    id_salt: &str,
    label: &str,
    filled: bool,
    fill: Color32,
    ink: Color32,
) -> bool {
    let resp = ui.interact(
        rect,
        ui.id().with("btn").with(id_salt).with(rect.left() as i32),
        Sense::click(),
    );
    let painter = ui.painter();
    let radius = CornerRadius::same((rect.height() / 2.0) as u8);
    let down = resp.is_pointer_button_down_on();
    if filled {
        painter.rect_filled(rect, radius, fill);
        if resp.hovered() || down {
            painter.rect_filled(
                rect,
                radius,
                Color32::from_rgba_unmultiplied(255, 255, 255, if down { 36 } else { 20 }),
            );
        }
    } else {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0_f32,
                Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), 56),
            ),
            StrokeKind::Inside,
        );
        if resp.hovered() || down {
            painter.rect_filled(
                rect,
                radius,
                Color32::from_rgba_unmultiplied(ink.r(), ink.g(), ink.b(), if down { 36 } else { 20 }),
            );
        }
    }
    let g = galley(ui, label, font(15.0, Weight::SemiBold), ink, None, false);
    let size = g.size();
    ui.painter().galley(
        Pos2::new(rect.center().x - size.x / 2.0, rect.center().y - size.y / 2.0),
        g,
        ink,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

// ---------------------------------------------------------------------------
// Wizard app
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Welcome,
    Working,
    Done,
    Failed,
}

#[derive(Clone, Copy)]
enum LaunchKind {
    Welcome,
    Elevated,
}

struct SetupApp {
    mode: Mode,
    phase: Phase,
    dark: bool,
    pal: Pal,
    install_dir: String,
    desktop: bool,
    progress: f32,
    status: String,
    message: String,
    rx: Option<Receiver<UiMsg>>,
    comb: CombBackdrop,
    icon: Option<TextureHandle>,
    disclosure: bool,
    pending_cleanup: Option<PathBuf>,
}

impl SetupApp {
    fn new(cc: &eframe::CreationContext<'_>, opts: InstallOptions, launch: LaunchKind) -> Self {
        install_fonts(&cc.egui_ctx);
        let dark = detect_dark();
        let removing = opts.mode == Mode::Uninstall;
        let pal = Pal::new(dark, removing);
        let icon = load_icon_rgba().map(|(w, h, rgba)| {
            let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            cc.egui_ctx
                .load_texture("wsa-next-setup-icon", image, TextureOptions::LINEAR)
        });
        let dir = if opts.dir.as_os_str().is_empty() {
            default_install_dir()
        } else {
            opts.dir.clone()
        };
        let mut app = Self {
            mode: opts.mode,
            phase: Phase::Welcome,
            dark,
            pal,
            install_dir: dir.to_string_lossy().into_owned(),
            desktop: opts.desktop,
            progress: 0.0,
            status: String::new(),
            message: String::new(),
            rx: None,
            comb: CombBackdrop::default(),
            icon,
            disclosure: false,
            pending_cleanup: None,
        };
        if let LaunchKind::Elevated = launch {
            app.phase = Phase::Working;
            app.progress = 0.0;
            app.status = "Starting...".into();
            app.start_worker();
        }
        app
    }

    fn start_worker(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let opts = InstallOptions {
            mode: self.mode,
            dir: PathBuf::from(&self.install_dir),
            desktop: self.desktop,
        };
        spawn_worker(opts, tx);
    }

    fn begin(&mut self, ctx: &egui::Context) {
        self.message.clear();
        if self.mode == Mode::Install {
            if self.install_dir.trim().is_empty() {
                self.install_dir = default_install_dir().to_string_lossy().into_owned();
            }
            let path = PathBuf::from(&self.install_dir);
            if !path.is_absolute() || path.file_name().is_none() || self.install_dir.len() < 4 {
                self.message = r"Choose a full folder path, like C:\Program Files\WSA Next.".into();
                return;
            }
        }
        if !is_admin() {
            let dir = PathBuf::from(&self.install_dir);
            let args = elevation_args(self.mode, &dir, self.desktop);
            if launch_elevated(&args) {
                self.pending_cleanup = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                self.message = "Administrator permission is needed to continue.".into();
            }
            return;
        }
        self.phase = Phase::Working;
        self.progress = 0.0;
        self.status = "Starting...".into();
        self.start_worker();
    }

    fn finish_cleanup(&mut self) {
        if let Some(dir) = self.pending_cleanup.take() {
            schedule_cleanup(&dir);
        }
    }

    fn request_close(&mut self, ctx: &egui::Context) {
        if self.phase == Phase::Working {
            return;
        }
        self.finish_cleanup();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn open_app(&self) {
        let dir = PathBuf::from(&self.install_dir);
        let exe = dir.join(APP_EXE);
        if Command::new(&exe).current_dir(&dir).spawn().is_err() {
            let _ = Command::new("explorer").arg(&exe).spawn();
        }
    }

    fn poll_worker(&mut self) {
        let mut incoming = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                incoming.push(msg);
            }
        }
        for msg in incoming {
            match msg {
                UiMsg::Progress(p, s) => {
                    self.progress = p.clamp(0.0, 1.0);
                    self.status = s;
                }
                UiMsg::Done => {
                    self.progress = 1.0;
                    if self.mode == Mode::Install {
                        self.status = "Finishing up...".into();
                    }
                    self.phase = Phase::Done;
                    self.rx = None;
                    if self.mode == Mode::Uninstall {
                        let dir = PathBuf::from(&self.install_dir);
                        if self.pending_cleanup.is_none() && exe_inside_dir(&dir) {
                            self.pending_cleanup = Some(dir);
                        }
                    }
                }
                UiMsg::Failed(err) => {
                    self.message = err;
                    self.phase = Phase::Failed;
                    self.rx = None;
                }
            }
        }
    }

    fn primary_action(&mut self, ctx: &egui::Context) {
        match self.phase {
            Phase::Welcome | Phase::Failed => self.begin(ctx),
            Phase::Done => {
                if self.mode == Mode::Install {
                    self.open_app();
                }
                self.request_close(ctx);
            }
            Phase::Working => {}
        }
    }

    fn update_ui(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.rx.is_some() {
            self.poll_worker();
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            if self.phase == Phase::Working {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else {
                self.finish_cleanup();
            }
        }

        let (escape, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
        if escape {
            if self.disclosure {
                self.disclosure = false;
            } else if self.phase != Phase::Working {
                self.request_close(ctx);
            }
        }
        if enter && !self.disclosure && self.phase != Phase::Working {
            self.primary_action(ctx);
        }

        self.pal = Pal::new(self.dark, self.mode == Mode::Uninstall);
        let pal = self.pal;

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(pal.bg))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                if !self.disclosure {
                    let bg = ui.interact(
                        rect,
                        ui.id().with("window-drag"),
                        Sense::click_and_drag(),
                    );
                    if bg.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                }

                let removing = self.mode == Mode::Uninstall;
                let origin_y = if self.phase == Phase::Done && !removing {
                    40.0
                } else {
                    112.0
                };
                let style = comb_style(
                    pal,
                    (rect.width() / 2.0, origin_y),
                    if removing { 0.7 } else { 1.0 },
                );
                self.comb.paint(ui, rect, style);

                if self.phase == Phase::Done {
                    self.draw_done(ui, rect);
                } else {
                    self.draw_main(ui, rect);
                }
                self.draw_titlebar(ui, rect);
                if self.disclosure {
                    self.draw_disclosure(ui, rect);
                }
            });
    }

    fn draw_emblem(&self, ui: &Ui, rect: Rect, phase: Phase) {
        let removing = self.mode == Mode::Uninstall;
        if phase == Phase::Done && !removing {
            return;
        }
        let cx = rect.center().x;
        let center = Pos2::new(cx, 112.0);
        let breath = if phase == Phase::Working && !removing {
            let t = self.comb.start.elapsed().as_secs_f32();
            (t * TAU / 3.0).sin() * 0.5 + 0.5
        } else {
            0.0
        };
        let side = 96.0 * (1.0 + breath * 0.04);
        let img_rect = Rect::from_center_size(center, Vec2::splat(side));
        if let Some(tex) = &self.icon {
            let tint = if removing && phase == Phase::Done {
                Color32::from_rgba_unmultiplied(255, 255, 255, 160)
            } else {
                Color32::WHITE
            };
            ui.painter().image(
                tex.id(),
                img_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                tint,
            );
        } else {
            let pal = self.pal;
            ui.painter().rect_filled(
                img_rect,
                CornerRadius::same(22),
                pal.honey,
            );
            let g = galley(ui, "W", font(44.0, Weight::Bold), pal.on_honey, None, false);
            let size = g.size();
            ui.painter().galley(
                Pos2::new(center.x - size.x / 2.0, center.y - size.y / 2.0),
                g,
                pal.on_honey,
            );
        }
    }

    fn draw_main(&mut self, ui: &Ui, rect: Rect) {
        let pal = self.pal;
        let phase = self.phase;
        let removing = self.mode == Mode::Uninstall;
        let active = !self.disclosure;
        let cx = rect.center().x;
        let ctx = ui.ctx().clone();

        self.draw_emblem(ui, rect, phase);

        let mut y = 190.0_f32;
        let title = match (phase, self.mode) {
            (Phase::Welcome, Mode::Install) => APP_NAME.to_owned(),
            (Phase::Welcome, Mode::Uninstall) => "Uninstall WSA Next?".to_owned(),
            (Phase::Working, Mode::Install) => "Installing WSA Next".to_owned(),
            (Phase::Working, Mode::Uninstall) => "Uninstalling WSA Next".to_owned(),
            (Phase::Failed, Mode::Install) => "Setup couldn't finish".to_owned(),
            (Phase::Failed, Mode::Uninstall) => "Couldn't uninstall WSA Next".to_owned(),
            (Phase::Done, _) => String::new(),
        };
        y += draw_centered_line(ui, &title, font(28.0, Weight::SemiBold), pal.ink, cx, y);
        y += 10.0;

        let subtitle = match phase {
            Phase::Welcome if removing => {
                "This removes the WSA Next Linux-based Android 17 environment, its native features, apps and shortcuts from this PC. Files you added yourself stay where they are.".to_owned()
            }
            Phase::Welcome => {
                "A Linux-based Android 17 environment with native features, right on your Windows desktop.".to_owned()
            }
            Phase::Working => self.status.clone(),
            Phase::Failed => self.message.clone(),
            Phase::Done => String::new(),
        };
        let subtitle_color = if phase == Phase::Failed {
            pal.danger
        } else {
            pal.muted
        };
        y += draw_wrapped(ui, &subtitle, font(15.0, Weight::Regular), subtitle_color, cx, y, 440.0);

        if phase == Phase::Working {
            y += 26.0;
            let bar = Rect::from_center_size(Pos2::new(cx, y + 3.0), Vec2::new(300.0, 6.0));
            ui.painter().rect_filled(bar, CornerRadius::same(3), pal.track);
            let fill_w = (bar.width() * self.progress.clamp(0.0, 1.0)).max(0.0);
            if fill_w > 0.5 {
                let fill_rect = Rect::from_min_size(bar.min, Vec2::new(fill_w, bar.height()));
                ui.painter().rect_filled(
                    fill_rect,
                    CornerRadius::same(3),
                    if removing { pal.muted } else { pal.honey },
                );
            }
        }

        if phase == Phase::Welcome && !self.message.is_empty() {
            y += 14.0;
            y += draw_wrapped(
                ui,
                &self.message,
                font(13.0, Weight::Regular),
                pal.danger,
                cx,
                y,
                440.0,
            );
        }

        if phase != Phase::Working {
            y += 30.0;
            const BTN_H: f32 = 44.0;
            let primary_text = match (phase, self.mode) {
                (Phase::Failed, _) => "Try again",
                (_, Mode::Uninstall) => "Uninstall",
                (_, Mode::Install) => "Install",
            };
            let secondary_text = match (phase, self.mode) {
                (Phase::Failed, _) => Some("Close"),
                (_, Mode::Uninstall) => Some("Keep WSA Next"),
                _ => None,
            };
            let g_primary = galley(ui, primary_text, font(15.0, Weight::SemiBold), pal.on_honey, None, false);
            let primary_w = 168.0_f32.max(g_primary.size().x + 44.0);
            let secondary_w = secondary_text
                .map(|t| {
                    let g = galley(ui, t, font(15.0, Weight::SemiBold), pal.ink, None, false);
                    120.0_f32.max(g.size().x + 44.0)
                })
                .unwrap_or(0.0);
            let total_w = primary_w + if secondary_text.is_some() { 12.0 + secondary_w } else { 0.0 };
            let start_x = cx - total_w / 2.0;
            let primary_rect = Rect::from_min_size(Pos2::new(start_x, y), Vec2::new(primary_w, BTN_H));
            let (fill, ink) = if removing {
                (pal.ink, pal.bg)
            } else {
                (pal.honey, pal.on_honey)
            };
            if active && paint_button(ui, primary_rect, "primary", primary_text, true, fill, ink) {
                self.primary_action(&ctx);
            }
            if let Some(text) = secondary_text {
                let secondary_rect = Rect::from_min_size(
                    Pos2::new(start_x + primary_w + 12.0, y),
                    Vec2::new(secondary_w, BTN_H),
                );
                if active && paint_button(ui, secondary_rect, "secondary", text, false, Color32::TRANSPARENT, pal.ink) {
                    self.request_close(&ctx);
                }
            }
            y += BTN_H;

            if phase == Phase::Welcome && !removing {
                // Desktop shortcut toggle.
                y += 18.0;
                let label = "Add a desktop shortcut";
                let g_label = galley(ui, label, font(13.0, Weight::Regular), pal.ink, None, false);
                let row_w = 18.0 + 10.0 + g_label.size().x;
                let row_rect = Rect::from_min_size(
                    Pos2::new(cx - row_w / 2.0, y),
                    Vec2::new(row_w, 24.0),
                );
                let resp = ui.interact(
                    row_rect.expand2(Vec2::new(8.0, 4.0)),
                    ui.id().with("desktop-toggle"),
                    Sense::click(),
                );
                if resp.hovered() && active {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let box_rect = Rect::from_min_size(
                    Pos2::new(row_rect.left(), row_rect.center().y - 9.0),
                    Vec2::splat(18.0),
                );
                if self.desktop {
                    ui.painter().rect_filled(box_rect, CornerRadius::same(5), pal.honey);
                    let c = box_rect.center();
                    let stroke = Stroke::new(2.0_f32, pal.on_honey);
                    ui.painter().line_segment([c + Vec2::new(-4.0, 0.0), c + Vec2::new(-1.0, 3.0)], stroke);
                    ui.painter().line_segment([c + Vec2::new(-1.0, 3.0), c + Vec2::new(4.2, -3.2)], stroke);
                } else {
                    ui.painter().rect_stroke(
                        box_rect,
                        CornerRadius::same(5),
                        Stroke::new(1.5_f32, pal.muted),
                        StrokeKind::Inside,
                    );
                }
                ui.painter().galley(
                    Pos2::new(
                        box_rect.right() + 10.0,
                        row_rect.center().y - g_label.size().y / 2.0,
                    ),
                    g_label,
                    pal.ink,
                );
                if active && resp.clicked() {
                    self.desktop = !self.desktop;
                }
                y += 24.0;

                // Install location.
                y += 12.0;
                let change_text = "Change";
                let g_change = galley(ui, change_text, font(13.0, Weight::Regular), pal.honey, None, false);
                let max_path_w = (440.0 - g_change.size().x - 8.0).max(120.0);
                let max_chars = ((max_path_w / 6.4).floor() as usize).max(12);
                let shown_dir = elide_middle(&self.install_dir, max_chars);
                let dir_text = format!("Installs in {shown_dir}");
                let g_dir = galley(ui, &dir_text, font(13.0, Weight::Regular), pal.muted, None, false);
                let row_w = g_dir.size().x + 8.0 + g_change.size().x;
                let row_x = cx - row_w / 2.0;
                let row_h = g_dir.size().y.max(g_change.size().y);
                ui.painter().galley(
                    Pos2::new(row_x, y + (row_h - g_dir.size().y) / 2.0),
                    g_dir.clone(),
                    pal.muted,
                );
                let change_pos = Pos2::new(
                    row_x + g_dir.size().x + 8.0,
                    y + (row_h - g_change.size().y) / 2.0,
                );
                let change_rect = Rect::from_min_size(change_pos, g_change.size());
                let change_h = g_change.size().y;
                ui.painter().galley(change_pos, g_change, pal.honey);
                ui.painter().line_segment(
                    [
                        Pos2::new(change_pos.x, change_pos.y + change_h - 1.0),
                        Pos2::new(change_pos.x + change_rect.width(), change_pos.y + change_h - 1.0),
                    ],
                    Stroke::new(1.0_f32, pal.honey),
                );
                let change_resp = ui.interact(
                    change_rect.expand(6.0),
                    ui.id().with("change-dir"),
                    Sense::click(),
                );
                if change_resp.hovered() && active {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if active && change_resp.clicked() {
                    if let Some(picked) = pick_folder(&self.install_dir) {
                        self.install_dir = picked;
                        self.message.clear();
                    }
                }
                y += row_h;

                // What this installs link.
                y += 14.0;
                let details_text = "What this installs";
                let g_details = galley(ui, details_text, font(13.0, Weight::Regular), pal.muted, None, false);
                let details_pos = Pos2::new(cx - g_details.size().x / 2.0, y);
                let details_rect = Rect::from_min_size(details_pos, g_details.size());
                let details_resp = ui.interact(
                    details_rect.expand(6.0),
                    ui.id().with("details-link"),
                    Sense::click(),
                );
                let hovered = details_resp.hovered();
                if hovered && active {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if hovered {
                    // Re-draw with underline when hovered.
                    let g = galley(ui, details_text, font(13.0, Weight::Regular), pal.muted, None, false);
                    let w = g.size().x;
                    ui.painter().galley(details_pos, g, pal.muted);
                    ui.painter().line_segment(
                        [
                            Pos2::new(details_pos.x, details_pos.y + g_details.size().y - 1.0),
                            Pos2::new(details_pos.x + w, details_pos.y + g_details.size().y - 1.0),
                        ],
                        Stroke::new(1.0_f32, pal.muted),
                    );
                } else {
                    ui.painter().galley(details_pos, g_details, pal.muted);
                }
                if active && details_resp.clicked() {
                    self.disclosure = true;
                }
                let _ = details_rect;
            }
            let _ = (pal, ui.available_rect_before_wrap());
        }
    }

    fn draw_done(&mut self, ui: &Ui, rect: Rect) {
        let pal = self.pal;
        let removing = self.mode == Mode::Uninstall;
        let active = !self.disclosure;
        let cx = rect.center().x;
        let ctx = ui.ctx().clone();
        let mut y = if removing { 190.0 } else { 56.0 };

        let title = if removing {
            "WSA Next is uninstalled"
        } else {
            "WSA Next is ready"
        };
        y += draw_centered_line(ui, title, font(28.0, Weight::SemiBold), pal.ink, cx, y);
        y += 8.0;
        let subtitle = if removing {
            "The WSA Next Linux-based Android 17 environment and its shortcuts have been removed from this PC. Thanks for giving it a try.".to_owned()
        } else {
            "WSA Next, WSA and Twrp are installed. Open WSA Next below to enter your Linux-based Android 17 environment with native features.".to_owned()
        };
        y += draw_wrapped(ui, &subtitle, font(15.0, Weight::Regular), pal.muted, cx, y, 440.0);

        if !removing {
            y += 20.0;
            let tile = Rect::from_center_size(Pos2::new(cx, y + 74.0), Vec2::splat(148.0));
            ui.painter().rect_filled(tile, CornerRadius::same(18), rgb(0xFFFFFF));
            if !self.dark {
                ui.painter().rect_stroke(
                    tile,
                    CornerRadius::same(18),
                    Stroke::new(1.0_f32, rgba(0x1F1B16, 0.10)),
                    StrokeKind::Inside,
                );
            }
            let img = Rect::from_center_size(tile.center(), Vec2::splat(124.0));
            if let Some(tex) = &self.icon {
                ui.painter().image(
                    tex.id(),
                    img,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                let g = galley(ui, "W", font(72.0, Weight::Bold), pal.honey, None, false);
                let size = g.size();
                ui.painter().galley(
                    Pos2::new(tile.center().x - size.x / 2.0, tile.center().y - size.y / 2.0),
                    g,
                    pal.honey,
                );
            }
            y += 148.0 + 12.0;

            // Link-styled action: open the install folder.
            let link_text = "Open the install folder";
            let g_link = galley(ui, link_text, font(13.0, Weight::Regular), pal.honey, None, false);
            let link_pos = Pos2::new(cx - g_link.size().x / 2.0, y);
            let link_rect = Rect::from_min_size(link_pos, g_link.size());
            let link_resp = ui.interact(
                link_rect.expand(6.0),
                ui.id().with("open-folder"),
                Sense::click(),
            );
            let hovered = link_resp.hovered();
            if hovered && active {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let link_w = g_link.size().x;
            let link_h = g_link.size().y;
            ui.painter().galley(link_pos, g_link, pal.honey);
            if hovered {
                ui.painter().line_segment(
                    [
                        Pos2::new(link_pos.x, link_pos.y + link_h - 1.0_f32),
                        Pos2::new(link_pos.x + link_w, link_pos.y + link_h - 1.0_f32),
                    ],
                    Stroke::new(1.0_f32, pal.honey),
                );
            }
            if active && link_resp.clicked() {
                let _ = Command::new("explorer")
                    .arg(PathBuf::from(&self.install_dir))
                    .spawn();
            }
            y += link_h + 26.0;
        } else {
            y += 26.0;
        }

        const BTN_H: f32 = 44.0;
        let primary_text = if removing { "Close" } else { "Open WSA Next" };
        let secondary_text = if removing { None } else { Some("Close") };
        let g_primary = galley(ui, primary_text, font(15.0, Weight::SemiBold), pal.on_honey, None, false);
        let primary_w = 168.0_f32.max(g_primary.size().x + 44.0);
        let secondary_w = secondary_text
            .map(|t| {
                let g = galley(ui, t, font(15.0, Weight::SemiBold), pal.ink, None, false);
                120.0_f32.max(g.size().x + 44.0)
            })
            .unwrap_or(0.0);
        let total_w = primary_w + if secondary_text.is_some() { 12.0 + secondary_w } else { 0.0 };
        let start_x = cx - total_w / 2.0;
        let primary_rect = Rect::from_min_size(Pos2::new(start_x, y), Vec2::new(primary_w, BTN_H));
        let (fill, ink) = if removing {
            (pal.ink, pal.bg)
        } else {
            (pal.honey, pal.on_honey)
        };
        if active && paint_button(ui, primary_rect, "done-primary", primary_text, true, fill, ink) {
            if removing {
                self.request_close(&ctx);
            } else {
                self.open_app();
                self.request_close(&ctx);
            }
        }
        if let Some(text) = secondary_text {
            let secondary_rect = Rect::from_min_size(
                Pos2::new(start_x + primary_w + 12.0, y),
                Vec2::new(secondary_w, BTN_H),
            );
            if active && paint_button(ui, secondary_rect, "done-secondary", text, false, Color32::TRANSPARENT, pal.ink) {
                self.request_close(&ctx);
            }
        }
    }

    fn draw_titlebar(&mut self, ui: &Ui, rect: Rect) {
        if self.phase == Phase::Working || self.disclosure {
            return;
        }
        let pal = self.pal;
        let close_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 46.0, rect.top()),
            Vec2::new(46.0, 34.0),
        );
        let resp = ui.interact(close_rect, ui.id().with("close-window"), Sense::click());
        let hovered = resp.hovered();
        if hovered {
            ui.painter().rect_filled(close_rect, 0, rgb(0xC42B1C));
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let color = if hovered { Color32::WHITE } else { pal.ink };
        let c = close_rect.center();
        let d = 5.0;
        let stroke = Stroke::new(1.4_f32, color);
        ui.painter().line_segment([c + Vec2::new(-d, -d), c + Vec2::new(d, d)], stroke);
        ui.painter().line_segment([c + Vec2::new(d, -d), c + Vec2::new(-d, d)], stroke);
        if resp.clicked() {
            let ctx = ui.ctx().clone();
            self.request_close(&ctx);
        }
    }

    fn draw_disclosure(&mut self, ui: &Ui, rect: Rect) {
        let pal = self.pal;
        let cx = rect.center().x;
        let dim = with_alpha(pal.bg, 0.72);
        ui.painter().rect_filled(rect, 0, dim);

        let title = "What this installs";
        let body = "WSA Next is a Linux-based Android 17 environment with native features for Windows. It goes into Program Files, or the folder you choose, so everyone on this PC can use it. Setup also:\n\n•  adds Start menu shortcuts, plus a desktop shortcut if you leave that ticked\n•  registers WSA Next in Apps & features so you can remove it later\n•  places Uninstall.exe in the install folder\n\nWSA Next, WSA.exe, Twrp.exe and the bundled assets are installed together.\n\nWSA Next 1.2.0 — MR CYBER";
        let inner_w = 436.0_f32;
        let g_title = galley(ui, title, font(18.0, Weight::SemiBold), pal.ink, None, false);
        let g_body = galley(ui, body, font(14.0, Weight::Regular), pal.muted, Some(inner_w), false);
        let panel_h = 32.0 + g_title.size().y + 12.0 + g_body.size().y + 32.0;
        let panel = Rect::from_center_size(Pos2::new(cx, rect.center().y), Vec2::new(500.0, panel_h));

        let clicked = ui.input(|i| i.pointer.primary_clicked());
        let pointer = ui.input(|i| i.pointer.interact_pos());
        if clicked {
            let inside = pointer.map(|p| panel.contains(p)).unwrap_or(false);
            if !inside {
                self.disclosure = false;
                return;
            }
        }

        let painter = ui.painter();
        painter.rect_filled(panel, CornerRadius::same(20), pal.panel);
        painter.rect_stroke(
            panel,
            CornerRadius::same(20),
            Stroke::new(1.0_f32, with_alpha(pal.ink, 0.10)),
            StrokeKind::Inside,
        );
        let left = panel.left() + 32.0;
        let top = panel.top() + 32.0;
        let g_title = galley(ui, title, font(18.0, Weight::SemiBold), pal.ink, None, false);
        let title_h = g_title.size().y;
        painter.galley(Pos2::new(left, top), g_title, pal.ink);
        let g_body = galley(ui, body, font(14.0, Weight::Regular), pal.muted, Some(inner_w), false);
        painter.galley(Pos2::new(left, top + title_h + 12.0), g_body, pal.muted);
    }
}

impl eframe::App for SetupApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.update_ui(ctx, frame);
    }
}

fn pick_folder(initial: &str) -> Option<String> {
    const PS: &str = r#"Add-Type -AssemblyName System.Windows.Forms | Out-Null
$d = New-Object System.Windows.Forms.FolderBrowserDialog
$d.Description = 'Choose where WSA Next is installed'
$d.ShowNewFolderButton = $true
if ($env:WSANEXT_PICK_DIR) { $d.SelectedPath = $env:WSANEXT_PICK_DIR }
if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::Out.Write($d.SelectedPath) }"#;
    let output = hidden_command("powershell")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-Command", PS])
        .env("WSANEXT_PICK_DIR", initial)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let picked = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if picked.is_empty() {
        None
    } else {
        Some(picked)
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    // Build-time ultra payload packer: wsa-next-setup --embed <payload.7z> <setup_exe>
    if args.get(1).map(|s| s == "--embed").unwrap_or(false) {
        let code = match (args.get(2), args.get(3)) {
            (Some(archive), Some(exe)) => match embed_payload(Path::new(archive), Path::new(exe)) {
                Ok(count) => {
                    println!("Embedded solid 7z payload ({count} files) into {exe}");
                    0
                }
                Err(err) => {
                    eprintln!("embed failed: {err}");
                    1
                }
            },
            _ => {
                eprintln!("usage: wsa-next-setup --embed <payload.7z> <setup_exe>");
                1
            }
        };
        std::process::exit(code);
    }

    // Build-time fallback packer: wsa-next-setup --pack <src_dir> <setup_exe>
    if args.get(1).map(|s| s == "--pack").unwrap_or(false) {
        let code = match (args.get(2), args.get(3)) {
            (Some(src), Some(exe)) => match pack_payload(Path::new(src), Path::new(exe)) {
                Ok(count) => {
                    println!("Embedded {count} files into {exe}");
                    0
                }
                Err(err) => {
                    eprintln!("pack failed: {err}");
                    1
                }
            },
            _ => {
                eprintln!("usage: wsa-next-setup --pack <src_dir> <setup_exe>");
                1
            }
        };
        std::process::exit(code);
    }

    // Hidden verification helper: wsa-next-setup --unpack <setup_exe> <dest>
    if args.get(1).map(|s| s == "--unpack").unwrap_or(false) {
        let code = match (args.get(2), args.get(3)) {
            (Some(exe), Some(dest)) => {
                let exe = Path::new(exe);
                let dest = Path::new(dest);
                match archive_info(exe) {
                    Some(info) => {
                        let _ = fs::create_dir_all(dest);
                        match extract_payload(exe, info, dest, |_| {}) {
                            Ok(()) => {
                                println!("Unpacked {} files into {}", info.count, dest.display());
                                0
                            }
                            Err(err) => {
                                eprintln!("unpack failed: {err}");
                                1
                            }
                        }
                    }
                    None => {
                        eprintln!("No embedded payload found in {}", exe.display());
                        1
                    }
                }
            }
            _ => {
                eprintln!("usage: wsa-next-setup --unpack <setup_exe> <dest_dir>");
                1
            }
        };
        std::process::exit(code);
    }

    let exe_name_is_uninstall = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().eq_ignore_ascii_case("uninstall")))
        .unwrap_or(false);

    let mut mode = if exe_name_is_uninstall {
        Mode::Uninstall
    } else {
        Mode::Install
    };
    let mut dir: Option<PathBuf> = None;
    let mut desktop = true;
    let mut elevated = false;
    let mut index = 1usize;
    while index < args.len() {
        match args[index].as_str() {
            "--uninstall" => mode = Mode::Uninstall,
            "--elevated" => elevated = true,
            "--dir" => {
                if let Some(value) = args.get(index + 1) {
                    dir = Some(PathBuf::from(value));
                    index += 1;
                }
            }
            "--desktop" => {
                if let Some(value) = args.get(index + 1) {
                    desktop = value != "0";
                    index += 1;
                }
            }
            other if other.starts_with("--dir=") => {
                dir = Some(PathBuf::from(&other[6..]));
            }
            other if other.starts_with("--desktop=") => {
                desktop = &other[10..] != "0";
            }
            _ => {}
        }
        index += 1;
    }

    if mode == Mode::Uninstall {
        dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .filter(|p| p.join(APP_EXE).is_file())
            .or_else(|| dir)
            .or_else(|| Some(default_install_dir()));
    } else if dir.is_none() {
        dir = Some(default_install_dir());
    }

    let opts = InstallOptions {
        mode,
        dir: dir.unwrap_or_else(default_install_dir),
        desktop,
    };

    let (w, h, rgba) = load_icon_rgba().unwrap_or((0, 0, Vec::new()));
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([600.0, 480.0])
        .with_min_inner_size([600.0, 480.0])
        .with_max_inner_size([600.0, 480.0])
        .with_resizable(false)
        .with_decorations(false)
        .with_title(if mode == Mode::Uninstall {
            "Uninstall WSA Next"
        } else {
            "WSA Next Setup"
        });
    if w > 0 && h > 0 && !rgba.is_empty() {
        viewport = viewport.with_icon(Arc::new(egui::IconData {
            rgba,
            width: w,
            height: h,
        }));
    }
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        if mode == Mode::Uninstall {
            "Uninstall WSA Next"
        } else {
            "WSA Next Setup"
        },
        options,
        Box::new(move |cc| {
            let launch = if elevated {
                LaunchKind::Elevated
            } else {
                LaunchKind::Welcome
            };
            Ok(Box::new(SetupApp::new(cc, opts, launch)))
        }),
    )
}

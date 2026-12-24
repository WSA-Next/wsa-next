//! ```cargo
//! [package]
//! edition = "2021"
//! version = "1.2.0"
//! [dependencies]
//! eframe = { version = "0.31.1", default-features = false, features = ["glow", "default_fonts"] }
//! png = "0.18"
//! ```
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! WSA Next — Android 17 environment with the NectarLink Hive theme.
//!
//! Visual language follows NectarLink (GPL-3.0-or-later): Wax / Comb Hive
//! palette, living honeycomb backdrop, Windows system fonts (Segoe UI + Consolas). Nothing else.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::f32::consts::{PI, TAU};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Sense,
    Stroke, TextureHandle, TextureId, TextureOptions, Ui, Vec2,
};

const APP_NAME: &str = "WSA Next";

// macOS Tahoe window geometry (visible card is 720×480 inside a transparent
// viewport that provides space for the layered floating drop shadow).
const WIN_W: f32 = 720.0;
const WIN_H: f32 = 480.0;
const SHADOW_PAD_X: f32 = 24.0;
const SHADOW_PAD_TOP: f32 = 16.0;
const SHADOW_PAD_BOTTOM: f32 = 30.0;
const WIN_RADIUS: f32 = 18.0;
const BAR_H: f32 = 38.0;

// Live wallpaper decode target box (content area is 720×442 logical).
const WP_TARGET_W: u32 = 720;
const WP_TARGET_H: u32 = 442;

// Global Liquid-Glass strength (0.0..2.0, 1.0 = designed default). Every
// `paint_glass` call reads this, so one slider drives all glass UI.
static GLASS_LEVEL_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000);

// Whether the glassic effect is enabled on the Control Center settings menu;
// inside it every tile becomes honey glass instead of the flat black card.
static GLASS_MENU_ON: AtomicBool = AtomicBool::new(false);

fn glass_menu_on() -> bool {
    GLASS_MENU_ON.load(Ordering::Relaxed)
}

fn glass_set_level(v: f32) {
    GLASS_LEVEL_BITS.store(v.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
}

fn glass_level() -> f32 {
    f32::from_bits(GLASS_LEVEL_BITS.load(Ordering::Relaxed)).clamp(0.0, 2.0)
}

// ---------------------------------------------------------------------------
// Live wallpaper — decoded in-process through raw Media Foundation COM FFI.
// Only Windows system DLLs (mfplat / mfreadwrite / ole32) are linked, so no
// external executable is ever launched at runtime.
// ---------------------------------------------------------------------------
mod mfw {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)] // laid out for FFI; written by const fn, read by DLLs
    struct Guid {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }

    const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Guid {
        Guid { d1, d2, d3, d4 }
    }

    // GUIDs verified against the windows 0.58.0 MediaFoundation bindings.
    const MF_MT_MAJOR_TYPE: Guid =
        guid(0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
    const MF_MT_SUBTYPE: Guid =
        guid(0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
    const MF_MT_FRAME_SIZE: Guid =
        guid(0x1652c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d]);
    const MF_MT_DEFAULT_STRIDE: Guid =
        guid(0x644b4e48, 0x1e02, 0x4516, [0xb0, 0xeb, 0xc0, 0x1c, 0xa9, 0xd4, 0x9a, 0xc6]);
    const MF_TYPE_VIDEO: Guid =
        guid(0x73646976, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
    const MF_FMT_RGB32: Guid =
        guid(0x00000016, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
    const READER_ENABLE_VIDEO_PROC: Guid =
        guid(0xfb394f3d, 0xccf1, 0x42ee, [0xbb, 0xb3, 0xf9, 0xb8, 0x45, 0xd5, 0x68, 0x1d]);
    const GUID_NULL: Guid = guid(0, 0, 0, [0; 8]);

    const MF_VERSION: u32 = 0x0002_0070; // 0x00020070 == MF_VERSION
    const FIRST_VIDEO: u32 = (-4i32) as u32;
    const VT_I8: u16 = 3;

    /// BGRA→RGBA frame handed from the decoder thread to the UI thread.
    pub struct FrameSlot {
        pub seq: u64,
        pub w: u32,
        pub h: u32,
        pub rgba: Vec<u8>,
        /// Generation of the clip that owns this slot. Bumped on every
        /// switch so a detached old decoder can never publish a stale frame.
        pub gen: u64,
    }

    impl FrameSlot {
        pub fn new() -> Self {
            Self {
                seq: 0,
                w: 0,
                h: 0,
                rgba: Vec::new(),
                gen: 0,
            }
        }
    }

    #[repr(C)]
    #[allow(dead_code)] // PROPVARIANT bytes consumed by IMFSourceReader::SetCurrentPosition
    struct PropVar {
        vt: u16,
        _r1: u16,
        _r2: u16,
        _r3: u16,
        val: i64,
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }

    #[link(name = "mfplat")]
    extern "system" {
        fn MFStartup(version: u32, flags: u32) -> i32;
        fn MFShutdown() -> i32;
        fn MFCreateMediaType(out: *mut *mut c_void) -> i32;
        fn MFCreateAttributes(out: *mut *mut c_void, initial: u32) -> i32;
    }

    #[link(name = "mfreadwrite")]
    extern "system" {
        fn MFCreateSourceReaderFromURL(
            url: *const u16,
            attrs: *mut c_void,
            out: *mut *mut c_void,
        ) -> i32;
    }

    /// Fetch the n-th slot of an object's COM vtable as a typed fn pointer.
    unsafe fn vfn<F: Copy>(obj: *mut c_void, idx: usize) -> F {
        let vtbl = *(obj as *const *const *const c_void);
        std::mem::transmute_copy(&*vtbl.add(idx))
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = vfn(obj, 2);
            f(obj);
        }
    }

    // IMFAttributes slots (after IUnknown 0..2, verified against bindings).
    unsafe fn set_guid(obj: *mut c_void, key: *const Guid, val: *const Guid) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> i32 =
            vfn(obj, 24);
        f(obj, key, val)
    }

    unsafe fn set_u32(obj: *mut c_void, key: *const Guid, val: u32) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> i32 = vfn(obj, 21);
        f(obj, key, val)
    }

    unsafe fn set_u64(obj: *mut c_void, key: *const Guid, val: u64) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> i32 = vfn(obj, 22);
        f(obj, key, val)
    }

    unsafe fn get_u32(obj: *mut c_void, key: *const Guid, out: *mut u32) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> i32 = vfn(obj, 7);
        f(obj, key, out)
    }

    unsafe fn get_u64(obj: *mut c_void, key: *const Guid, out: *mut u64) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> i32 = vfn(obj, 8);
        f(obj, key, out)
    }

    // IMFSourceReader slots 5..9.
    unsafe fn get_native_type(reader: *mut c_void, index: u32, out: *mut *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
            vfn(reader, 5);
        f(reader, FIRST_VIDEO, index, out)
    }

    unsafe fn get_current_type(reader: *mut c_void, out: *mut *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut *mut c_void) -> i32 =
            vfn(reader, 6);
        f(reader, FIRST_VIDEO, ptr::null_mut(), out)
    }

    unsafe fn set_media_type(reader: *mut c_void, mt: *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut c_void) -> i32 =
            vfn(reader, 7);
        f(reader, FIRST_VIDEO, ptr::null_mut(), mt)
    }

    unsafe fn seek_start(reader: *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *const PropVar) -> i32 =
            vfn(reader, 8);
        let pos = PropVar {
            vt: VT_I8,
            _r1: 0,
            _r2: 0,
            _r3: 0,
            val: 0,
        };
        f(reader, &GUID_NULL, &pos)
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn read_sample(
        reader: *mut c_void,
        stream_flags: *mut u32,
        timestamp: *mut i64,
        sample: *mut *mut c_void,
    ) -> i32 {
        let f: unsafe extern "system" fn(
            *mut c_void,
            u32,
            u32,
            *mut u32,
            *mut u32,
            *mut i64,
            *mut *mut c_void,
        ) -> i32 = vfn(reader, 9);
        let mut actual: u32 = 0;
        f(reader, FIRST_VIDEO, 0, &mut actual, stream_flags, timestamp, sample)
    }

    // IMFSample slots 41 (ConvertToContiguousBuffer) / IMFMediaBuffer 3,4.
    unsafe fn contiguous_buffer(sample: *mut c_void, out: *mut *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 = vfn(sample, 41);
        f(sample, out)
    }

    unsafe fn lock_buffer(
        buf: *mut c_void,
        data: *mut *mut u8,
        max_len: *mut u32,
        cur_len: *mut u32,
    ) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> i32 =
            vfn(buf, 3);
        f(buf, data, max_len, cur_len)
    }

    unsafe fn unlock_buffer(buf: *mut c_void) -> i32 {
        let f: unsafe extern "system" fn(*mut c_void) -> i32 = vfn(buf, 4);
        f(buf)
    }

    /// file:/// URL with percent-encoding for anything outside unreserved ASCII.
    fn file_url(path: &Path) -> Vec<u16> {
        let mut out = String::from("file:///");
        for ch in path.to_string_lossy().chars() {
            match ch {
                '\\' => out.push('/'),
                'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '.' | '_' | '~' | '/' | ':' => {
                    out.push(ch)
                }
                _ => {
                    let mut buf = [0u8; 4];
                    for &b in ch.encode_utf8(&mut buf).as_bytes() {
                        out.push('%');
                        out.push(char::from(b"0123456789ABCDEF"[(b >> 4) as usize]));
                        out.push(char::from(b"0123456789ABCDEF"[(b & 0x0F) as usize]));
                    }
                }
            }
        }
        out.encode_utf16().collect()
    }

    /// Build an RGB32 output media type of exactly `w`×`h`.
    unsafe fn set_out_type(reader: *mut c_void, w: u32, h: u32) -> i32 {
        let mut mt: *mut c_void = ptr::null_mut();
        if MFCreateMediaType(&mut mt) < 0 || mt.is_null() {
            return -1;
        }
        let mut hr = set_guid(mt, &MF_MT_MAJOR_TYPE, &MF_TYPE_VIDEO);
        if hr >= 0 {
            hr = set_guid(mt, &MF_MT_SUBTYPE, &MF_FMT_RGB32);
        }
        if hr >= 0 {
            // MF_MT_FRAME_SIZE packs width into the upper 32 bits.
            hr = set_u64(mt, &MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64);
        }
        if hr >= 0 {
            hr = set_media_type(reader, mt);
        }
        release(mt);
        hr
    }

    unsafe fn current_frame_size(reader: *mut c_void) -> Option<(u32, u32)> {
        let mut mt: *mut c_void = ptr::null_mut();
        if get_current_type(reader, &mut mt) < 0 || mt.is_null() {
            return None;
        }
        let mut packed: u64 = 0;
        let hr = get_u64(mt, &MF_MT_FRAME_SIZE, &mut packed);
        release(mt);
        if hr < 0 {
            return None;
        }
        let w = (packed >> 32) as u32;
        let h = (packed & 0xFFFF_FFFF) as u32;
        if w == 0 || h == 0 {
            None
        } else {
            Some((w, h))
        }
    }

    unsafe fn output_stride(reader: *mut c_void, w: u32) -> i32 {
        let mut mt: *mut c_void = ptr::null_mut();
        if get_current_type(reader, &mut mt) < 0 || mt.is_null() {
            return (w * 4) as i32;
        }
        let mut v: u32 = 0;
        let stride = if get_u32(mt, &MF_MT_DEFAULT_STRIDE, &mut v) >= 0 {
            v as i32
        } else {
            (w * 4) as i32
        };
        release(mt);
        if stride == 0 {
            (w * 4) as i32
        } else {
            stride
        }
    }

    /// Convert one sample's BGRA frame into RGBA and publish it.
    /// `inten` is the live Intensity slider (f32 bits): it shapes contrast
    /// and saturation of every decoded frame (neutral at 1.0).
    #[allow(clippy::too_many_arguments)]
    unsafe fn publish(
        sample: *mut c_void,
        w: u32,
        h: u32,
        stride: i32,
        slot: &Mutex<FrameSlot>,
        scratch: &mut Vec<u8>,
        gen: u64,
        inten: &AtomicU32,
    ) {
        let mut buf: *mut c_void = ptr::null_mut();
        if contiguous_buffer(sample, &mut buf) < 0 || buf.is_null() {
            return;
        }
        let mut data: *mut u8 = ptr::null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        if lock_buffer(buf, &mut data, &mut max_len, &mut cur_len) < 0 || data.is_null() {
            release(buf);
            return;
        }

        let row = if stride == 0 {
            (w * 4) as i32
        } else {
            stride
        };
        let row_bytes = row.unsigned_abs() as usize;
        let frame_bytes = w as usize * h as usize * 4;
        if row_bytes >= w as usize * 4 && cur_len as usize >= row_bytes * h as usize {
            let src = std::slice::from_raw_parts(data, row_bytes * h as usize);
            scratch.resize(frame_bytes, 0);
            // Intensity look: contrast around mid-grey + saturation push.
            let ii = f32::from_bits(inten.load(Ordering::Relaxed)).clamp(0.0, 1.5);
            let contrast = 0.55 + 0.45 * ii;
            let sat = 0.40 + 0.60 * ii;
            let shaped = (contrast - 1.0).abs() > 0.002 || (sat - 1.0).abs() > 0.002;
            for y in 0..h as usize {
                // Negative stride means the frame is stored bottom-up.
                let sy = if row < 0 { h as usize - 1 - y } else { y };
                let s = &src[sy * row_bytes..sy * row_bytes + w as usize * 4];
                let d = &mut scratch[y * w as usize * 4..(y + 1) * w as usize * 4];
                for (i, px) in s.chunks_exact(4).enumerate() {
                    let o = i * 4;
                    // RGB32 arrives as B, G, R, X — swap to R, G, B, A.
                    let (mut r, mut g2, mut b) = (px[2], px[1], px[0]);
                    if shaped {
                        let (rf, gf, bf) = (r as f32, g2 as f32, b as f32);
                        let lum = 0.299 * rf + 0.587 * gf + 0.114 * bf;
                        let sr = (lum + (rf - lum) * sat - 128.0) * contrast + 128.0;
                        let sg = (lum + (gf - lum) * sat - 128.0) * contrast + 128.0;
                        let sb = (lum + (bf - lum) * sat - 128.0) * contrast + 128.0;
                        r = sr.clamp(0.0, 255.0) as u8;
                        g2 = sg.clamp(0.0, 255.0) as u8;
                        b = sb.clamp(0.0, 255.0) as u8;
                    }
                    d[o] = r;
                    d[o + 1] = g2;
                    d[o + 2] = b;
                    d[o + 3] = 255;
                }
            }
            let mut g = slot.lock().expect("wallpaper frame slot");
            if g.gen == gen {
                g.w = w;
                g.h = h;
                g.rgba.clone_from(scratch);
                g.seq = g.seq.wrapping_add(1);
            }
        }

        unlock_buffer(buf);
        release(buf);
    }

    unsafe fn decode(
        path: &Path,
        box_w: u32,
        box_h: u32,
        slot: &Mutex<FrameSlot>,
        stop: &AtomicBool,
        speed: &AtomicU32,
        inten: &AtomicU32,
        gen: u64,
    ) {
        let url = file_url(path);
        let mut attrs: *mut c_void = ptr::null_mut();
        if MFCreateAttributes(&mut attrs, 1) >= 0 && !attrs.is_null() {
            // Lets the reader insert scaling / colour conversion as needed.
            set_u32(attrs, &READER_ENABLE_VIDEO_PROC, 1);
        }
        let mut reader: *mut c_void = ptr::null_mut();
        let hr = MFCreateSourceReaderFromURL(url.as_ptr(), attrs, &mut reader);
        if !attrs.is_null() {
            release(attrs);
        }
        if hr < 0 || reader.is_null() {
            return;
        }

        // Native size keeps the source aspect ratio; MF scales to the exact
        // frame size requested, so the output box is fitted, not stretched.
        let mut native: *mut c_void = ptr::null_mut();
        get_native_type(reader, 0, &mut native);
        let mut packed: u64 = 0;
        let native_ok = !native.is_null() && get_u64(native, &MF_MT_FRAME_SIZE, &mut packed) >= 0;
        release(native);
        if !native_ok || packed == 0 {
            release(reader);
            return;
        }
        let nat_w = (packed >> 32) as u32;
        let nat_h = (packed & 0xFFFF_FFFF) as u32;
        if nat_w == 0 || nat_h == 0 {
            release(reader);
            return;
        }

        let bw = (box_w.max(2) & !1).clamp(320, 1600);
        let bh = (box_h.max(2) & !1).clamp(200, 1200);
        let nat_aspect = nat_w as f32 / nat_h as f32;
        let box_aspect = bw as f32 / bh as f32;
        let (mut ow, mut oh) = if nat_aspect >= box_aspect {
            (bw, (((bw as f32 / nat_aspect) as u32).max(2) & !1))
        } else {
            (((bh as f32 * nat_aspect) as u32).max(2) & !1, bh)
        };

        let mut hr = set_out_type(reader, ow, oh);
        if hr < 0 {
            // Some decoders refuse scaled output — fall back to native size.
            ow = nat_w;
            oh = nat_h;
            hr = set_out_type(reader, ow, oh);
        }
        if hr < 0 {
            release(reader);
            return;
        }

        let mut stride = output_stride(reader, ow);
        let mut scratch: Vec<u8> = Vec::new();
        let mut base = Instant::now();
        let mut fails = 0u32;

        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let mut flags: u32 = 0;
            let mut ts: i64 = 0;
            let mut sample: *mut c_void = ptr::null_mut();
            let hr = read_sample(reader, &mut flags, &mut ts, &mut sample);
            if hr < 0 {
                // Some readers surface end-of-stream as an error code.
                // Loop instead of dying — a dead thread froze the wallpaper.
                release(sample);
                fails += 1;
                if fails > 5 || seek_start(reader) < 0 {
                    break;
                }
                base = Instant::now();
                thread::sleep(Duration::from_millis(40));
                continue;
            }
            fails = 0;
            if flags & 0x1 != 0 {
                // MF_SOURCE_READERF_ERROR
                release(sample);
                break;
            }
            if flags & 0x10 != 0 {
                // MF_SOURCE_READERF_CURRENTMEDIATYPE_CHANGED
                if let Some((w2, h2)) = current_frame_size(reader) {
                    ow = w2;
                    oh = h2;
                }
                stride = output_stride(reader, ow);
            }
            if flags & 0x2 != 0 {
                // MF_SOURCE_READERF_ENDOFSTREAM — loop back to the start.
                release(sample);
                seek_start(reader);
                base = Instant::now();
                continue;
            }
            if !sample.is_null() {
                publish(sample, ow, oh, stride, slot, &mut scratch, gen, inten);
                release(sample);
            }

            // Pace against the sample timestamp (100 ns units), scaled by the
            // live Speed slider: higher speed shortens every gap.
            let rate = f32::from_bits(speed.load(Ordering::Relaxed)).clamp(0.1, 4.0);
            let elapsed =
                Duration::from_nanos((ts.max(0) as f64 * 100.0 / rate as f64) as u64);
            let behind = now_since(base, elapsed);
            if let Some(gap) = behind {
                if gap <= Duration::from_millis(100) {
                    thread::sleep(gap);
                } else {
                    // Big gap after a seek/stall: re-anchor instead of waiting.
                    base = Instant::now() - elapsed;
                }
            }
        }

        release(reader);
    }

    /// Time left until `base + elapsed`, or None if we are already behind.
    fn now_since(base: Instant, elapsed: Duration) -> Option<Duration> {
        let target = base + elapsed;
        let now = Instant::now();
        if target > now {
            Some(target - now)
        } else {
            None
        }
    }

    fn run(
        path: PathBuf,
        box_w: u32,
        box_h: u32,
        slot: Arc<Mutex<FrameSlot>>,
        stop: Arc<AtomicBool>,
        speed: Arc<AtomicU32>,
        inten: Arc<AtomicU32>,
        gen: u64,
    ) {
        // COM is required on this thread; MFStartup pairs with MFShutdown.
        let com = unsafe { CoInitializeEx(ptr::null_mut(), 0) } >= 0; // COINIT_MULTITHREADED
        if unsafe { MFStartup(MF_VERSION, 0) } >= 0 {
            unsafe { decode(&path, box_w, box_h, &slot, &stop, &speed, &inten, gen) };
            unsafe { MFShutdown() };
        }
        if com {
            unsafe { CoUninitialize() };
        }
    }

    /// Start the decoder thread for `path`. Returns None only if spawn fails.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        path: PathBuf,
        box_w: u32,
        box_h: u32,
        slot: Arc<Mutex<FrameSlot>>,
        stop: Arc<AtomicBool>,
        speed: Arc<AtomicU32>,
        inten: Arc<AtomicU32>,
        gen: u64,
    ) -> Option<thread::JoinHandle<()>> {
        thread::Builder::new()
            .name("wsa-wallpaper-dec".into())
            .spawn(move || run(path, box_w, box_h, slot, stop, speed, inten, gen))
            .ok()
    }
}

// ---------------------------------------------------------------------------
// Tokens (Hive)
// ---------------------------------------------------------------------------

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn rgba(hex: u32, a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (hex >> 16) as u8,
        (hex >> 8) as u8,
        hex as u8,
        (a.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn tint(base: Color32, over: Color32) -> Color32 {
    let a = over.a() as f32 / 255.0;
    let mix = |x: u8, y: u8| (x as f32 * (1.0 - a) + y as f32 * a).round() as u8;
    Color32::from_rgba_unmultiplied(
        mix(base.r(), over.r()),
        mix(base.g(), over.g()),
        mix(base.b(), over.b()),
        base.a(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // static Comb theme active; Wax kept in token table
enum HiveVariant {
    Wax,
    Comb,
}

#[derive(Clone)]
#[allow(dead_code)] // design-token set; not every token is used by every screen
struct Palette {
    primary: Color32,
    on_primary: Color32,
    surface: Color32,
    surface_low: Color32,
    on_surface: Color32,
    on_surface_variant: Color32,
    outline: Color32,
    outline_variant: Color32,
    card: Color32,
    card_border: Color32,
    comb_line: Color32,
    comb_glow: Color32,
}

impl Palette {
    fn hive(variant: HiveVariant) -> Self {
        let (dark, primary, on_primary, pc, surface, low, cont, high, on_surf, on_var, outline,
             outline_v) = match variant {
            HiveVariant::Wax => (
                false, 0x8A5100, 0xFFFFFF, 0xFFDDB3, 0xFFF8F3, 0xFCF2E9, 0xF8ECE1, 0xF3E5D7,
                0x1F1B16, 0x5C4F43, 0x85766A, 0xDDCBBA,
            ),
            HiveVariant::Comb => (
                true, 0xFFB95F, 0x2C1600, 0x5A3A0E, 0x121214, 0x151517, 0x1A1A1D, 0x212124,
                0xEDE6DD, 0xABA195, 0x8D8379, 0x34312D,
            ),
        };
        let card_tint = tint(rgb(cont), rgba(pc, if dark { 0.12 } else { 0.18 }));
        let card = Color32::from_rgba_unmultiplied(
            card_tint.r(),
            card_tint.g(),
            card_tint.b(),
            ((if dark { 0.90_f32 } else { 0.92_f32 }) * 255.0).round() as u8,
        );
        let _ = high;
        Self {
            primary: rgb(primary),
            on_primary: rgb(on_primary),
            surface: rgb(surface),
            surface_low: rgb(low),
            on_surface: rgb(on_surf),
            on_surface_variant: rgb(on_var),
            outline: rgb(outline),
            outline_variant: rgb(outline_v),
            card,
            card_border: rgba(primary, if dark { 0.14 } else { 0.16 }),
            comb_line: rgba(primary, if dark { 0.27 } else { 0.11 }),
            comb_glow: if dark {
                rgba(0xFF9E2E, 0.70)
            } else {
                rgba(0xFFB85E, 0.75)
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

fn windows_fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts")
}

fn load_system_font(fonts: &mut FontDefinitions, key: &str, file: &str) -> bool {
    let path = windows_fonts_dir().join(file);
    match fs::read(&path) {
        Ok(bytes) => {
            fonts.font_data.insert(
                key.to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            true
        }
        Err(_) => false,
    }
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Bundled open-source Inter static TTFs (SIL OFL) — closest optical match
    // to macOS SF Pro Text/Display, compiled into the binary from assets/fonts.
    let faces: [(&str, &[u8]); 4] = [
        ("Inter Regular", include_bytes!("../assets/fonts/Inter-Regular.ttf")),
        ("Inter Medium", include_bytes!("../assets/fonts/Inter-Medium.ttf")),
        ("Inter SemiBold", include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
        ("Inter Bold", include_bytes!("../assets/fonts/Inter-Bold.ttf")),
    ];
    for (key, bytes) in faces {
        fonts
            .font_data
            .insert(key.to_owned(), Arc::new(FontData::from_static(bytes)));
    }

    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    prop.insert(0, "Inter Regular".to_owned());
    let fallback = prop.clone();

    // Wire each weight directly to its real static Inter face (no aliasing bug).
    for key in ["Inter Medium", "Inter SemiBold", "Inter Bold"] {
        let mut chain = fallback.clone();
        chain.insert(0, key.to_owned());
        fonts
            .families
            .insert(FontFamily::Name(key.into()), chain);
    }

    let mono = load_system_font(&mut fonts, "Consolas", "consola.ttf");
    let mono_chain = fonts.families.entry(FontFamily::Monospace).or_default();
    if mono {
        mono_chain.insert(0, "Consolas".to_owned());
    }
    ctx.set_fonts(fonts);
}

fn font(size: f32, weight: Weight) -> FontId {
    let family = match weight {
        Weight::Regular => FontFamily::Proportional,
        Weight::Medium => FontFamily::Name("Inter Medium".into()),
        Weight::SemiBold => FontFamily::Name("Inter SemiBold".into()),
        Weight::Bold => FontFamily::Name("Inter Bold".into()),
    };
    FontId::new(size, family)
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // complete weight set matching bundled Inter faces
enum Weight {
    Regular,
    Medium,
    SemiBold,
    Bold,
}

// ---------------------------------------------------------------------------
// Multi-style animated backdrops (all keep background geometry anchored;
// only waves, sweeps, pulses, and light respond smoothly to the cursor)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum AnimStyle {
    Hex = 0,
    SciFi = 1,
    Cinematic = 2,
    Particles = 3,
    Matrix = 4,
    MatrixRain = 5,
    WarpGrid = 6,
    Aurora = 7,
    Anime = 8,
    Ocean = 9,
    Starfield = 10,
    Bokeh = 11,
    Nebula = 12,
}

impl AnimStyle {
    const ALL: [AnimStyle; 13] = [
        AnimStyle::Hex,
        AnimStyle::SciFi,
        AnimStyle::Cinematic,
        AnimStyle::Particles,
        AnimStyle::Matrix,
        AnimStyle::MatrixRain,
        AnimStyle::WarpGrid,
        AnimStyle::Aurora,
        AnimStyle::Anime,
        AnimStyle::Ocean,
        AnimStyle::Starfield,
        AnimStyle::Bokeh,
        AnimStyle::Nebula,
    ];

    fn label(self) -> &'static str {
        match self {
            AnimStyle::Hex => "Hex",
            AnimStyle::SciFi => "Sci-Fi",
            AnimStyle::Cinematic => "Cinematic",
            AnimStyle::Particles => "Particles",
            AnimStyle::Matrix => "LED Array",
            AnimStyle::MatrixRain => "Matrix Rain",
            AnimStyle::WarpGrid => "Warp Grid",
            AnimStyle::Aurora => "Aurora",
            AnimStyle::Anime => "Anime Sky",
            AnimStyle::Ocean => "Ocean",
            AnimStyle::Starfield => "Starfield",
            AnimStyle::Bokeh => "Bokeh",
            AnimStyle::Nebula => "Nebula",
        }
    }

    /// Registry round-trip: map the saved label back to its backdrop style.
    fn from_label(label: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|m| m.label().eq_ignore_ascii_case(label))
    }

    fn accent(self) -> Color32 {
        match self {
            AnimStyle::MatrixRain => rgb(0x38E874),
            AnimStyle::WarpGrid => rgb(0x5AC8FA),
            AnimStyle::Aurora => rgb(0x5FE3B5),
            AnimStyle::Anime => rgb(0xFF9FBE),
            AnimStyle::Ocean => rgb(0x4FD8FF),
            AnimStyle::Starfield => rgb(0xB9CCFF),
            AnimStyle::Bokeh => rgb(0xFFC98A),
            AnimStyle::Nebula => rgb(0xC792FF),
            _ => rgb(0xFFB95F),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppSection {
    WsaNext,
    Apps,
    AdvancedSettings,
    About,
}

impl AppSection {
    const ALL: [AppSection; 4] = [
        AppSection::WsaNext,
        AppSection::Apps,
        AppSection::AdvancedSettings,
        AppSection::About,
    ];

    fn label(self, wsa_installed: bool, update_page: bool) -> &'static str {
        match self {
            AppSection::WsaNext => {
                if update_page {
                    "WSA Next Update"
                } else if wsa_installed {
                    "WSA Next"
                } else {
                    "WSA Next Installer"
                }
            }
            AppSection::Apps => "Apps",
            AppSection::AdvancedSettings => "Advanced Settings",
            AppSection::About => "About",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CcPage {
    Main,
    Themes,
}

struct ParticleNode {
    /// Normalized home coordinates in [0, 1] x [0, 1].
    nx: f32,
    ny: f32,
    phase: f32,
    speed: f32,
    size: f32,
}

fn build_particles() -> Vec<ParticleNode> {
    let cols = 13usize;
    let rows = 8usize;
    let mut nodes = Vec::with_capacity(cols * rows);
    for r in 0..rows {
        for c in 0..cols {
            let fi = (r * cols + c) as f32;
            let jx = (hash2(c as f32 * 3.17, r as f32 * 5.71) - 0.5) * 0.68;
            let jy = (hash2(r as f32 * 7.13, c as f32 * 2.93) - 0.5) * 0.68;
            let nx = ((c as f32 + 0.5 + jx) / cols as f32).clamp(0.03, 0.97);
            let ny = ((r as f32 + 0.5 + jy) / rows as f32).clamp(0.04, 0.96);
            nodes.push(ParticleNode {
                nx,
                ny,
                phase: hash2(fi, 19.3) * TAU,
                speed: 0.45 + 0.55 * hash2(fi, 41.7),
                size: 1.35 + 1.35 * hash2(fi, 73.1),
            });
        }
    }
    nodes
}

struct CombBackdrop {
    tex: Option<TextureHandle>,
    /// Downsampled frost snapshot of the backdrop, painted behind glass panels.
    blur_tex: Option<TextureHandle>,
    blur_last: f64,
    start: Instant,
    last: f64,
    phase: f32,
    prev_t: f64,
    sig: (u32, u32, u32, u32, u32, u32, u8, bool),
    particles: Vec<ParticleNode>,
}

#[derive(Clone, Copy)]
struct CombStyle {
    mode: AnimStyle,
    line: [f32; 4],
    glow: [f32; 4],
    strength: f32,
    speed: f32,
    pulse_enabled: bool,
    origin: (f32, f32),
    reveal_seconds: f32,
    bottom_radius: f32,
}

impl Default for CombBackdrop {
    fn default() -> Self {
        Self {
            tex: None,
            blur_tex: None,
            blur_last: -1.0,
            start: Instant::now(),
            last: -1.0,
            phase: 0.0,
            prev_t: 0.0,
            sig: (0, 0, 0, 0, 0, 0, 255, false),
            particles: build_particles(),
        }
    }
}

fn bottom_rounded_rect_sdf(px: f32, py: f32, w: f32, h: f32, r: f32) -> f32 {
    let hw = w * 0.5;
    let hh = h * 0.5;
    // Top edge meets the solid title bar cleanly (square top corners);
    // bottom corners match the window's rounded radius.
    let eff_r = if py < hh { 0.0 } else { r };
    let qx = (px - hw).abs() - (hw - eff_r);
    let qy = (py - hh).abs() - (hh - eff_r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - eff_r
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
    /// Render/refresh the backdrop texture and return its id.
    fn ensure_tex(&mut self, ui: &Ui, rect: Rect, style: CombStyle) -> Option<TextureId> {
        let now = self.start.elapsed().as_secs_f64();
        let dt = (now - self.prev_t).clamp(0.0, 0.1) as f32;
        self.prev_t = now;
        self.phase += dt * style.speed;

        let ppp = ui.ctx().pixels_per_point();
        let max_w = 560.0;
        let scale = ((rect.width() * ppp) / max_w).max(1.0);
        let w = ((rect.width() * ppp) / scale).round().max(1.0) as usize;
        let h = ((rect.height() * ppp) / scale).round().max(1.0) as usize;
        let sig = (
            w as u32,
            h as u32,
            style.line.iter().fold(0u32, |a, v| a.wrapping_mul(31).wrapping_add(v.to_bits())),
            style.glow.iter().fold(0u32, |a, v| a.wrapping_mul(31).wrapping_add(v.to_bits())),
            style.strength.to_bits(),
            style.bottom_radius.to_bits(),
            style.mode as u8,
            style.pulse_enabled,
        );
        let need = self.tex.is_none() || self.sig != sig || (now - self.last) >= 0.033;
        let t = self.phase;
        let real_t = now as f32;
        if need {
            let wf = w as f32;
            let hf = h as f32;
            let k = wf / rect.width().max(1.0);
            let cell = 24.0 * k;
            let corner_r = style.bottom_radius * k;
            let diag = (wf * wf + hf * hf).sqrt();
            let origin = (style.origin.0 * k, style.origin.1 * k);
            let reveal = if style.reveal_seconds > 0.0 {
                let g = (real_t / style.reveal_seconds).clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - g).powi(3);
                eased * diag
            } else {
                diag
            };
            let reach = 0.62_f32;
            let pulse_reach = 0.75_f32;
            let breathe = 0.78 + 0.22 * (t * TAU / 6.0).sin();
            let tt = fract(t / 4.5);
            let ring_radius = tt * diag * pulse_reach;
            let pulse_k = if style.pulse_enabled { 1.0 } else { 0.0 };
            let l = style.line;
            let g = style.glow;
            let kk = style.strength;
            let cx = wf * 0.5;
            let cy = hf * 0.5;
            let sweep_angle = (t * 0.95) % TAU;
            let mut pixels = Vec::with_capacity(w * h);

            for y in 0..h {
                for x in 0..w {
                    let px = x as f32;
                    let py = y as f32;
                    let corner_mask = if corner_r > 0.0 {
                        let sdf = bottom_rounded_rect_sdf(px + 0.5, py + 0.5, wf, hf, corner_r);
                        1.0 - smoothstep(-0.75, 0.75, sdf)
                    } else {
                        1.0
                    };
                    if corner_mask <= 0.001 {
                        pixels.push(Color32::TRANSPARENT);
                        continue;
                    }
                    let dx = px - origin.0;
                    let dy = py - origin.1;
                    let d = (dx * dx + dy * dy).sqrt();
                    let ring = (-((d - ring_radius) / (70.0 * k)).powi(2)).exp() * (1.0 - tt) * pulse_k;

                    // Default palette colors; specialized styles override tint.
                    let (mut lc, mut gc) = (l, g);
                    if style.mode == AnimStyle::Anime {
                        // Direct Makoto Shinkai-style twilight sky gradient with
                        // crescent moon, drifting dusk clouds, distant hills,
                        // and subtle cursor starlight bloom.
                        let nx = px / wf.max(1.0);
                        let ny = py / hf.max(1.0);
                        let par_x = (origin.0 / wf.max(1.0) - 0.5) * 0.025;
                        let par_y = (origin.1 / hf.max(1.0) - 0.5) * 0.015;

                        // Smooth 4-stop twilight sky: deep indigo -> violet -> dusk rose -> warm peach
                        let mix3 = |a: [f32; 3], b: [f32; 3], s: f32| -> [f32; 3] {
                            [
                                a[0] + (b[0] - a[0]) * s,
                                a[1] + (b[1] - a[1]) * s,
                                a[2] + (b[2] - a[2]) * s,
                            ]
                        };
                        let c0 = [0.04, 0.06, 0.16];
                        let c1 = [0.13, 0.11, 0.28];
                        let c2 = [0.36, 0.20, 0.37];
                        let c3 = [0.76, 0.42, 0.46];
                        let mut col = if ny < 0.42 {
                            mix3(c0, c1, (ny / 0.42).clamp(0.0, 1.0))
                        } else if ny < 0.72 {
                            mix3(c1, c2, ((ny - 0.42) / 0.30).clamp(0.0, 1.0))
                        } else {
                            mix3(c2, c3, ((ny - 0.72) / 0.28).clamp(0.0, 1.0))
                        };

                        // Soft glowing crescent moon with subtle parallax
                        let mx = (0.78 - par_x * 0.8) * wf;
                        let my = (0.24 - par_y * 0.8) * hf;
                        let md = ((px - mx).powi(2) + (py - my).powi(2)).sqrt();
                        let m_rad = 24.0 * k;
                        let moon_halo = (-md / (95.0 * k)).exp() * 0.42 * kk;
                        col[0] += moon_halo * 0.95;
                        col[1] += moon_halo * 0.88;
                        col[2] += moon_halo * 1.00;
                        let md_cut = ((px - (mx - 8.5 * k)).powi(2) + (py - (my - 5.5 * k)).powi(2)).sqrt();
                        let moon_disc = (1.0 - smoothstep(m_rad - 1.2 * k, m_rad + 0.8 * k, md))
                            * smoothstep(m_rad * 0.84, m_rad * 0.96, md_cut);
                        col = mix3(col, [1.0, 0.97, 0.90], moon_disc * 0.92);

                        // Layered drifting stylized dusk clouds
                        let c_shift = t * 0.012;
                        let cloud1 = (((nx + c_shift + par_x * 0.4) * 5.2).sin() * 0.5 + 0.5)
                            * (((nx * 11.5 - c_shift * 1.6) * 1.0).cos() * 0.35 + 0.65);
                        let cy1 = 0.67 + ((nx + c_shift) * 3.1).sin() * 0.03;
                        let cloud_band = (-(ny - cy1) / 0.065).powi(2);
                        let cl_a = ((-cloud_band).exp() * cloud1).clamp(0.0, 1.0) * 0.38;
                        col = mix3(col, [0.96, 0.66, 0.72], cl_a);

                        // Distant layered twilight mountain silhouettes
                        let h_near = 0.87
                            + (nx * 4.5 + par_x * 2.0).sin() * 0.045
                            + (nx * 10.5 - 1.2).cos() * 0.022;
                        let h_far = 0.81
                            + (nx * 3.2 - 0.5 + par_x).sin() * 0.055
                            + (nx * 8.1 + 0.8).sin() * 0.018;
                        let far_mask = smoothstep(h_far - 0.006, h_far + 0.006, ny);
                        let near_mask = smoothstep(h_near - 0.006, h_near + 0.006, ny);
                        col = mix3(col, [0.16, 0.11, 0.24], far_mask * 0.72);
                        col = mix3(col, [0.06, 0.05, 0.12], near_mask * 0.94);

                        // Gentle warm cursor starlight bloom + optional pulse
                        let spot = (-d / (185.0 * k)).exp() * 0.16 * kk;
                        let p_glow = ring * 0.14 * kk;
                        col[0] += spot * 1.0 + p_glow * 1.0;
                        col[1] += spot * 0.72 + p_glow * 0.72;
                        col[2] += spot * 0.86 + p_glow * 0.85;

                        pixels.push(Color32::from_rgba_unmultiplied(
                            (col[0].clamp(0.0, 1.0) * 255.0) as u8,
                            (col[1].clamp(0.0, 1.0) * 255.0) as u8,
                            (col[2].clamp(0.0, 1.0) * 255.0) as u8,
                            (corner_mask * 255.0) as u8,
                        ));
                        continue;
                    }

                    let (line_a, fill_a, glow_a) = match style.mode {
                        AnimStyle::Anime => unreachable!(),
                        AnimStyle::Hex => {
                            let grown = 1.0 - smoothstep(reveal - 90.0 * k, reveal, d);
                            let (hx, hy, _, hz) = hex_coords(px / cell, py / cell);
                            let edge = 0.5 - hex_dist(hx, hy);
                            let line_width = 1.5 / cell;
                            let line = 1.0 - smoothstep(0.0, line_width, edge);
                            let falloff = (-d / (diag * reach)).exp();
                            let shade = 0.75 + 0.5 * hash2(hz, hz * 1.37);
                            (
                                line * grown * falloff * breathe * shade * 1.6
                                    + line * grown * ring * 1.8,
                                grown * ring * 0.08 * shade,
                                (-d / (150.0 * k)).exp() * breathe * 0.32 * grown,
                            )
                        }
                        AnimStyle::SciFi => {
                            let rdx = px - cx;
                            let rdy = py - cy;
                            let rd = (rdx * rdx + rdy * rdy).sqrt();
                            let ang = rdy.atan2(rdx).rem_euclid(TAU);
                            let trail = (sweep_angle - ang).rem_euclid(TAU);
                            let sweep = (-trail * 2.4).exp();
                            let beam = 1.0 - smoothstep(0.0, 0.045, trail);
                            let ring_step = 48.0 * k;
                            let ring_mod = (rd % ring_step - ring_step * 0.5).abs();
                            let hud_rings = 1.0 - smoothstep(
                                ring_step * 0.5 - 1.35 * k,
                                ring_step * 0.5,
                                ring_mod,
                            );
                            let cross_x = 1.0 - smoothstep(0.0, 1.1 * k, rdy.abs());
                            let cross_y = 1.0 - smoothstep(0.0, 1.1 * k, rdx.abs());
                            let cross = cross_x.max(cross_y) * 0.38;
                            let tick_zone = 1.0 - smoothstep(3.0 * k, 8.0 * k, (rd - 144.0 * k).abs());
                            let tick_ang = (ang * (18.0 / PI)).fract();
                            let tick = (1.0 - smoothstep(0.0, 0.09, tick_ang.min(1.0 - tick_ang))) * tick_zone;
                            let reticle_ring = 1.0 - smoothstep(0.0, 1.8 * k, (d - 34.0 * k).abs());
                            let center_fade = (-rd / (diag * 0.62)).exp();
                            let line_a = (hud_rings * (0.42 + sweep * 1.15 + ring * 1.1)
                                + cross * (0.6 + sweep * 0.6)
                                + tick * (0.7 + sweep * 0.8))
                                * center_fade
                                + reticle_ring * 1.45;
                            let fill_a = sweep * 0.14 * center_fade * (1.0 - smoothstep(185.0 * k, 210.0 * k, rd))
                                + beam * 0.12 * center_fade;
                            let glow_a = (-d / (125.0 * k)).exp() * 0.28 + ring * 0.14;
                            (line_a, fill_a, glow_a)
                        }
                        AnimStyle::Cinematic => {
                            let nx = px / wf.max(1.0);
                            let ny = py / hf.max(1.0);
                            let mut ribbon = 0.0_f32;
                            let mut sheen = 0.0_f32;
                            for i in 0..5 {
                                let fi = i as f32;
                                let freq = 1.8 + fi * 0.52;
                                let speed = 0.42 + fi * 0.14;
                                let amp = 0.055 + 0.018 * (fi * 1.7).sin();
                                let base_y = 0.24 + fi * 0.135;
                                let wy = base_y
                                    + (nx * freq * TAU * 0.55 + t * speed + fi * 1.3).sin() * amp
                                    + (nx * 4.2 - t * speed * 0.65 + fi).cos() * (amp * 0.35);
                                let dist_y = (ny - wy).abs();
                                let crest = (-(dist_y / 0.0085).powi(2)).exp();
                                let aura = (-(dist_y / 0.085).powi(2)).exp() * 0.16;
                                ribbon += crest * (0.65 + 0.35 * (fi * 0.7).cos());
                                sheen += aura;
                            }
                            let spot = (-d / (210.0 * k)).exp();
                            let anamorphic = (-(dy / (44.0 * k)).powi(2)).exp()
                                * (-(dx / (320.0 * k)).powi(2)).exp()
                                * 0.24;
                            let line_a = ribbon * (0.72 + spot * 1.45 + ring * 0.75);
                            let fill_a = sheen * (0.55 + spot * 0.9) + anamorphic;
                            let glow_a = spot * 0.30 * breathe + ring * 0.09;
                            (line_a, fill_a, glow_a)
                        }
                        AnimStyle::Particles => {
                            let spot = (-d / (180.0 * k)).exp();
                            let vign = 1.0 - smoothstep(
                                diag * 0.25,
                                diag * 0.78,
                                ((px - cx).powi(2) + (py - cy).powi(2)).sqrt(),
                            );
                            (
                                0.0,
                                ring * 0.065 + vign * 0.025,
                                spot * 0.24 * breathe + ring * 0.10,
                            )
                        }
                        AnimStyle::Matrix => {
                            let pitch = 16.0 * k;
                            let gx = (px / pitch).floor() * pitch + pitch * 0.5;
                            let gy = (py / pitch).floor() * pitch + pitch * 0.5;
                            let cdx = gx - origin.0;
                            let cdy = gy - origin.1;
                            let cd = (cdx * cdx + cdy * cdy).sqrt();
                            let cell_ring = (-((cd - ring_radius) / (58.0 * k)).powi(2)).exp() * (1.0 - tt) * pulse_k;
                            let cell_spot = (-cd / (145.0 * k)).exp();
                            let energy = (cell_spot * 0.85 + cell_ring * 1.15).clamp(0.0, 1.35);
                            let half = (2.1 + energy * 3.0) * k;
                            let lx = (px - gx).abs();
                            let ly = (py - gy).abs();
                            let box_sdf = lx.max(ly) - half;
                            let dot = 1.0 - smoothstep(-0.7 * k, 0.7 * k, box_sdf);
                            let base_a = 0.28 + energy * 1.55;
                            (
                                dot * base_a * breathe,
                                dot * (cell_ring * 0.24 + cell_spot * 0.14),
                                (-d / (135.0 * k)).exp() * 0.18,
                            )
                        }
                        AnimStyle::MatrixRain => {
                            // Subtle emerald ambient wash + cursor glow behind
                            // crisp falling monospace glyph columns drawn on top.
                            lc = [0.22, 0.91, 0.45, 0.30];
                            gc = [0.16, 0.82, 0.38, 0.46];
                            let spot = (-d / (170.0 * k)).exp();
                            let scan = 0.88 + 0.12 * (py * 0.9).sin();
                            let fill = (0.045 * scan + ring * 0.08) * (1.0 - (py / hf) * 0.25);
                            (0.0, fill, spot * 0.22)
                        }
                        AnimStyle::WarpGrid => {
                            // 3D perspective horizon grid scrolling gently forward
                            // with cursor-reactive horizon shift & cyan-blue glow.
                            lc = [0.35, 0.78, 0.98, 0.34];
                            gc = [0.25, 0.65, 1.0, 0.56];
                            let nx = (px - cx) / (wf * 0.5).max(1.0);
                            let horizon = 0.36 + (origin.1 / hf.max(1.0) - 0.5) * 0.08;
                            let ny = py / hf.max(1.0);
                            let dy_h = ny - horizon;
                            let h_glow = (-(dy_h / 0.085).powi(2)).exp();
                            let spot = (-d / (165.0 * k)).exp();
                            if dy_h > 0.008 {
                                let z = 0.34 / dy_h;
                                let u = nx * z;
                                let v = z + t * 1.45;
                                let fu = fract(u * 0.95);
                                let fv = fract(v * 0.55);
                                let lw = (0.032 + dy_h * 0.035).clamp(0.025, 0.065);
                                let lu = 1.0 - smoothstep(0.0, lw, fu.min(1.0 - fu));
                                let lv = 1.0 - smoothstep(0.0, lw, fv.min(1.0 - fv));
                                let depth_fade = (dy_h / 0.65).clamp(0.0, 1.0).powf(0.65);
                                let side_fade = (1.0 - (nx.abs() * 0.58).clamp(0.0, 1.0)).powf(0.8);
                                let grid = lu.max(lv) * depth_fade * side_fade;
                                (
                                    grid * (1.25 + spot * 1.3 + ring * 1.2),
                                    h_glow * 0.22,
                                    h_glow * 0.26 + spot * 0.22,
                                )
                            } else {
                                // Subtle deep sky horizon glow + starlight shimmer
                                let star = hash2((px * 0.5).floor(), (py * 0.5).floor());
                                let twinkle = if star > 0.996 { 0.45 + 0.55 * (t * 2.5 + star * 50.0).sin() } else { 0.0 };
                                (twinkle, h_glow * 0.14, h_glow * 0.20 + spot * 0.14)
                            }
                        }
                        AnimStyle::Aurora => {
                            // Flowing organic multi-band northern lights curtains
                            // blending teal-mint & warm solar shimmer.
                            let nx = px / wf.max(1.0);
                            let ny = py / hf.max(1.0);
                            let wave1 = (nx * 4.2 + t * 0.48 + (ny * 2.5 - t * 0.22).sin() * 0.9).sin();
                            let wave2 = (nx * 6.8 - t * 0.36 + (nx * 2.1 + t * 0.3).cos() * 1.1).sin();
                            let curtain = ((wave1 * 0.6 + wave2 * 0.4) * 0.5 + 0.5).powf(1.65);
                            let band_y = (-(ny - (0.38 + wave1 * 0.14)) / 0.30).powi(2);
                            let band = (-band_y).exp();
                            let mix_t = (nx * 0.7 + wave2 * 0.3 + 0.5).clamp(0.0, 1.0);
                            lc = [
                                0.30 + mix_t * 0.28,
                                0.88 - mix_t * 0.16,
                                0.72 - mix_t * 0.18,
                                0.36,
                            ];
                            gc = [
                                0.22 + mix_t * 0.52,
                                0.86 - mix_t * 0.18,
                                0.66 - mix_t * 0.34,
                                0.56,
                            ];
                            let spot = (-d / (195.0 * k)).exp();
                            let streak = curtain * band;
                            (
                                streak * (0.45 + spot * 0.65),
                                streak * (0.48 + ring * 0.28),
                                streak * 0.32 + spot * 0.26,
                            )
                        }
                        AnimStyle::Ocean => {
                            // Rolling layered ocean swells with moonlit crests.
                            let nx = px / wf.max(1.0);
                            let ny = py / hf.max(1.0);
                            let w1 = (nx * 6.0 + t * 0.5 + (ny * 3.0).sin() * 1.2).sin();
                            let w2 =
                                (nx * 11.0 - t * 0.34 + (ny * 5.5 + t * 0.2).cos() * 0.9).sin();
                            let swell = (w1 * 0.6 + w2 * 0.4) * 0.5 + 0.5;
                            let depth = ny;
                            lc = [
                                0.10 + swell * 0.10,
                                0.40 + swell * 0.28 + (1.0 - depth) * 0.10,
                                0.70 + swell * 0.28,
                                0.44,
                            ];
                            gc = [
                                0.16 + swell * 0.24,
                                0.56 + swell * 0.32,
                                0.88 + swell * 0.12,
                                0.58,
                            ];
                            let crest = smoothstep(0.72, 1.0, swell);
                            let spot = (-d / (190.0 * k)).exp();
                            (
                                crest * (0.34 + spot * 0.66),
                                swell * 0.10 + ring * 0.08,
                                spot * 0.28 + swell * 0.12 * breathe,
                            )
                        }
                        AnimStyle::Starfield => {
                            // Parallax star layers twinkling over deep indigo.
                            let nx = px / wf.max(1.0);
                            let ny = py / hf.max(1.0);
                            let mut star = 0.0_f32;
                            for (scale, drift, thresh) in
                                [(26.0_f32, 6.0_f32, 0.985), (44.0, -4.0, 0.990), (72.0, 2.5, 0.993)]
                            {
                                let gx = (px + t * drift) / scale;
                                let gy = (py + t * drift * 0.35) / scale;
                                let ix = gx.floor();
                                let iy = gy.floor();
                                let h = hash2(ix * 1.7 + scale, iy * 2.3 - scale);
                                if h > thresh {
                                    let fx = gx - ix - 0.5;
                                    let fy = gy - iy - 0.5;
                                    let dist = (fx * fx + fy * fy).sqrt();
                                    let tw = 0.55 + 0.45 * (t * 3.0 + h * 100.0).sin();
                                    star = star.max((1.0 - smoothstep(0.0, 0.17, dist)) * tw);
                                }
                            }
                            lc = [0.16, 0.20, 0.42, 0.40];
                            gc = [0.30, 0.38, 0.72, 0.55];
                            let neb = (((nx * 3.1 + t * 0.05).sin()
                                * (ny * 2.4 - t * 0.04).cos())
                                * 0.5
                                + 0.5)
                                * 0.35;
                            let spot = (-d / (230.0 * k)).exp();
                            (
                                star * 1.4,
                                neb * 0.10 + ring * 0.06,
                                star * 0.9 + neb * 0.24 + spot * 0.16,
                            )
                        }
                        AnimStyle::Bokeh => {
                            // Drifting soft-focus light discs with a warm hue drift.
                            let hue = hash2(
                                ((px + t * 3.0) / 150.0).floor(),
                                ((py - t * 2.0) / 150.0).floor(),
                            );
                            lc = [
                                0.45 + hue * 0.45,
                                0.32 + (1.0 - hue) * 0.42,
                                0.55 + (1.0 - hue * 0.6) * 0.40,
                                0.42,
                            ];
                            gc = [
                                0.60 + hue * 0.40,
                                0.44 + (1.0 - hue) * 0.46,
                                0.66 + (1.0 - hue * 0.5) * 0.34,
                                0.60,
                            ];
                            let scale = 74.0 * k;
                            let mut discs = 0.0_f32;
                            for oy in -1..=1 {
                                for ox in -1..=1 {
                                    let gx = ((px + t * 9.0) / scale).floor() + ox as f32;
                                    let gy = ((py + t * 5.5) / scale).floor() + oy as f32;
                                    let h1 = hash2(gx * 3.7, gy * 1.9);
                                    let h2 = hash2(gx * 1.3 + 40.0, gy * 5.1 + 17.0);
                                    let dxp = (gx + 0.15 + 0.7 * h1) * scale - t * 9.0;
                                    let dyp = (gy + 0.15 + 0.7 * h2) * scale - t * 5.5;
                                    let rr = (0.10 + 0.16 * h1) * scale;
                                    let dd = ((px - dxp).powi(2) + (py - dyp).powi(2)).sqrt();
                                    let disc = 1.0 - smoothstep(rr * 0.55, rr, dd);
                                    discs = discs.max(disc * (0.35 + 0.65 * h2));
                                }
                            }
                            let spot = (-d / (200.0 * k)).exp();
                            (
                                0.0,
                                discs * 0.34 + spot * 0.10,
                                discs * 0.55 * breathe + spot * 0.24,
                            )
                        }
                        AnimStyle::Nebula => {
                            // Layered drifting interstellar gas with a bright core.
                            let nx = px / wf.max(1.0);
                            let ny = py / hf.max(1.0);
                            let n1 = ((nx * 3.4 + t * 0.06).sin() * (ny * 2.7 - t * 0.05).cos()
                                + (nx * 6.1 - t * 0.04).cos() * (ny * 5.3 + t * 0.03).sin())
                                * 0.25
                                + 0.5;
                            let n2 = ((nx * 9.0 - t * 0.08).sin() * (ny * 7.6 + t * 0.07).cos())
                                * 0.5
                                + 0.5;
                            let gas = (n1 * 0.7 + n2 * 0.3).clamp(0.0, 1.0);
                            let core = 1.0 - smoothstep(0.0, diag * 0.6, d);
                            lc = [
                                0.34 + gas * 0.34,
                                0.16 + gas * 0.22,
                                0.52 + gas * 0.36,
                                0.40,
                            ];
                            gc = [
                                0.62 + core * 0.36,
                                0.30 + core * 0.44,
                                0.86 + core * 0.14,
                                0.58,
                            ];
                            let spot = (-d / (210.0 * k)).exp();
                            let fil = smoothstep(0.55, 0.92, gas);
                            (
                                fil * (0.30 + spot * 0.60),
                                gas * 0.16 + ring * 0.08,
                                fil * 0.34 * breathe + spot * 0.30,
                            )
                        }
                    };

                    let ra = (line_a * lc[3] + (glow_a + fill_a) * gc[3]).clamp(0.0, 1.0)
                        * kk
                        * corner_mask;
                    if ra <= 0.001 {
                        pixels.push(Color32::TRANSPARENT);
                    } else {
                        let inv = ra / corner_mask;
                        let r = (lc[0] * line_a * lc[3] + gc[0] * (glow_a + fill_a) * gc[3]) / inv;
                        let gr = (lc[1] * line_a * lc[3] + gc[1] * (glow_a + fill_a) * gc[3]) / inv;
                        let b = (lc[2] * line_a * lc[3] + gc[2] * (glow_a + fill_a) * gc[3]) / inv;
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
                self.tex = Some(ui.ctx().load_texture("hive-comb", image, TextureOptions::LINEAR));
            }
            // Frost snapshot: a 1/6-resolution copy that glass tiles paint
            // stretched behind their translucent tint (never opaque black).
            if now - self.blur_last >= 0.12 {
                let ds = 6usize;
                let bw = (w / ds).max(1);
                let bh = (h / ds).max(1);
                let mut bbuf = Vec::with_capacity(bw * bh * 4);
                for by in 0..bh {
                    for bx in 0..bw {
                        let (mut r, mut g, mut b, mut a, mut n) =
                            (0u32, 0u32, 0u32, 0u32, 0u32);
                        for yy in (by * ds)..((by + 1) * ds).min(h) {
                            for xx in (bx * ds)..((bx + 1) * ds).min(w) {
                                let c = pixels[yy * w + xx];
                                r += c.r() as u32;
                                g += c.g() as u32;
                                b += c.b() as u32;
                                a += c.a() as u32;
                                n += 1;
                            }
                        }
                        let n = n.max(1);
                        bbuf.push((r / n) as u8);
                        bbuf.push((g / n) as u8);
                        bbuf.push((b / n) as u8);
                        bbuf.push((a / n) as u8);
                    }
                }
                let bimg = egui::ColorImage::from_rgba_unmultiplied([bw, bh], &bbuf);
                if let Some(tex) = &mut self.blur_tex {
                    tex.set(bimg, TextureOptions::LINEAR);
                } else {
                    self.blur_tex =
                        Some(ui.ctx().load_texture("hive-comb-blur", bimg, TextureOptions::LINEAR));
                }
                self.blur_last = now;
            }
            self.last = now;
            self.sig = sig;
        }
        self.tex.as_ref().map(|tex| tex.id())
    }

    /// Rounded variant used by the Control Center preview strip.
    /// Blurred backdrop frost for `rect`, UV-mapped inside `content`.
    fn frost(&self, rect: Rect, content: Rect) -> Option<(egui::TextureId, Rect)> {
        let tex = self.blur_tex.as_ref()?;
        let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        Some((tex.id(), uv_in(content, rect, full)))
    }

    fn paint_round(&mut self, ui: &Ui, rect: Rect, style: CombStyle, cr: egui::CornerRadius) {
        if let Some(id) = self.ensure_tex(ui, rect, style) {
            ui.painter().add(
                egui::epaint::RectShape::filled(rect, cr, Color32::WHITE)
                    .with_texture(id, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))),
            );
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }

    fn paint(&mut self, ui: &Ui, rect: Rect, style: CombStyle) {
        let _ = self.ensure_tex(ui, rect, style);
        if let Some(tex) = &self.tex {
            ui.painter().image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        let t = self.phase;

        // Crisp high-DPI vector overlay for the Particle Array constellation.
        if style.mode == AnimStyle::Particles {
            let painter = ui.painter();
            let w = rect.width();
            let h = rect.height();
            let diag = (w * w + h * h).sqrt();
            let tt = fract(t / 4.5);
            let ring_radius = tt * diag * 0.75;
            let pulse_k = if style.pulse_enabled { 1.0 } else { 0.0 };
            let origin_pos = Pos2::new(rect.left() + style.origin.0, rect.top() + style.origin.1);
            let positions: Vec<(Pos2, f32, f32)> = self
                .particles
                .iter()
                .filter_map(|p| {
                    let drift_x = (t * p.speed + p.phase).sin() * 3.5;
                    let drift_y = (t * p.speed * 0.8 + p.phase * 1.3).cos() * 3.5;
                    let lx = p.nx * w + drift_x;
                    let ly = p.ny * h + drift_y;
                    let sdf = bottom_rounded_rect_sdf(lx, ly, w, h, style.bottom_radius);
                    if sdf > -5.0 {
                        return None;
                    }
                    let pos = Pos2::new(rect.left() + lx, rect.top() + ly);
                    let d = (pos - origin_pos).length();
                    let ring = (-((d - ring_radius) / 68.0).powi(2)).exp() * (1.0 - tt) * pulse_k;
                    let prox = (-d / 150.0).exp();
                    let energy = (prox * 0.9 + ring * 1.15).clamp(0.0, 1.3);
                    Some((pos, p.size, energy))
                })
                .collect();

            let max_link = 92.0_f32;
            let max_link_sq = max_link * max_link;
            for i in 0..positions.len() {
                let (pi, _, ei) = positions[i];
                for j in (i + 1)..positions.len() {
                    let (pj, _, ej) = positions[j];
                    let dist_sq = (pi - pj).length_sq();
                    if dist_sq < max_link_sq {
                        let dist = dist_sq.sqrt();
                        let fade = 1.0 - dist / max_link;
                        let e = (ei + ej) * 0.5;
                        let a = ((0.045 + e * 0.34) * fade * style.strength).clamp(0.0, 1.0);
                        painter.line_segment(
                            [pi, pj],
                            Stroke::new(0.9 + e * 0.5, rgba(0xFFB95F, a)),
                        );
                    }
                }
            }
            for (pos, size, e) in positions {
                if e > 0.12 {
                    painter.circle_filled(
                        pos,
                        size + e * 4.5,
                        rgba(0xFF9E2E, (e * 0.12 * style.strength).clamp(0.0, 1.0)),
                    );
                }
                painter.circle_filled(
                    pos,
                    size + e * 0.9,
                    rgba(0xFFD08A, ((0.28 + e * 0.56) * style.strength).clamp(0.0, 1.0)),
                );
            }
        }

        // Crisp monospace falling code columns for Matrix Rain.
        if style.mode == AnimStyle::MatrixRain {
            const GLYPHS: &[u8] = b"0123456789ABCDEF+-*/=<>#$%&@";
            let painter = ui.painter();
            let w = rect.width();
            let h = rect.height();
            let col_step = 16.0_f32;
            let row_step = 13.5_f32;
            let cols = (w / col_step).floor() as usize;
            let rows = (h / row_step).ceil() as usize + 1;
            let origin_pos = Pos2::new(rect.left() + style.origin.0, rect.top() + style.origin.1);
            let mono_font = FontId::new(11.0, FontFamily::Monospace);

            for c in 0..cols {
                let cf = c as f32;
                let col_speed = 4.2 + hash2(cf, 3.7) * 5.8;
                let trail_len = 9.0 + hash2(cf, 11.3) * 14.0;
                let span = rows as f32 + trail_len + 6.0;
                let offset = hash2(cf, 27.1) * span;
                let head = (t * col_speed + offset) % span;
                let lx = (cf + 0.5) * col_step;

                for step in 0..(trail_len as usize) {
                    let ry = head - step as f32;
                    let r_idx = ry.floor();
                    if r_idx < 0.0 || r_idx >= rows as f32 {
                        continue;
                    }
                    let ly = (r_idx + 0.5) * row_step;
                    if ly > h - 2.0 {
                        continue;
                    }
                    let sdf = bottom_rounded_rect_sdf(lx, ly, w, h, style.bottom_radius);
                    if sdf > -5.0 {
                        continue;
                    }
                    let pos = Pos2::new(rect.left() + lx, rect.top() + ly);
                    let prox = (-(pos - origin_pos).length() / 135.0).exp();
                    let fade = (1.0 - step as f32 / trail_len).powf(1.55);
                    let flicker = 0.78 + 0.22 * hash2(cf + (t * 6.0).floor(), r_idx * 1.9);
                    let a = ((fade * flicker * 0.85 + prox * 0.28 * fade) * style.strength).clamp(0.0, 1.0);
                    if a < 0.03 {
                        continue;
                    }
                    let g_seed = hash2(cf * 5.3 + r_idx * 13.7, (t * 3.5 + cf).floor());
                    let ch = GLYPHS[(g_seed * GLYPHS.len() as f32) as usize % GLYPHS.len()] as char;
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    let color = if step == 0 {
                        Color32::from_rgba_unmultiplied(216, 255, 228, (a * 255.0) as u8)
                    } else if step == 1 {
                        Color32::from_rgba_unmultiplied(110, 245, 152, (a * 255.0) as u8)
                    } else {
                        Color32::from_rgba_unmultiplied(44, 212, 102, (a * 255.0) as u8)
                    };
                    painter.text(pos, Align2::CENTER_CENTER, s, mono_font.clone(), color);
                }
            }
        }

        // Crisp twinkling stars, shooting meteors, and drifting sakura petals
        // for the live Anime Sky backdrop.
        if style.mode == AnimStyle::Anime {
            let painter = ui.painter();
            let w = rect.width();
            let h = rect.height();
            let origin_pos = Pos2::new(rect.left() + style.origin.0, rect.top() + style.origin.1);

            // Twinkling anime stars in the upper twilight sky
            for i in 0..56 {
                let fi = i as f32;
                let lx = hash2(fi, 2.3) * w;
                let ly = hash2(fi, 7.9) * h * 0.68;
                let sdf = bottom_rounded_rect_sdf(lx, ly, w, h, style.bottom_radius);
                if sdf > -4.0 {
                    continue;
                }
                let tw = 0.40 + 0.60 * (t * (1.2 + hash2(fi, 11.7) * 2.2) + fi * 1.9).sin().abs();
                let a = (tw * 0.85 * style.strength).clamp(0.0, 1.0);
                let pos = Pos2::new(rect.left() + lx, rect.top() + ly);
                let col = if i % 5 == 0 {
                    Color32::from_rgba_unmultiplied(255, 224, 240, (a * 255.0) as u8)
                } else if i % 3 == 0 {
                    Color32::from_rgba_unmultiplied(208, 232, 255, (a * 255.0) as u8)
                } else {
                    Color32::from_rgba_unmultiplied(255, 252, 245, (a * 255.0) as u8)
                };
                if i % 7 == 0 {
                    // 4-point diamond star flare
                    let s = 2.6 + tw * 2.6;
                    painter.line_segment(
                        [pos + Vec2::new(-s, 0.0), pos + Vec2::new(s, 0.0)],
                        Stroke::new(0.95_f32, col),
                    );
                    painter.line_segment(
                        [pos + Vec2::new(0.0, -s), pos + Vec2::new(0.0, s)],
                        Stroke::new(0.95_f32, col),
                    );
                } else {
                    painter.circle_filled(pos, 0.9 + tw * 0.9, col);
                }
            }

            // Sweeping diagonal shooting-star meteors ("Your Name" vibe)
            for m in 0..3 {
                let fm = m as f32;
                let period = 5.6 + fm * 2.3;
                let local_t = (t + fm * 2.7) % period;
                let active_dur = 1.15;
                if local_t > active_dur {
                    continue;
                }
                let p = local_t / active_dur;
                let start_x = w * (0.18 + fm * 0.28);
                let start_y = h * (0.04 + (fm % 2.0) * 0.09);
                let dir = Vec2::new(1.0, 0.56).normalized();
                let dist = p * (w * 0.62);
                let head = Vec2::new(start_x, start_y) + dir * dist;
                let tail_len = 86.0 * (1.0 - (p - 0.5).abs() * 0.9);
                let fade = (p * PI).sin().clamp(0.0, 1.0) * style.strength.clamp(0.0, 1.5);
                if bottom_rounded_rect_sdf(head.x, head.y, w, h, style.bottom_radius) > -4.0 {
                    continue;
                }
                let head_pos = Pos2::new(rect.left() + head.x, rect.top() + head.y);
                for seg in 0..8 {
                    let s0 = seg as f32 / 8.0;
                    let s1 = (seg + 1) as f32 / 8.0;
                    let p0 = head_pos - dir * (tail_len * s0);
                    let p1 = head_pos - dir * (tail_len * s1);
                    let seg_a = ((1.0 - s0).powi(2) * 0.85 * fade).clamp(0.0, 1.0);
                    let col = if seg < 2 {
                        Color32::from_rgba_unmultiplied(245, 250, 255, (seg_a * 255.0) as u8)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 198, 224, (seg_a * 255.0) as u8)
                    };
                    painter.line_segment([p0, p1], Stroke::new(2.1 * (1.0 - s0 * 0.7), col));
                }
                painter.circle_filled(
                    head_pos,
                    2.6,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (fade.clamp(0.0, 1.0) * 245.0) as u8),
                );
            }

            // Drifting sakura (cherry blossom) petals with gentle cursor breeze
            for i in 0..30 {
                let fi = i as f32;
                let fall_speed = 18.0 + hash2(fi, 4.1) * 24.0;
                let drift_speed = 11.0 + hash2(fi, 9.7) * 14.0;
                let base_x = hash2(fi, 15.3) * (w + 60.0) - 30.0;
                let base_y = hash2(fi, 21.9) * (h + 40.0) - 20.0;
                let mut lx = (base_x + t * drift_speed + (t * 0.9 + fi).sin() * 18.0)
                    .rem_euclid(w + 40.0)
                    - 20.0;
                let ly = (base_y + t * fall_speed).rem_euclid(h + 30.0) - 15.0;

                // Soft breeze deflection near mouse cursor
                let raw_pos = Pos2::new(rect.left() + lx, rect.top() + ly);
                let delta = raw_pos - origin_pos;
                let dist = delta.length();
                let breeze = (-dist / 95.0).exp();
                if dist > 1.0 {
                    lx += (delta.x / dist) * breeze * 22.0;
                }

                let sdf = bottom_rounded_rect_sdf(lx, ly, w, h, style.bottom_radius);
                if sdf > -4.0 {
                    continue;
                }
                let pos = Pos2::new(rect.left() + lx, rect.top() + ly);
                let angle = t * (0.9 + hash2(fi, 33.1) * 1.1) + fi * 2.1;
                let tumble = (t * (1.4 + hash2(fi, 47.3)) + fi).cos().abs().max(0.28);
                let size = 3.6 + hash2(fi, 59.1) * 3.0;
                let ux = Vec2::new(angle.cos(), angle.sin()) * size;
                let uy = Vec2::new(-angle.sin(), angle.cos()) * (size * 0.62 * tumble);
                let petal = vec![
                    pos + ux * 1.15,
                    pos + ux * 0.3 + uy * 0.95,
                    pos - ux * 0.65 + uy * 0.72,
                    pos - ux * 1.05,
                    pos - ux * 0.65 - uy * 0.72,
                    pos + ux * 0.3 - uy * 0.95,
                ];
                let a = ((0.64 + breeze * 0.30) * style.strength).clamp(0.0, 1.0);
                let col = if i % 2 == 0 {
                    Color32::from_rgba_unmultiplied(255, 198, 219, (a * 255.0) as u8)
                } else {
                    Color32::from_rgba_unmultiplied(255, 160, 196, (a * 255.0) as u8)
                };
                painter.add(egui::Shape::convex_polygon(petal, col, Stroke::NONE));
            }
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
}

fn comb_from_palette(
    mode: AnimStyle,
    p: &Palette,
    origin: (f32, f32),
    strength: f32,
    speed: f32,
    pulse_enabled: bool,
) -> CombStyle {
    CombStyle {
        mode,
        line: [
            p.comb_line.r() as f32 / 255.0,
            p.comb_line.g() as f32 / 255.0,
            p.comb_line.b() as f32 / 255.0,
            p.comb_line.a() as f32 / 255.0,
        ],
        glow: [
            p.comb_glow.r() as f32 / 255.0,
            p.comb_glow.g() as f32 / 255.0,
            p.comb_glow.b() as f32 / 255.0,
            p.comb_glow.a() as f32 / 255.0,
        ],
        strength,
        speed,
        pulse_enabled,
        origin,
        reveal_seconds: 1.8,
        bottom_radius: WIN_RADIUS,
    }
}

// ---------------------------------------------------------------------------
// macOS Control Center — Liquid Glass painting helpers
// ---------------------------------------------------------------------------

/// Classic ease-out-back overshoot used while bento tiles materialize.
fn ease_out_back(t: f32) -> f32 {
    let c1 = 1.70158;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

/// Smooth quintic ease-in-out (smootherstep) for tab switches (0..1 -> 0..1).
/// Zero velocity and zero acceleration at both ends, so the slide starts and
/// settles without any visible hitch.
fn section_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Row-staggered growth (0 → overshoot → 1) for tile `row`, `age` seconds
/// after the panel started opening (35 ms per row, 320 ms per tile).
fn tile_grow(age: f32, row: usize) -> f32 {
    let t = ((age - row as f32 * 0.035) / 0.32).clamp(0.0, 1.0);
    ease_out_back(t).clamp(0.0, 1.05)
}

/// Grow a tile about its own centre with a small upward settle.
fn grow_rect(r: Rect, g: f32) -> Rect {
    let k = 0.94 + 0.06 * g;
    let c = r.center() + Vec2::new(0.0, (1.0 - g) * 6.0);
    Rect::from_center_size(c, Vec2::new(r.width() * k, r.height() * k))
}

/// Materialize transform: scale `r` about the gear anchor and settle downward
/// into place — the macOS Tahoe popover "bento materialize" motion.
fn scale_about(r: Rect, origin: Pos2, s: f32, off: Vec2) -> Rect {
    Rect::from_min_max(
        origin + (r.min - origin) * s + off,
        origin + (r.max - origin) * s + off,
    )
}

/// A Control Center card: flat near-black fill + hairline rim in the style
/// of the About card. The Liquid Glass frost/sheen is gone by user request,
/// so `content` and `backdrop` are kept only for call-site compatibility.
fn paint_glass_tile(
    painter: &egui::Painter,
    rect: Rect,
    cr: egui::CornerRadius,
    content: Rect,
    backdrop: Option<TextureId>,
    alpha: f32,
) {
    let a = alpha.clamp(0.0, 1.0);
    let _ = (content, backdrop);
    if glass_menu_on() {
        // Settings menu glass mode: honey-tinted glass tiles in the same
        // family as the bottom switch-tab pill (no black card).
        paint_glass(painter, rect, cr, None, 0xFFB95F, 0.16, a, 0.0);
        painter.rect_filled(rect, cr, with_alpha(rgba(0xFFB95F, 0.10), a));
        painter.rect_stroke(
            rect,
            cr,
            Stroke::new(1.0_f32, with_alpha(rgba(0xFFD9A0, 0.30), a)),
            egui::StrokeKind::Inside,
        );
        return;
    }
    // Contact shadow so the card lifts off the black popover.
    painter.rect_filled(
        rect.translate(Vec2::new(0.0, 3.0)),
        cr,
        with_alpha(rgba(0x000000, 0.35), a),
    );
    // Near-black card body.
    painter.rect_filled(rect, cr, with_alpha(rgba(0x26262B, 0.95), a));
    // Hairline rim.
    painter.rect_stroke(
        rect,
        cr,
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.10), a)),
        egui::StrokeKind::Inside,
    );
}

/// sRGB → premultiplied, which is what `epaint::Vertex` stores.
fn premul(c: Color32) -> Color32 {
    let a = c.a() as u32;
    Color32::from_rgba_premultiplied(
        ((c.r() as u32 * a) / 255) as u8,
        ((c.g() as u32 * a) / 255) as u8,
        ((c.b() as u32 * a) / 255) as u8,
        c.a(),
    )
}

/// Outline of a rounded rect as a convex polygon (clockwise, y-down), so a
/// gradient can respect the corners instead of spilling past them.
fn rounded_points(rect: Rect, cr: egui::CornerRadius, seg: usize) -> Vec<Pos2> {
    let arcs: [(f32, f32, f32, f32, f32); 4] = [
        (
            rect.left() + cr.nw as f32,
            rect.top() + cr.nw as f32,
            cr.nw as f32,
            180.0,
            270.0,
        ),
        (
            rect.right() - cr.ne as f32,
            rect.top() + cr.ne as f32,
            cr.ne as f32,
            270.0,
            360.0,
        ),
        (
            rect.right() - cr.se as f32,
            rect.bottom() - cr.se as f32,
            cr.se as f32,
            0.0,
            90.0,
        ),
        (
            rect.left() + cr.sw as f32,
            rect.bottom() - cr.sw as f32,
            cr.sw as f32,
            90.0,
            180.0,
        ),
    ];
    let mut pts: Vec<Pos2> = Vec::with_capacity(arcs.len() * (seg + 1));
    for (cx, cy, r, a0, a1) in arcs {
        for i in 0..=seg {
            let t = (a0 + (a1 - a0) * i as f32 / seg as f32).to_radians();
            pts.push(Pos2::new(cx + r * t.cos(), cy + r * t.sin()));
        }
    }
    pts
}

/// Rounded-rect vertical gradient (top → bottom). egui ships no gradient
/// API, so the Liquid Glass sheen is one convex fan mesh.
fn grad_rect(
    painter: &egui::Painter,
    rect: Rect,
    cr: egui::CornerRadius,
    top: Color32,
    bot: Color32,
) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    let pts = rounded_points(rect, cr, 7);
    if pts.len() < 3 {
        return;
    }
    let h = rect.height().max(1.0);
    let shade = |y: f32| {
        let t = ((y - rect.top()) / h).clamp(0.0, 1.0);
        premul(Color32::from_rgba_unmultiplied(
            (top.r() as f32 + (bot.r() as f32 - top.r() as f32) * t).round() as u8,
            (top.g() as f32 + (bot.g() as f32 - top.g() as f32) * t).round() as u8,
            (top.b() as f32 + (bot.b() as f32 - top.b() as f32) * t).round() as u8,
            (top.a() as f32 + (bot.a() as f32 - top.a() as f32) * t).round() as u8,
        ))
    };
    let c = rect.center();
    let mut m = egui::epaint::Mesh::default();
    m.vertices.push(egui::epaint::Vertex {
        pos: c,
        uv: Pos2::new(0.5, 0.5),
        color: shade(c.y),
    });
    for p in &pts {
        m.vertices.push(egui::epaint::Vertex {
            pos: *p,
            uv: Pos2::new(0.5, 0.5),
            color: shade(p.y),
        });
    }
    let n = pts.len() as u32;
    for i in 0..n {
        m.indices.extend_from_slice(&[0, i + 1, (i + 1) % n + 1]);
    }
    painter.add(egui::epaint::Shape::Mesh(m.into()));
}

/// Map `rect` into the texture UV that `cover`es `content` — used to sample
/// the blurred backdrop frost through a smaller glass shape.
fn uv_in(content: Rect, rect: Rect, cover: Rect) -> Rect {
    let w = content.width().max(1.0);
    let h = content.height().max(1.0);
    let u0 = (rect.left() - content.left()) / w;
    let v0 = (rect.top() - content.top()) / h;
    let u1 = (rect.right() - content.left()) / w;
    let v1 = (rect.bottom() - content.top()) / h;
    Rect::from_min_max(
        Pos2::new(cover.left() + u0 * cover.width(), cover.top() + v0 * cover.height()),
        Pos2::new(cover.left() + u1 * cover.width(), cover.top() + v1 * cover.height()),
    )
}

/// One piece of Liquid Glass, bottom → top:
/// contact shadow → backdrop frost → tint → white wash → top-down sheen →
/// specular rim (bright top edge, softer ring, bottom reflection).
/// `frost` is `(texture, uv)` of the blurred backdrop, or `None` for the
/// tint-only fallback (Apple's reduced-transparency behaviour).
fn paint_glass(
    painter: &egui::Painter,
    rect: Rect,
    cr: egui::CornerRadius,
    frost: Option<(egui::TextureId, Rect)>,
    body: u32,
    body_a: f32,
    alpha: f32,
    lift: f32,
) {
    let a = alpha.clamp(0.0, 1.0);
    let gl = glass_level();
    // Depth: lift off whatever sits behind it. `lift` 0 = the shape is nested
    // inside other glass, where a halo would read as dirt.
    if lift > 0.0 {
        painter.rect_filled(
            rect.translate(Vec2::new(0.0, 3.0)),
            cr,
            with_alpha(rgba(0x000000, 0.38), a * lift),
        );
    }
    // Frost — the blurred backdrop refracting through the pane.
    if let Some((id, uv)) = frost {
        let fa = (gl.clamp(0.0, 1.0) * a).clamp(0.0, 1.0);
        if fa > 0.001 {
            let fcol = if fa >= 0.999 {
                Color32::WHITE
            } else {
                Color32::from_white_alpha((fa * 255.0).round() as u8)
            };
            painter.add(egui::epaint::RectShape::filled(rect, cr, fcol).with_texture(id, uv));
        }
    }
    // Tint + white wash = the thickness of the glass.
    let tint_a = (body_a * (0.5 + 0.5 * gl)).clamp(0.0, 1.0);
    painter.rect_filled(rect, cr, with_alpha(rgba(body, tint_a), a));
    painter.rect_filled(
        rect,
        cr,
        with_alpha(rgba(0xFFFFFF, 0.07 * gl.min(2.0)), a),
    );
    // Sheen: bright along the top, gone by ~55% down.
    grad_rect(
        painter,
        rect,
        cr,
        with_alpha(rgba(0xFFFFFF, 0.15 * gl.min(2.0)), a),
        with_alpha(rgba(0xFFFFFF, 0.0), a),
    );
    // Specular rim: faint full ring, then a strong top edge and a soft
    // bottom reflection (the inset-shadow recipe from the CSS guides).
    painter.rect_stroke(
        rect,
        cr,
        Stroke::new(
            1.0_f32,
            with_alpha(rgba(0xFFFFFF, 0.18 * gl.min(2.0)), a),
        ),
        egui::StrokeKind::Inside,
    );
    let rx = (cr.nw as f32) + 3.0;
    painter.line_segment(
        [
            Pos2::new(rect.left() + rx, rect.top() + 0.5),
            Pos2::new(rect.right() - rx, rect.top() + 0.5),
        ],
        Stroke::new(
            1.0_f32,
            with_alpha(rgba(0xFFFFFF, 0.50 * gl.min(1.6)), a),
        ),
    );
    painter.line_segment(
        [
            Pos2::new(rect.left() + rx, rect.bottom() - 0.5),
            Pos2::new(rect.right() - rx, rect.bottom() - 0.5),
        ],
        Stroke::new(
            1.0_f32,
            with_alpha(rgba(0xFFFFFF, 0.26 * gl.min(1.6)), a),
        ),
    );
}

/// Text with a soft dark shadow so it stays legible on bright glass.
fn glass_text(
    painter: &egui::Painter,
    pos: Pos2,
    align: Align2,
    text: &str,
    font_id: FontId,
    color: Color32,
    alpha: f32,
) {
    let a = alpha.clamp(0.0, 1.0);
    painter.text(
        pos + Vec2::new(0.0, 1.0),
        align,
        text,
        font_id.clone(),
        with_alpha(rgba(0x000000, 0.55), a),
    );
    painter.text(pos, align, text, font_id, with_alpha(color, a));
}

// --- vector glyphs for the connectivity module and sliders ----------------

fn paint_icon_crosshair(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    painter.circle_stroke(c, r, Stroke::new(1.3_f32, color));
    painter.line_segment(
        [c + Vec2::new(-r - 2.6, 0.0), c + Vec2::new(-r * 0.5, 0.0)],
        Stroke::new(1.3_f32, color),
    );
    painter.line_segment(
        [c + Vec2::new(r * 0.5, 0.0), c + Vec2::new(r + 2.6, 0.0)],
        Stroke::new(1.3_f32, color),
    );
    painter.line_segment(
        [c + Vec2::new(0.0, -r - 2.6), c + Vec2::new(0.0, -r * 0.5)],
        Stroke::new(1.3_f32, color),
    );
    painter.line_segment(
        [c + Vec2::new(0.0, r * 0.5), c + Vec2::new(0.0, r + 2.6)],
        Stroke::new(1.3_f32, color),
    );
    painter.circle_filled(c, 1.4, color);
}

fn paint_icon_wave(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let mut pts = Vec::with_capacity(21);
    for i in 0..=20 {
        let t = i as f32 / 20.0;
        pts.push(Pos2::new(
            c.x + (t - 0.5) * 2.0 * r,
            c.y - (t * TAU * 1.5).sin() * r * 0.62,
        ));
    }
    painter.add(egui::Shape::line(pts, Stroke::new(1.4_f32, color)));
}

fn paint_icon_theme(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    painter.circle_stroke(c, r, Stroke::new(1.3_f32, color));
    painter.circle_filled(Pos2::new(c.x - r * 0.34, c.y - r * 0.34), r * 0.34, color);
}

fn paint_icon_sun(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    painter.circle_stroke(c, r * 0.52, Stroke::new(1.4_f32, color));
    for i in 0..8 {
        let a = i as f32 * TAU / 8.0;
        let d = Vec2::new(a.cos(), a.sin());
        painter.line_segment(
            [c + d * (r * 0.74), c + d * r],
            Stroke::new(1.3_f32, color),
        );
    }
}

fn paint_icon_speed(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    painter.circle_stroke(c, r, Stroke::new(1.3_f32, color));
    painter.line_segment(
        [c, c + Vec2::new(r * 0.52, -r * 0.52)],
        Stroke::new(1.4_f32, color),
    );
    painter.circle_filled(c, 1.5, color);
}

fn paint_icon_play(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    painter.add(egui::Shape::convex_polygon(
        vec![
            c + Vec2::new(-r * 0.42, -r * 0.6),
            c + Vec2::new(-r * 0.42, r * 0.6),
            c + Vec2::new(r * 0.66, 0.0),
        ],
        color,
        Stroke::NONE,
    ));
}

/// Truncate a file stem so it fits a Control Center column.
fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

/// Draw a soft, multi-layer macOS floating window drop shadow behind `rect`.
fn paint_tahoe_shadow(painter: &egui::Painter, rect: Rect, radius: f32) {
    // (spread, dy, alpha) from outermost ambient halo to tight contact rim
    let layers: [(f32, f32, f32); 10] = [
        (22.0, 12.0, 0.035),
        (18.0, 10.0, 0.045),
        (14.0, 8.0, 0.055),
        (11.0, 6.5, 0.068),
        (8.5, 5.0, 0.080),
        (6.0, 3.8, 0.095),
        (4.0, 2.6, 0.110),
        (2.5, 1.6, 0.125),
        (1.2, 0.8, 0.150),
        (0.4, 0.2, 0.180),
    ];
    for (spread, dy, alpha) in layers {
        let shadow_rect = rect.expand(spread).translate(Vec2::new(0.0, dy));
        painter.rect_filled(
            shadow_rect,
            egui::CornerRadius::same((radius + spread * 0.65).round() as u8),
            rgba(0x000000, alpha),
        );
    }
}

/// Draw a crisp vector macOS-style Settings gear icon rotated by `angle`.
fn paint_gear_icon(painter: &egui::Painter, center: Pos2, radius: f32, angle: f32, color: Color32) {
    let teeth = 8;
    let inner_r = radius * 0.68;
    let outer_r = radius;
    let tooth_half = 0.20_f32;
    let mut pts = Vec::with_capacity(teeth * 4);
    for i in 0..teeth {
        let base = angle + i as f32 * (TAU / teeth as f32);
        let a0 = base - tooth_half * 1.45;
        let a1 = base - tooth_half * 0.72;
        let a2 = base + tooth_half * 0.72;
        let a3 = base + tooth_half * 1.45;
        pts.push(center + Vec2::new(a0.cos() * inner_r, a0.sin() * inner_r));
        pts.push(center + Vec2::new(a1.cos() * outer_r, a1.sin() * outer_r));
        pts.push(center + Vec2::new(a2.cos() * outer_r, a2.sin() * outer_r));
        pts.push(center + Vec2::new(a3.cos() * inner_r, a3.sin() * inner_r));
    }
    painter.add(egui::Shape::closed_line(pts, Stroke::new(1.35_f32, color)));
    painter.circle_stroke(center, radius * 0.32, Stroke::new(1.35_f32, color));
}

/// Draw a download glyph: a downward arrow above a tray. When `phase` is
/// `Some(0..1)` the arrow loops from top to bottom for the Checking Update
/// state; `None` draws the resting icon.
fn paint_update_icon(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    color: Color32,
    phase: Option<f32>,
) {
    let r = radius;
    let stroke_w = 1.55_f32;
    let tray = Stroke::new(stroke_w, color);
    let left = center.x - r * 0.84;
    let right = center.x + r * 0.84;
    let tray_top = center.y + r * 0.42;
    let tray_bottom = center.y + r * 0.72;
    painter.line_segment([Pos2::new(left, tray_top), Pos2::new(left, tray_bottom)], tray);
    painter.line_segment(
        [Pos2::new(left, tray_bottom), Pos2::new(right, tray_bottom)],
        tray,
    );
    painter.line_segment(
        [Pos2::new(right, tray_bottom), Pos2::new(right, tray_top)],
        tray,
    );

    let (dy, alpha) = match phase {
        Some(p) => {
            let p = p.clamp(0.0, 1.0);
            let dy = (-r * 0.55) + p * (r * 0.95);
            let alpha = if p < 0.14 {
                (p / 0.14).clamp(0.0, 1.0)
            } else if p > 0.82 {
                ((1.0 - p) / 0.18).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (dy, alpha)
        }
        None => (0.0, 1.0),
    };
    let arrow = Stroke::new(stroke_w, with_alpha(color, alpha));
    let cx = center.x;
    let top = center.y - r * 0.68 + dy;
    let tip = center.y + r * 0.28 + dy;
    let head = center.y - r * 0.10 + dy;
    painter.line_segment([Pos2::new(cx, top), Pos2::new(cx, tip)], arrow);
    painter.line_segment([Pos2::new(cx - r * 0.46, head), Pos2::new(cx, tip)], arrow);
    painter.line_segment([Pos2::new(cx + r * 0.46, head), Pos2::new(cx, tip)], arrow);
}

/// Apply alpha multiplier to a Color32.
fn with_alpha(c: Color32, mul: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        c.r(),
        c.g(),
        c.b(),
        ((c.a() as f32) * mul.clamp(0.0, 1.0)).round() as u8,
    )
}

/// Icon drawn inside a Control Center capsule slider track.
#[derive(Clone, Copy)]
enum SliderIcon {
    Sun,
    Speed,
}

/// Capsule slider content. The caller paints the Liquid Glass tile first —
/// this only draws label, readout, and the track with the icon inside it.
fn paint_cc_slider(
    ui: &Ui,
    id: impl std::hash::Hash,
    rect: Rect,
    label: &str,
    readout: &str,
    value: &mut f32,
    min: f32,
    max: f32,
    alpha: f32,
    icon: SliderIcon,
) {
    let painter = ui.painter();
    glass_text(
        painter,
        Pos2::new(rect.left() + 12.0, rect.top() + 13.0),
        Align2::LEFT_CENTER,
        label,
        font(11.0, Weight::SemiBold),
        rgb(0xEDE6DD),
        alpha,
    );
    glass_text(
        painter,
        Pos2::new(rect.right() - 12.0, rect.top() + 13.0),
        Align2::RIGHT_CENTER,
        readout,
        font(10.5, Weight::Medium),
        rgb(0xC9C5BF),
        alpha,
    );

    let track = Rect::from_min_max(
        Pos2::new(rect.left() + 10.0, rect.bottom() - 24.0),
        Pos2::new(rect.right() - 10.0, rect.bottom() - 8.0),
    );
    let track_cr = egui::CornerRadius::same(8);
    let resp = ui.interact(track, ui.id().with(id), Sense::click_and_drag());
    if (resp.dragged() || resp.clicked()) && alpha > 0.6 {
        if let Some(p) = resp.interact_pointer_pos() {
            let t = ((p.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
            *value = min + t * (max - min);
        }
    }
    if resp.hovered() && alpha > 0.6 {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let frac = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    painter.rect_filled(track, track_cr, with_alpha(rgba(0x0E0E14, 0.42), alpha));
    let fill_w = (track.width() * frac).max(17.0).min(track.width());
    let fill_rect = Rect::from_min_size(track.min, Vec2::new(fill_w, track.height()));
    painter.rect_filled(fill_rect, track_cr, with_alpha(rgb(0xE8E6E3), 0.95 * alpha));

    // The glyph sits inside the track; the minimum fill always covers its
    // span, so it reads dark-on-light at every value.
    let icon_c = Pos2::new(track.left() + 11.0, track.center().y);
    let icon_col = with_alpha(rgb(0x2A2A2E), alpha);
    match icon {
        SliderIcon::Sun => paint_icon_sun(painter, icon_c, 4.8, icon_col),
        SliderIcon::Speed => paint_icon_speed(painter, icon_c, 5.2, icon_col),
    }

    // Crisp knob ring at the right tip of the fill (kept clear of the icon).
    if fill_w > 36.0 {
        let knob_x = (fill_rect.right() - 7.0).clamp(track.left() + 8.0, track.right() - 8.0);
        painter.circle_filled(
            Pos2::new(knob_x, track.center().y),
            5.6,
            with_alpha(rgb(0xFFFFFF), alpha),
        );
    }
}

/// Placeholder card for secondary app sections, rendered as Liquid Glass.
/// `offset` / `alpha` drive the Apple-style tab-switch slide + fade; `frost`
/// resolves the blurred backdrop under an arbitrary rect.
fn paint_section_card(
    painter: &egui::Painter,
    content_rect: Rect,
    title: &str,
    subtitle: &str,
    meta: &[(&str, &str)],
    offset: Vec2,
    alpha: f32,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
) {
    let a = alpha.clamp(0.0, 1.0);
    let card_size = Vec2::new(460.0, if meta.is_empty() { 112.0 } else { 184.0 });
    let card_center = Pos2::new(content_rect.center().x, content_rect.center().y - 18.0);
    let card = Rect::from_center_size(card_center, card_size).translate(offset);
    let cr = egui::CornerRadius::same(16);
    paint_glass(painter, card, cr, frost(card), 0x18181B, 0.42, a, 1.0);
    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 34.0),
        Align2::CENTER_CENTER,
        title,
        font(17.0, Weight::SemiBold),
        rgb(0xEDE6DD),
        a,
    );
    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 62.0),
        Align2::CENTER_CENTER,
        subtitle,
        font(12.0, Weight::Regular),
        rgb(0x9A9691),
        a,
    );
    if !meta.is_empty() {
        let sep_y = card.top() + 86.0;
        painter.line_segment(
            [Pos2::new(card.left() + 24.0, sep_y), Pos2::new(card.right() - 24.0, sep_y)],
            Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.14), a)),
        );
        for (i, (k, v)) in meta.iter().enumerate() {
            let y = sep_y + 22.0 + i as f32 * 24.0;
            glass_text(
                painter,
                Pos2::new(card.left() + 28.0, y),
                Align2::LEFT_CENTER,
                *k,
                font(11.5, Weight::Medium),
                rgb(0x9A9691),
                a,
            );
            glass_text(
                painter,
                Pos2::new(card.right() - 28.0, y),
                Align2::RIGHT_CENTER,
                *v,
                font(11.5, Weight::SemiBold),
                rgb(0xE8E8EA),
                a,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// WSA Settings helper (Windows-side Settings replication).
//
// Discovers the WSA install root and resolves `<root>\WsaClient\WsaClient.exe`,
// then exposes two actions mirroring WSA's System settings UI:
//   * Open Files/APK   ->  WsaClient.exe /launch wsa://com.android.documentsui
//   * Screen Reader    ->  HKCU\Software\Microsoft\WSA\\ScreenReaderEnabled
//                          (DWORD 0/1), mirrored for WsaClient.exe.
// ---------------------------------------------------------------------------
mod wsa_settings {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    const KEY_READ: u32 = 0x20019;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_DWORD: u32 = 4;
    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: *mut c_void,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut *mut c_void,
        ) -> i32;
        fn RegCreateKeyExW(
            hkey: *mut c_void,
            subkey: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            sam: u32,
            security: *const c_void,
            result: *mut *mut c_void,
            disposition: *mut u32,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: *mut c_void,
            name: *const u16,
            reserved: *mut u32,
            typ: *mut u32,
            data: *mut u8,
            cb: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: *mut c_void,
            value: *const u16,
            reserved: u32,
            vtype: u32,
            data: *const u8,
            data_size: u32,
        ) -> i32;
        fn RegCloseKey(hkey: *mut c_void) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            verb: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> *mut c_void;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hkcu() -> *mut c_void {
        (0x80000001u32 as i32) as isize as *mut c_void
    }

    /// Candidate WSA install roots, roughly in priority order.
    fn candidate_roots() -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let mut push = |p: PathBuf| {
            if !out.iter().any(|x| x == &p) {
                out.push(p);
            }
        };

        // 1) Beside this executable: handles a portable build running out of
        //    the WSA install tree and the installed layout
        //    (`C:\Program Files\WSA-Next\WSA-Next\...`).
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                push(dir.to_path_buf());
                if let Some(parent) = dir.parent() {
                    push(parent.to_path_buf());
                }
            }
        }

        // 2) Machine-wide install locations: "Program Files\WSA-Next\WSA-Next"
        //    as well as the older spaced "WSA Next" spelling.
        for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                let pf = PathBuf::from(pf);
                for base in ["WSA-Next", "WSA Next", "Windows Subsystem for Android"] {
                    let b = pf.join(base);
                    push(b.join("WSA-Next"));
                    push(b.join("WSA Next"));
                    push(b.clone());
                }
            }
        }

        // 3) Per-user package location / WindowsApps alias.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local);
            let wa = local.join("Microsoft").join("WindowsApps");
            let pkg = wa.join("MicrosoftCorporationII.WindowsSubsystemForAndroid_8wekyb3d8bbwe");
            push(pkg.join("WsaClient"));
            push(pkg);
            push(wa);
            for base in ["WSA-Next", "WSA Next"] {
                let b = local.join(base);
                push(b.join("WSA-Next"));
                push(b.clone());
            }
        }
        out
    }

    fn client_in(root: &Path) -> Option<PathBuf> {
        let nested = root.join("WsaClient").join("WsaClient.exe");
        if nested.is_file() {
            return Some(nested);
        }
        let direct = root.join("WsaClient.exe");
        if direct.is_file() {
            return Some(direct);
        }
        None
    }

    /// Absolute path of the real `WsaClient.exe` used by WSA settings.
    pub fn wsa_client_exe() -> Option<PathBuf> {
        for root in candidate_roots() {
            if let Some(exe) = client_in(&root) {
                return Some(exe);
            }
        }
        // Last resort: per-user App Execution Alias / WindowsApps copy.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let wa = PathBuf::from(local).join("Microsoft").join("WindowsApps");
            for cand in [
                wa.join("MicrosoftCorporationII.WindowsSubsystemForAndroid_8wekyb3d8bbwe")
                    .join("WsaClient.exe"),
                wa.join("WsaClient.exe"),
            ] {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }

    /// Open WSA's Files/APK manager through WsaClient.exe
    /// (`/launch wsa://com.android.documentsui`).
    pub fn open_files() {
        if let Some(exe) = wsa_client_exe() {
            let exe_w = wide(&exe.to_string_lossy());
            let params = wide("/launch wsa://com.android.documentsui");
            let dir_w = exe
                .parent()
                .map(|p| wide(&p.to_string_lossy()))
                .unwrap_or_else(|| wide(""));
            unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    exe_w.as_ptr(),
                    params.as_ptr(),
                    if dir_w.len() > 1 {
                        dir_w.as_ptr()
                    } else {
                        std::ptr::null()
                    },
                    SW_SHOWNORMAL,
                );
            }
        }
    }

    /// Open an external URL in the user's default browser.
    pub fn open_url(url: &str) {
        let op = wide("open");
        let file = wide(url);
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    /// Toggle Subsystem Screen Reader. WSA stores this as the DWORD value
    /// `ScreenReaderEnabled` under `HKCU\Software\Microsoft\WSA`.
    pub fn set_screen_reader(enabled: bool) {
        let val: u32 = if enabled { 1 } else { 0 };
        if let Some(key) = open_reg_wsa(true) {
            let sub = wide("ScreenReaderEnabled");
            unsafe {
                RegSetValueExW(
                    key,
                    sub.as_ptr(),
                    0,
                    REG_DWORD,
                    &val as *const u32 as *const u8,
                    std::mem::size_of::<u32>() as u32,
                );
                RegCloseKey(key);
            }
        }
    }

    /// Current ScreenReaderEnabled state (defaults to off when unset).
    pub fn screen_reader_enabled() -> bool {
        read_reg_wsa("ScreenReaderEnabled") == Some(1)
    }

    fn open_reg_wsa(create: bool) -> Option<*mut c_void> {
        let sub = wide("Software\\Microsoft\\WSA");
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            if create {
                let mut disp = 0u32;
                if RegCreateKeyExW(
                    hkcu(),
                    sub.as_ptr(),
                    0,
                    std::ptr::null_mut(),
                    0,
                    KEY_SET_VALUE | KEY_QUERY_VALUE,
                    std::ptr::null(),
                    &mut key,
                    &mut disp,
                ) != 0
                {
                    return None;
                }
            } else if RegOpenKeyExW(hkcu(), sub.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return None;
            }
            Some(key)
        }
    }

    fn read_reg_wsa(name: &str) -> Option<u32> {
        let key = open_reg_wsa(false)?;
        let nm = wide(name);
        unsafe {
            let mut ty = 0u32;
            let mut data: [u8; 4] = [0; 4];
            let mut cb = data.len() as u32;
            let r = RegQueryValueExW(
                key,
                nm.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                data.as_mut_ptr(),
                &mut cb,
            );
            RegCloseKey(key);
            if r == 0 && ty == REG_DWORD && cb >= 4 {
                Some(u32::from_le_bytes(data))
            } else {
                None
            }
        }
    }
}

/// WSA Next home card painted when WSA is installed. Replicates WSA's
/// Windows-side System settings: a "Files" row (opens WSA's Files/APK
/// manager through WsaClient.exe) and a "Subsystem Screen Reader" toggle
/// stored in `HKCU\Software\Microsoft\WSA\ScreenReaderEnabled`.
fn paint_wsa_home(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    content_rect: Rect,
    offset: Vec2,
    alpha: f32,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
) {
    let a = alpha.clamp(0.0, 1.0);
    let card_size = Vec2::new(460.0, 196.0);
    let card_center = Pos2::new(content_rect.center().x, content_rect.center().y - 16.0);
    let card = Rect::from_center_size(card_center, card_size).translate(offset);
    let cr = egui::CornerRadius::same(16);
    paint_glass(
        painter,
        card,
        cr,
        frost(card),
        0x18181B,
        0.42,
        a,
        1.0,
    );

    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 27.0),
        Align2::CENTER_CENTER,
        "WSA Next",
        font(17.0, Weight::SemiBold),
        rgb(0xEDE6DD),
        a,
    );
    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 49.0),
        Align2::CENTER_CENTER,
        "Windows Subsystem for Android settings",
        font(12.0, Weight::Regular),
        rgb(0x9A9691),
        a,
    );
    let sep_y = card.top() + 68.0;
    painter.line_segment(
        [
            Pos2::new(card.left() + 24.0, sep_y),
            Pos2::new(card.right() - 24.0, sep_y),
        ],
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.14), a)),
    );

    // Row 1: Files -> open WSA's Files/APK manager.
    let row1_y = sep_y + 32.0;
    let row1_lbl = Pos2::new(card.left() + 52.0, row1_y);
    let row1_btn = Rect::from_min_size(
        Pos2::new(card.right() - 136.0, row1_y - 13.0),
        Vec2::new(112.0, 26.0),
    );
    let open_resp = ui.interact(
        row1_btn.expand(4.0),
        ui.id().with("wsa-home-files-open"),
        Sense::click(),
    );
    if open_resp.clicked() {
        wsa_settings::open_files();
    }
    if open_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    paint_glass(
        painter,
        row1_btn,
        egui::CornerRadius::same(9),
        frost(row1_btn),
        0x1C1C1E,
        if open_resp.hovered() { 0.50 } else { 0.32 },
        a,
        0.0,
    );
    paint_icon_folder(
        painter,
        Pos2::new(card.left() + 32.0, row1_y),
        6.5,
        with_alpha(rgb(0xC9C5BF), a),
    );
    glass_text(
        painter,
        row1_lbl,
        Align2::LEFT_CENTER,
        "Files",
        font(12.5, Weight::Medium),
        rgb(0xE8E8EA),
        a,
    );
    glass_text(
        painter,
        Pos2::new(row1_btn.center().x - 6.0, row1_btn.center().y),
        Align2::CENTER_CENTER,
        "Open Files",
        font(11.0, Weight::SemiBold),
        rgb(0xE8E8EA),
        a,
    );
    // Arrow glyph at the right edge of the Open Files button.
    let tip = Pos2::new(row1_btn.right() - 13.0, row1_btn.center().y);
    let arrow = Stroke::new(1.5_f32, with_alpha(rgb(0xFFB95F), a));
    painter.line_segment([tip - Vec2::new(6.5, 0.0), tip], arrow);
    painter.line_segment([tip + Vec2::new(-3.0, -2.6), tip], arrow);
    painter.line_segment([tip, tip + Vec2::new(-3.0, 2.6)], arrow);

    // Row 2: Subsystem Screen Reader toggle.
    let row2_y = row1_y + 44.0;
    let mut enabled = wsa_settings::screen_reader_enabled();
    let track = Rect::from_center_size(
        Pos2::new(card.right() - 48.0, row2_y),
        Vec2::new(44.0, 22.0),
    );
    let toggle_resp = ui.interact(
        track.expand(8.0),
        ui.id().with("wsa-home-screen-reader"),
        Sense::click(),
    );
    if toggle_resp.clicked() {
        enabled = !enabled;
        wsa_settings::set_screen_reader(enabled);
    }
    if toggle_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let (track_tint, track_alpha) = if enabled {
        (0x0A84FF, 0.88)
    } else if toggle_resp.hovered() {
        (0x3A3A3C, 0.55)
    } else {
        (0x1C1C1E, 0.38)
    };
    paint_glass(
        painter,
        track,
        egui::CornerRadius::same(11),
        frost(track),
        track_tint,
        track_alpha,
        a,
        0.0,
    );
    let knob_r = 8.0;
    let knob_x = if enabled {
        track.right() - 11.0
    } else {
        track.left() + 11.0
    };
    let knob_c = Pos2::new(knob_x, track.center().y);
    painter.circle_filled(
        knob_c + Vec2::new(0.0, 0.7),
        knob_r + 0.3,
        rgba(0x000000, 0.22 * a),
    );
    painter.circle_filled(knob_c, knob_r, with_alpha(rgb(0xF7F7F7), a));
    painter.circle_stroke(
        knob_c,
        knob_r,
        Stroke::new(1.0_f32, with_alpha(rgba(0x000000, 0.12), a)),
    );
    paint_icon_screen_reader(
        painter,
        Pos2::new(card.left() + 32.0, row2_y),
        6.8,
        with_alpha(rgb(if enabled { 0xFFB95F } else { 0xC9C5BF }), a),
    );
    glass_text(
        painter,
        Pos2::new(card.left() + 52.0, row2_y),
        Align2::LEFT_CENTER,
        "Subsystem Screen Reader",
        font(12.5, Weight::Medium),
        rgb(0xE8E8EA),
        a,
    );
    glass_text(
        painter,
        Pos2::new(card.left() + 52.0, row2_y + 17.0),
        Align2::LEFT_CENTER,
        if enabled { "On" } else { "Off" },
        font(11.0, Weight::Regular),
        if enabled {
            rgb(0xFFB95F)
        } else {
            rgb(0x9A9691)
        },
        a,
    );
}

/// "WSA is not installed" page shown in Apps and Advanced Settings when WSA
/// is missing. Mirrors the intro's app mark + description, then shows a
/// not-installed card and an installer shortcut button in the Next slot.
fn paint_wsa_not_installed(
    painter: &egui::Painter,
    content: Rect,
    offset: Vec2,
    alpha: f32,
    icon: Option<egui::TextureId>,
    acc: Color32,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
    install_hover: bool,
) {
    let a = alpha.clamp(0.0, 1.0);
    let cx = content.center().x + offset.x;
    let t = content.top() + offset.y;

    // App mark: same artwork + treatment as the installer intro.
    let ir = Rect::from_center_size(Pos2::new(cx, t + 76.0), Vec2::new(66.0, 66.0));
    let icr = egui::CornerRadius::same(16);
    if let Some(id) = icon {
        painter.add(
            egui::epaint::RectShape::filled(ir, icr, Color32::from_white_alpha((a * 255.0).round() as u8))
                .with_texture(id, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))),
        );
    } else {
        paint_glass(painter, ir, icr, frost(ir), 0x0A84FF, 0.22, a, 0.0);
        glass_text(
            painter,
            ir.center(),
            Align2::CENTER_CENTER,
            "WSA",
            font(16.0, Weight::SemiBold),
            rgb(0xEDE6DD),
            a,
        );
    }
    grad_rect(
        painter,
        ir,
        icr,
        with_alpha(rgba(0xFFFFFF, 0.22), a),
        with_alpha(rgba(0xFFFFFF, 0.0), a),
    );
    painter.rect_stroke(
        ir,
        icr,
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.38), a)),
        egui::StrokeKind::Inside,
    );

    // Same title + description as the installer intro.
    glass_text(
        painter,
        Pos2::new(cx, t + 130.0),
        Align2::CENTER_CENTER,
        "WSA Next",
        font(23.0, Weight::SemiBold),
        rgb(0xEDE6DD),
        a,
    );
    glass_text(
        painter,
        Pos2::new(cx, t + 151.0),
        Align2::CENTER_CENTER,
        "This installer will set up Windows Subsystem for Android Next",
        font(12.0, Weight::Regular),
        rgb(0xFFFFFF),
        a,
    );
    glass_text(
        painter,
        Pos2::new(cx, t + 167.0),
        Align2::CENTER_CENTER,
        "with Android 17 and Google Play Store included.",
        font(12.0, Weight::Regular),
        rgb(0xFFFFFF),
        a,
    );

    // Not-installed card (same width as the bottom tab-switch pill).
    let card = Rect::from_min_size(
        Pos2::new(cx - 230.0, t + 180.0),
        Vec2::new(460.0, 158.0),
    );
    let cr = egui::CornerRadius::same(14);
    paint_glass(painter, card, cr, frost(card), 0x18181B, 0.42, a, 1.0);

    let badge = Pos2::new(card.center().x, card.top() + 27.0);
    painter.circle_filled(badge, 12.0, with_alpha(rgba(0xFFB95F, 0.16), a));
    painter.circle_stroke(
        badge,
        12.0,
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFB95F, 0.36), a)),
    );
    let badge_glyph = with_alpha(rgb(0xFFB95F), a);
    painter.line_segment(
        [badge + Vec2::new(0.0, -5.0), badge + Vec2::new(0.0, 1.4)],
        Stroke::new(1.7_f32, badge_glyph),
    );
    painter.circle_filled(badge + Vec2::new(0.0, 4.7), 1.1, badge_glyph);

    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 55.0),
        Align2::CENTER_CENTER,
        "WSA is not installed",
        font(16.5, Weight::SemiBold),
        rgb(0xEDE6DD),
        a,
    );
    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 82.0),
        Align2::CENTER_CENTER,
        "Windows Subsystem for Android is not installed on this device.",
        font(12.0, Weight::Regular),
        rgb(0x9A9691),
        a,
    );
    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 102.0),
        Align2::CENTER_CENTER,
        "These settings require a working WSA installation.",
        font(12.0, Weight::Regular),
        rgb(0x9A9691),
        a,
    );
    glass_text(
        painter,
        Pos2::new(card.center().x, card.top() + 130.0),
        Align2::CENTER_CENTER,
        "Please install WSA from the WSA Next Installer tab.",
        font(12.0, Weight::Medium),
        acc,
        a,
    );

    // Installer shortcut button in the same slot/style as the intro's Next.
    let pill = wsa_next_rect(content).translate(offset);
    paint_glass(
        painter,
        pill,
        egui::CornerRadius::same(16),
        frost(pill),
        0x1C1C1E,
        0.46,
        a,
        1.0,
    );
    let seg = Rect::from_min_size(
        Pos2::new(pill.left() + 4.0, pill.top() + 3.0),
        Vec2::new(112.0, 26.0),
    );
    paint_glass(
        painter,
        seg,
        egui::CornerRadius::same(13),
        frost(seg),
        0xFFB95F,
        if install_hover { 0.36 } else { 0.24 },
        a,
        0.0,
    );
    glass_text(
        painter,
        seg.center(),
        Align2::CENTER_CENTER,
        "Install WSA",
        font(11.5, Weight::SemiBold),
        if install_hover { rgb(0xFFF1DC) } else { rgb(0xFFD599) },
        a,
    );
}

/// About page: clone of the Checking System layout with the heading
/// changed to "About WSA Next".
fn paint_about(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    content: Rect,
    offset: Vec2,
    alpha: f32,
    icon: Option<egui::TextureId>,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
    link_icons: [Option<egui::TextureId>; 4],
) {
    paint_status_page(
        Some(ui),
        painter,
        content,
        offset,
        alpha,
        icon,
        frost,
        "About WSA Next",
        StatusBody::About(link_icons),
    );
}

/// macOS-style rounded app tile: soft drop shadow, vertical brand gradient,
/// top gloss and a fine inner rim. Shared by the About link icons.
fn paint_app_tile(
    painter: &egui::Painter,
    rect: Rect,
    cr: egui::CornerRadius,
    top: u32,
    bot: u32,
    a: f32,
) {
    painter.rect_filled(
        rect.translate(Vec2::new(0.0, 1.0)),
        cr,
        with_alpha(rgba(0x000000, 0.38), a),
    );
    grad_rect(
        painter,
        rect,
        cr,
        with_alpha(rgb(top), a),
        with_alpha(rgb(bot), a),
    );
    grad_rect(
        painter,
        rect,
        cr,
        with_alpha(rgba(0xFFFFFF, 0.24), a),
        with_alpha(rgba(0xFFFFFF, 0.0), a),
    );
    painter.rect_stroke(
        rect,
        cr,
        Stroke::new(0.8_f32, with_alpha(rgba(0xFFFFFF, 0.30), a)),
        egui::StrokeKind::Inside,
    );
}

/// Filled ellipse (convex polygon fan) for icon silhouettes.
fn fill_ellipse(painter: &egui::Painter, c: Pos2, rx: f32, ry: f32, color: Color32) {
    let mut pts = Vec::with_capacity(20);
    for i in 0..20 {
        let ang = i as f32 * std::f32::consts::TAU / 20.0;
        pts.push(Pos2::new(c.x + ang.cos() * rx, c.y + ang.sin() * ry));
    }
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Website: clean globe / internet glyph (circle + meridians + latitudes).
fn paint_icon_globe(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let rr = r * 0.84;
    painter.circle_stroke(c, rr, Stroke::new(1.25_f32, color));
    // Outer vertical meridian (ellipse outline).
    let rx = r * 0.38;
    let mut mer = Vec::with_capacity(25);
    for i in 0..=24 {
        let ang = i as f32 * std::f32::consts::TAU / 24.0;
        mer.push(Pos2::new(c.x + ang.cos() * rx, c.y + ang.sin() * rr));
    }
    painter.add(egui::Shape::line(mer, Stroke::new(1.0_f32, color)));
    // Equator + two latitude lines, clipped to the circle.
    let lw = Stroke::new(1.0_f32, color);
    painter.line_segment(
        [Pos2::new(c.x - rr, c.y), Pos2::new(c.x + rr, c.y)],
        lw,
    );
    for dy in [-r * 0.42, r * 0.42] {
        let half = (rr * rr - dy * dy).sqrt();
        painter.line_segment(
            [
                Pos2::new(c.x - half, c.y + dy),
                Pos2::new(c.x + half, c.y + dy),
            ],
            lw,
        );
    }
}

/// YouTube: macOS-style red gradient squircle with white play triangle.
fn paint_icon_youtube(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let a = color.a() as f32 / 255.0;
    let tile = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    paint_app_tile(
        painter,
        tile,
        egui::CornerRadius::same((r * 0.52).round() as u8),
        0xFF4B45,
        0xD90000,
        a,
    );
    let white = Color32::from_white_alpha((a * 255.0).round() as u8);
    let tri = vec![
        c + Vec2::new(-r * 0.34, -r * 0.44),
        c + Vec2::new(-r * 0.34, r * 0.44),
        c + Vec2::new(r * 0.48, 0.0),
    ];
    painter.add(egui::Shape::convex_polygon(tri, white, Stroke::NONE));
}

/// GitHub: macOS-style dark charcoal squircle with white octocat silhouette
/// (head, ears and shoulders).
fn paint_icon_github(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let a = color.a() as f32 / 255.0;
    let tile = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    paint_app_tile(
        painter,
        tile,
        egui::CornerRadius::same((r * 0.52).round() as u8),
        0x3B4048,
        0x14171B,
        a,
    );
    let white = Color32::from_white_alpha((a * 255.0).round() as u8);
    // Shoulders
    fill_ellipse(
        painter,
        c + Vec2::new(0.0, r * 0.54),
        r * 0.56,
        r * 0.34,
        white,
    );
    // Head
    let head = c + Vec2::new(0.0, -r * 0.12);
    painter.circle_filled(head, r * 0.46, white);
    // Ears
    for side in [-1.0_f32, 1.0_f32] {
        let ear = vec![
            Pos2::new(head.x + side * r * 0.48, head.y - r * 0.02),
            Pos2::new(head.x + side * r * 0.44, head.y - r * 0.66),
            Pos2::new(head.x + side * r * 0.08, head.y - r * 0.38),
        ];
        painter.add(egui::Shape::convex_polygon(ear, white, Stroke::NONE));
    }
}

/// Buy Me a Coffee: original yellow squircle with white cup, handle and steam.
fn paint_icon_coffee(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let a = color.a() as f32 / 255.0;
    let tile = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    paint_app_tile(
        painter,
        tile,
        egui::CornerRadius::same((r * 0.52).round() as u8),
        0xFFE65C,
        0xFFC400,
        a,
    );
    let white = Color32::from_white_alpha((a * 255.0).round() as u8);
    // Cup body (slightly tapered).
    let cup = vec![
        Pos2::new(c.x - r * 0.60, c.y - r * 0.12),
        Pos2::new(c.x + r * 0.32, c.y - r * 0.12),
        Pos2::new(c.x + r * 0.20, c.y + r * 0.70),
        Pos2::new(c.x - r * 0.48, c.y + r * 0.70),
    ];
    painter.add(egui::Shape::convex_polygon(cup, white, Stroke::NONE));
    // Handle
    let mut arc = Vec::with_capacity(9);
    for k in 0..=8 {
        let ang = -std::f32::consts::FRAC_PI_2
            + (k as f32 / 8.0) * std::f32::consts::PI;
        arc.push(Pos2::new(
            c.x + r * 0.24 + ang.cos() * r * 0.30,
            c.y + r * 0.22 + ang.sin() * r * 0.30,
        ));
    }
    painter.add(egui::Shape::line(arc, Stroke::new(1.35_f32, white)));
    // Three steam wisps
    for dx in [-r * 0.34, -r * 0.12, r * 0.10] {
        let pts = vec![
            Pos2::new(c.x + dx - 0.9, c.y - r * 0.38),
            Pos2::new(c.x + dx + 0.9, c.y - r * 0.58),
            Pos2::new(c.x + dx - 0.9, c.y - r * 0.78),
            Pos2::new(c.x + dx + 0.2, c.y - r * 0.94),
        ];
        painter.add(egui::Shape::line(pts, Stroke::new(0.95_f32, white)));
    }
}

/// Star Repo: macOS-style golden squircle with a white five-point star and a
/// soft drop shadow.
fn paint_icon_star(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let a = color.a() as f32 / 255.0;
    let tile = Rect::from_center_size(c, Vec2::splat(r * 2.0));
    paint_app_tile(
        painter,
        tile,
        egui::CornerRadius::same((r * 0.52).round() as u8),
        0xFFE066,
        0xF5A300,
        a,
    );
    let star_pts = |scale: f32, cy_off: f32| {
        let mut pts = Vec::with_capacity(10);
        for i in 0..10 {
            let ang = -std::f32::consts::FRAC_PI_2
                + i as f32 * std::f32::consts::PI / 5.0;
            let rad = if i % 2 == 0 {
                r * 0.66 * scale
            } else {
                r * 0.29 * scale
            };
            pts.push(Pos2::new(
                c.x + ang.cos() * rad,
                c.y + cy_off + ang.sin() * rad,
            ));
        }
        pts
    };
    let fill_star = |pts: &[Pos2], col: Color32| {
        let center = c + Vec2::new(0.0, r * 0.02);
        for i in 0..10 {
            painter.add(egui::Shape::convex_polygon(
                vec![center, pts[i], pts[(i + 1) % 10]],
                col,
                Stroke::NONE,
            ));
        }
    };
    let shadow = star_pts(1.0, r * 0.10);
    fill_star(&shadow, with_alpha(rgba(0x000000, 0.30), a));
    let white = Color32::from_white_alpha((a * 255.0).round() as u8);
    let star = star_pts(1.0, 0.0);
    fill_star(&star, white);
}

/// Centered "Made with <heart> by MR CYBER" footer, painted on every tab.
fn paint_made_with_footer(painter: &egui::Painter, cx: f32, cy: f32, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    let left = painter.layout_no_wrap(
        "Made with".to_owned(),
        font(11.5, Weight::Regular),
        rgb(0x9A9691),
    );
    let right = painter.layout_no_wrap(
        "by MR CYBER".to_owned(),
        font(11.5, Weight::SemiBold),
        rgb(0xE8E8EA),
    );
    let heart_w = 13.0_f32;
    let gap = 6.0_f32;
    let total_w = left.size().x + gap + heart_w + gap + right.size().x;
    let x0 = cx - total_w * 0.5;
    let ty = cy - left.size().y * 0.5;
    let shadow = with_alpha(rgba(0x000000, 0.55), a);
    painter.galley_with_override_text_color(Pos2::new(x0, ty + 1.0), left.clone(), shadow);
    painter.galley_with_override_text_color(
        Pos2::new(x0, ty),
        left.clone(),
        with_alpha(rgb(0x9A9691), a),
    );
    let rx = x0 + left.size().x + gap + heart_w + gap;
    painter.galley_with_override_text_color(Pos2::new(rx, ty + 1.0), right.clone(), shadow);
    painter.galley_with_override_text_color(
        Pos2::new(rx, ty),
        right.clone(),
        with_alpha(rgb(0xE8E8EA), a),
    );

    // Red heart icon between "Made with" and "by MR CYBER".
    let hc = Pos2::new(x0 + left.size().x + gap + heart_w * 0.5, cy - 0.2);
    let heart_col = with_alpha(rgb(0xFF453A), a);
    let heart_shadow = with_alpha(rgba(0x000000, 0.35), a);
    let heart_r = 3.1_f32;
    for (col, dy) in [(heart_shadow, 1.0_f32), (heart_col, 0.0_f32)] {
        let c = hc + Vec2::new(0.0, dy);
        painter.circle_filled(c + Vec2::new(-3.0, -1.3), heart_r, col);
        painter.circle_filled(c + Vec2::new(3.0, -1.3), heart_r, col);
        painter.add(egui::Shape::convex_polygon(
            vec![
                c + Vec2::new(-5.95, 0.0),
                c + Vec2::new(5.95, 0.0),
                c + Vec2::new(0.0, 6.1),
            ],
            col,
            Stroke::NONE,
        ));
    }
}

/// Tiny glowing four-point sparkle used as a decorative glyph.
fn paint_sparkle(painter: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    let w = (r * 0.24).max(0.5);
    let vert = vec![
        c + Vec2::new(0.0, -r),
        c + Vec2::new(w, 0.0),
        c + Vec2::new(0.0, r),
        c + Vec2::new(-w, 0.0),
    ];
    let horiz = vec![
        c + Vec2::new(-r, 0.0),
        c + Vec2::new(0.0, -w),
        c + Vec2::new(r, 0.0),
        c + Vec2::new(0.0, w),
    ];
    painter.add(egui::Shape::convex_polygon(vert, color, Stroke::NONE));
    painter.add(egui::Shape::convex_polygon(horiz, color, Stroke::NONE));
}

/// Small folder glyph for the Files row.
fn paint_icon_folder(painter: &egui::Painter, c: Pos2, s: f32, color: Color32) {
    let body = Rect::from_min_max(
        Pos2::new(c.x - s, c.y - s * 0.55),
        Pos2::new(c.x + s, c.y + s * 0.82),
    );
    painter.rect_stroke(
        body,
        egui::CornerRadius::same(2),
        Stroke::new(1.25_f32, color),
        egui::StrokeKind::Inside,
    );
    painter.line_segment(
        [Pos2::new(c.x - s, c.y - s * 0.12), Pos2::new(c.x + s, c.y - s * 0.12)],
        Stroke::new(1.0_f32, color),
    );
    painter.line_segment(
        [
            Pos2::new(c.x - s, c.y - s * 0.55),
            Pos2::new(c.x - s * 0.32, c.y - s * 0.55),
        ],
        Stroke::new(1.6_f32, color),
    );
}

/// Small speaker-with-waves glyph for the Subsystem Screen Reader row.
fn paint_icon_screen_reader(painter: &egui::Painter, c: Pos2, s: f32, color: Color32) {
    let box_r = Rect::from_min_max(
        Pos2::new(c.x - s * 0.95, c.y - s * 0.34),
        Pos2::new(c.x - s * 0.35, c.y + s * 0.34),
    );
    painter.rect_filled(box_r, egui::CornerRadius::ZERO, color);
    let cone = vec![
        Pos2::new(c.x - s * 0.35, c.y - s * 0.34),
        Pos2::new(c.x + s * 0.08, c.y - s * 0.82),
        Pos2::new(c.x + s * 0.08, c.y + s * 0.82),
        Pos2::new(c.x - s * 0.35, c.y + s * 0.34),
    ];
    painter.add(egui::Shape::convex_polygon(cone, color, Stroke::NONE));
    let stroke = Stroke::new(1.2_f32, color);
    let cx = c.x + s * 0.18;
    for r in [0.42_f32, 0.80_f32] {
        let rad = s * r;
        let mut pts = Vec::with_capacity(7);
        for i in 0..=6 {
            let ang = -0.8 + 1.6 * i as f32 / 6.0;
            pts.push(Pos2::new(cx + rad * ang.cos(), c.y + rad * ang.sin()));
        }
        painter.add(egui::Shape::line(pts, stroke));
    }
}

/// Requirements card on the intro step (zero-offset geometry; callers add
/// the tab-switch `offset`).
fn wsa_card_rect(content: Rect, offset: Vec2) -> Rect {
    Rect::from_min_size(
        Pos2::new(content.center().x - 230.0 + offset.x, content.top() + 180.0 + offset.y),
        Vec2::new(460.0, 170.0),
    )
}

/// Rect of the intro step's Next card — a compact glassic tab-pill card
/// sitting just above the bottom tab-switch pill, right-aligned with the
/// 460 px requirements card + bottom tab pill (both end at center + 230).
fn wsa_next_rect(content: Rect) -> Rect {
    Rect::from_min_size(
        Pos2::new(content.center().x + 230.0 - 120.0, content.bottom() - 84.0),
        Vec2::new(120.0, 32.0),
    )
}

/// Content painted inside the body card of `paint_status_page`.
enum StatusBody<'a> {
    /// Plain placeholder body (step 3 "Install WSA" for now).
    Empty,
    /// About page description + external link pill.
    About([Option<egui::TextureId>; 4]),
    /// Step 1 System Check: Windows, BIOS, features, WSA status.
    SystemScan {
        result: Option<&'a syscheck::ScanResult>,
        progress: Option<&'a syscheck::ScanProgress>,
        checking: bool,
        time: f32,
    },
    /// Step 2 Setup Your PC: the 6-step virtualization bypass.
    SetupPc {
        result: Option<&'a syscheck::CheckResult>,
        progress: Option<&'a syscheck::CheckProgress>,
        checking: bool,
        time: f32,
    },
    /// Step 3 Install WSA / WSA Next Update: manifest file checker + actions.
    FileSync {
        state: &'a filesync::State,
        mode: filesync::ViewMode,
        action: &'a mut filesync::UiAction,
        time: f32,
    },
}

/// Draw one status row list inside the body card (shared by System Check and
/// Setup Your PC). Each item is (label, value, colour, busy pulse).
fn paint_status_rows(
    painter: &egui::Painter,
    body_card: Rect,
    a: f32,
    time: f32,
    items: &[(&str, &str, Color32, bool)],
) {
    let row_h = 27.0_f32;
    let count = items.len() as f32;
    let top = body_card.top() + ((body_card.height() - row_h * count) * 0.5).max(8.0);
    let left_x = body_card.left() + 16.0;
    let right_x = body_card.right() - 16.0;
    for (row_i, (label, value, col, busy)) in items.iter().enumerate() {
        let cy = top + row_h * row_i as f32 + row_h * 0.5;
        if row_i > 0 {
            let ly = top + row_h * row_i as f32;
            painter.line_segment(
                [Pos2::new(left_x, ly), Pos2::new(right_x, ly)],
                Stroke::new(0.6_f32, with_alpha(rgba(0xFFFFFF, 0.07), a)),
            );
        }
        glass_text(
            painter,
            Pos2::new(left_x, cy),
            Align2::LEFT_CENTER,
            label,
            font(11.0, Weight::Medium),
            rgb(0xEDE6DD),
            a,
        );
        let vw = painter
            .layout_no_wrap(
                (*value).to_owned(),
                font(10.5, Weight::SemiBold),
                *col,
            )
            .size()
            .x;
        let pulse = if *busy {
            (0.55 + 0.45 * ((time * 4.5 + row_i as f32 * 0.5).sin() * 0.5 + 0.5)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let dot_c = Pos2::new(right_x - vw - 9.0, cy);
        painter.circle_filled(dot_c, 2.8, with_alpha(*col, a * pulse));
        if *busy {
            painter.circle_stroke(
                dot_c,
                4.5,
                Stroke::new(0.9_f32, with_alpha(*col, a * 0.35 * pulse)),
            );
        }
        glass_text(
            painter,
            Pos2::new(right_x, cy),
            Align2::RIGHT_CENTER,
            value,
            font(10.5, Weight::SemiBold),
            *col,
            a,
        );
    }
}

/// Body of the Install WSA / WSA Next Update pages: online summary, overall
/// download/update pill, scrollable manifest file list with per-file buttons.
fn paint_file_sync_body(
    mut ui: Option<&mut egui::Ui>,
    painter: &egui::Painter,
    body_card: Rect,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
    a: f32,
    time: f32,
    state: &filesync::State,
    mode: filesync::ViewMode,
    action: &mut filesync::UiAction,
) {
    use filesync::EntryStatus;
    let a = a.clamp(0.0, 1.0);
    let green = rgb(0x7EE2A8);
    let amber = rgb(0xFFB95F);
    let honey = rgb(0xFFD599);
    let muted = rgb(0x9A9691);
    let coral = rgb(0xFF6B62);
    let white = rgb(0xEDE6DD);

    let checking = state.phase == filesync::Phase::Checking || state.phase == filesync::Phase::Idle;
    let syncing = state.phase == filesync::Phase::Syncing;
    let offline = state.online == Some(false);
    let actionable = state.missing_count + state.update_count;

    let overall_label: String = if checking {
        "Checking...".to_string()
    } else if syncing {
        format!("Updating {}%", (state.overall_progress * 100.0).round() as i32)
    } else if offline {
        "Offline".to_string()
    } else if state.entries.is_empty() {
        "Check Again".to_string()
    } else if state.update_count > 0 {
        "Update all files".to_string()
    } else if state.missing_count > 0 {
        "Download all missing files".to_string()
    } else if mode == filesync::ViewMode::Update {
        "Up to date".to_string()
    } else {
        "All files installed".to_string()
    };
    let can_act = !checking && !syncing && !offline && actionable > 0;
    let can_recheck = !checking && !syncing && !offline && state.entries.is_empty();
    let btn_enabled = can_act || can_recheck;

    let summary_y = body_card.top() + 23.0;
    let btn_h = 24.0_f32;
    let btn_label_col = if btn_enabled { rgb(0x1C1C1E) } else { rgb(0xC9C5BF) };
    let label_w = painter
        .layout_no_wrap(
            overall_label.clone(),
            font(10.0, Weight::SemiBold),
            btn_label_col,
        )
        .size()
        .x;
    let btn_w = (label_w + 26.0).max(72.0);
    let btn_rect = Rect::from_min_size(
        Pos2::new(body_card.right() - 12.0 - btn_w, summary_y - btn_h * 0.5),
        Vec2::new(btn_w, btn_h),
    );
    let mut overall_hover = false;
    let mut overall_clicked = false;
    if let Some(ui) = ui.as_deref_mut() {
        let resp = ui.interact(btn_rect, ui.id().with("fs-overall-btn"), Sense::click());
        overall_hover = resp.hovered() && btn_enabled;
        if overall_hover {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            overall_clicked = true;
        }
    }
    if btn_enabled {
        paint_glass(
            painter,
            btn_rect,
            egui::CornerRadius::same(12),
            frost(btn_rect),
            0xFFB95F,
            if overall_hover { 0.98 } else { 0.86 },
            a,
            0.0,
        );
    } else {
        paint_glass(
            painter,
            btn_rect,
            egui::CornerRadius::same(12),
            frost(btn_rect),
            0x2A2A2E,
            0.56,
            a,
            0.0,
        );
    }
    glass_text(
        painter,
        btn_rect.center(),
        Align2::CENTER_CENTER,
        &overall_label,
        font(10.0, Weight::SemiBold),
        btn_label_col,
        a,
    );
    if overall_clicked {
        if can_act {
            action.start_all = true;
        } else if can_recheck {
            action.recheck = true;
        }
    }

    let summary_text: String = if checking {
        let dots = match ((time * 2.5) as usize) % 4 {
            0 => "",
            1 => ".",
            2 => "..",
            _ => "...",
        };
        format!("Checking files{}", dots)
    } else if syncing {
        format!(
            "Downloading and verifying · {}%",
            (state.overall_progress * 100.0).round() as i32
        )
    } else if offline {
        format!("Offline · {} files cached", state.entries.len())
    } else if !state.entries.is_empty() {
        format!(
            "{} installed · {} missing · {} updates",
            state.installed_count, state.missing_count, state.update_count
        )
    } else if state.error.is_some() {
        "Unable to check files".to_string()
    } else {
        "Ready".to_string()
    };
    let summary_col = if checking || syncing {
        honey
    } else if offline {
        coral
    } else {
        white
    };
    let summary_left = body_card.left() + 12.0;
    let summary_right = (btn_rect.left() - 10.0).max(summary_left + 20.0);
    let summary_clip = Rect::from_min_max(
        Pos2::new(summary_left, summary_y - 10.0),
        Pos2::new(summary_right, summary_y + 10.0),
    );
    let sp = painter.with_clip_rect(summary_clip);
    glass_text(
        &sp,
        Pos2::new(summary_left, summary_y),
        Align2::LEFT_CENTER,
        &summary_text,
        font(10.0, Weight::Medium),
        summary_col,
        a,
    );

    let list_top = body_card.top() + 40.0;
    let list_rect = Rect::from_min_max(
        Pos2::new(body_card.left() + 8.0, list_top),
        Pos2::new(body_card.right() - 8.0, body_card.bottom() - 8.0),
    );
    painter.line_segment(
        [
            Pos2::new(body_card.left() + 8.0, list_top),
            Pos2::new(body_card.right() - 8.0, list_top),
        ],
        Stroke::new(0.6_f32, with_alpha(rgba(0xFFFFFF, 0.08), a)),
    );
    if checking {
        let base = match mode {
            filesync::ViewMode::Install => "Checking files from manifest",
            filesync::ViewMode::Update => "Checking Update",
        };
        let dots = match ((time * 2.5) as usize) % 4 {
            0 => "",
            1 => ".",
            2 => "..",
            _ => "...",
        };
        glass_text(
            painter,
            list_rect.center(),
            Align2::CENTER_CENTER,
            &format!("{}{}", base.trim_end_matches('.'), dots),
            font(11.0, Weight::Medium),
            honey,
            a,
        );
        return;
    }

    let mut visible: Vec<usize> = Vec::new();
    match mode {
        filesync::ViewMode::Install => {
            for i in 0..state.entries.len() {
                visible.push(i);
            }
        }
        filesync::ViewMode::Update => {
            for (i, e) in state.entries.iter().enumerate() {
                let rp = state.row_progress.get(i);
                let busy_or_failed = rp.is_some_and(|r| r.active || r.error.is_some());
                if e.status != EntryStatus::Installed || busy_or_failed {
                    visible.push(i);
                }
            }
        }
    }
    if visible.is_empty() {
        let (msg, col) = if state.entries.is_empty() {
            (
                state
                    .error
                    .as_deref()
                    .unwrap_or("No files found in manifest"),
                coral,
            )
        } else if mode == filesync::ViewMode::Update {
            ("All files are up to date", green)
        } else {
            ("All files are installed", green)
        };
        glass_text(
            painter,
            list_rect.center(),
            Align2::CENTER_CENTER,
            msg,
            font(10.5, Weight::Medium),
            col,
            a,
        );
        action.list_max = Some(0.0);
        return;
    }

    let row_h = 27.0_f32;
    let content_h = visible.len() as f32 * row_h;
    let max_scroll = (content_h - list_rect.height()).max(0.0);
    action.list_max = Some(max_scroll);
    let scroll = state.list_scroll.clamp(0.0, max_scroll);
    if let Some(ui) = ui.as_deref_mut() {
        let hover_resp = ui.interact(list_rect, ui.id().with("fs-list-area"), Sense::hover());
        if hover_resp.hovered() {
            let dy = ui.ctx().input(|i| i.smooth_scroll_delta.y);
            if dy.abs() > 0.0 {
                action.scroll_delta -= dy;
            }
        }
    }

    let lp = painter.with_clip_rect(list_rect);
    let right = list_rect.right() - 10.0;
    for (vis_i, &idx) in visible.iter().enumerate() {
        let row_top = list_rect.top() + vis_i as f32 * row_h - scroll;
        if row_top + row_h < list_rect.top() - 1.0 || row_top > list_rect.bottom() + 1.0 {
            continue;
        }
        let row_rect = Rect::from_min_max(
            Pos2::new(list_rect.left(), row_top),
            Pos2::new(list_rect.right(), row_top + row_h),
        );
        let cy = row_rect.center().y;
        if vis_i > 0 {
            lp.line_segment(
                [
                    Pos2::new(row_rect.left(), row_top),
                    Pos2::new(right, row_top),
                ],
                Stroke::new(0.6_f32, with_alpha(rgba(0xFFFFFF, 0.07), a)),
            );
        }
        let Some(entry) = state.entries.get(idx) else {
            continue;
        };
        let prog = state.row_progress.get(idx);
        let active = prog.is_some_and(|p| p.active);
        let failed = prog.and_then(|p| p.error.as_ref());
        let status_col = match entry.status {
            EntryStatus::Installed => green,
            EntryStatus::Missing => muted,
            EntryStatus::Update => honey,
        };
        lp.circle_filled(
            Pos2::new(row_rect.left() + 8.0, cy),
            2.7,
            with_alpha(status_col, a),
        );
        let right_area_w = 96.0_f32;
        let text_clip = Rect::from_min_max(
            Pos2::new(row_rect.left() + 17.0, row_rect.top()),
            Pos2::new(
                (row_rect.right() - right_area_w).max(row_rect.left() + 40.0),
                row_rect.bottom(),
            ),
        );
        let tp = lp.with_clip_rect(text_clip);
        glass_text(
            &tp,
            Pos2::new(text_clip.left(), cy),
            Align2::LEFT_CENTER,
            &entry.display_path,
            font(10.0, Weight::Medium),
            if entry.status == EntryStatus::Installed {
                rgb(0xC9C5BF)
            } else {
                rgb(0xFFFFFF)
            },
            a,
        );

        if let Some(p) = prog {
            if p.active {
                let label = if p.label.is_empty() {
                    "Working..."
                } else {
                    p.label.as_str()
                };
                glass_text(
                    &lp,
                    Pos2::new(right, cy - 2.0),
                    Align2::RIGHT_CENTER,
                    label,
                    font(9.5, Weight::SemiBold),
                    honey,
                    a,
                );
                let lw = painter
                    .layout_no_wrap(label.to_string(), font(9.5, Weight::SemiBold), honey)
                    .size()
                    .x;
                let bar_w = lw.clamp(54.0, 90.0);
                let bar = Rect::from_min_size(
                    Pos2::new(right - bar_w, row_rect.bottom() - 5.5),
                    Vec2::new(bar_w, 2.5),
                );
                lp.rect_filled(
                    bar,
                    egui::CornerRadius::same(1),
                    with_alpha(rgba(0xFFFFFF, 0.10), a),
                );
                let fill = Rect::from_min_size(
                    bar.min,
                    Vec2::new(bar_w * p.fraction.clamp(0.0, 1.0), bar.height()),
                );
                lp.rect_filled(fill, egui::CornerRadius::same(1), with_alpha(amber, a));
                continue;
            }
        }

        if failed.is_none() && entry.status == EntryStatus::Installed {
            let label = "Installed";
            let lw = painter
                .layout_no_wrap(label.to_string(), font(9.5, Weight::SemiBold), green)
                .size()
                .x;
            glass_text(
                &lp,
                Pos2::new(right, cy),
                Align2::RIGHT_CENTER,
                label,
                font(9.5, Weight::SemiBold),
                green,
                a,
            );
            let cx = right - lw - 9.0;
            let st = Stroke::new(1.4_f32, with_alpha(green, a));
            lp.line_segment(
                [Pos2::new(cx - 3.0, cy + 0.2), Pos2::new(cx - 0.8, cy + 2.4)],
                st,
            );
            lp.line_segment(
                [Pos2::new(cx - 0.8, cy + 2.4), Pos2::new(cx + 3.2, cy - 2.6)],
                st,
            );
            continue;
        }

        let btn_label = if failed.is_some() {
            "Retry"
        } else if entry.status == EntryStatus::Missing {
            "Download"
        } else {
            "Update"
        };
        let btn_accent = if failed.is_some() {
            coral
        } else if entry.status == EntryStatus::Missing {
            rgb(0xFFD599)
        } else {
            amber
        };
        let btn_u32: u32 = if failed.is_some() { 0xFF6B62 } else { 0xFFB95F };
        let blw = painter
            .layout_no_wrap(btn_label.to_string(), font(9.5, Weight::SemiBold), btn_accent)
            .size()
            .x;
        let bw = (blw + 18.0).max(58.0);
        let bh = 20.0_f32;
        let btn = Rect::from_min_size(
            Pos2::new(right - bw, cy - bh * 0.5),
            Vec2::new(bw, bh),
        );
        let enabled = state.phase == filesync::Phase::Ready && !offline;
        let mut hover = false;
        let mut clicked = false;
        if let Some(ui) = ui.as_deref_mut() {
            let resp = ui.interact(btn, ui.id().with(("fs-row-btn", idx)), Sense::click());
            hover = resp.hovered() && enabled;
            if hover {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() && enabled {
                clicked = true;
            }
        }
        let btn_a = if enabled { a } else { a * 0.45 };
        paint_glass(
            painter,
            btn,
            egui::CornerRadius::same(7),
            frost(btn),
            btn_u32,
            if hover { 0.30 } else { 0.16 },
            btn_a,
            0.0,
        );
        painter.rect_stroke(
            btn,
            egui::CornerRadius::same(7),
            Stroke::new(
                0.8_f32,
                with_alpha(rgba(btn_u32, if hover { 0.75 } else { 0.42 }), btn_a),
            ),
            egui::StrokeKind::Inside,
        );
        glass_text(
            &lp,
            btn.center(),
            Align2::CENTER_CENTER,
            btn_label,
            font(9.5, Weight::SemiBold),
            btn_accent,
            btn_a,
        );
        if clicked {
            action.start_single = Some(idx);
        }
    }

    if max_scroll > 0.0 {
        let track = Rect::from_min_max(
            Pos2::new(list_rect.right() - 3.0, list_rect.top() + 2.0),
            Pos2::new(list_rect.right(), list_rect.bottom() - 2.0),
        );
        lp.rect_filled(
            track,
            egui::CornerRadius::same(1),
            with_alpha(rgba(0xFFFFFF, 0.06), a),
        );
        let view_h = list_rect.height().max(1.0);
        let thumb_h = (view_h * view_h / content_h.max(1.0)).clamp(18.0, view_h - 4.0);
        let travel = (view_h - 4.0 - thumb_h).max(0.0);
        let frac = (scroll / max_scroll).clamp(0.0, 1.0);
        let thumb = Rect::from_min_size(
            Pos2::new(track.left(), track.top() + travel * frac),
            Vec2::new(track.width(), thumb_h),
        );
        lp.rect_filled(
            thumb,
            egui::CornerRadius::same(1),
            with_alpha(rgba(0xFFFFFF, 0.28), a),
        );
    }
}

/// Compact glass CTA pill shared by the intro's Next button and the bypass
/// page's Next / Checking... button.
fn paint_cta_pill(
    painter: &egui::Painter,
    content: Rect,
    offset: Vec2,
    alpha: f32,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
    label: &str,
    hover: bool,
    enabled: bool,
) {
    let a = alpha.clamp(0.0, 1.0);
    let pill = wsa_next_rect(content).translate(offset);
    paint_glass(
        painter,
        pill,
        egui::CornerRadius::same(16),
        frost(pill),
        0x1C1C1E,
        0.46,
        a,
        1.0,
    );
    let seg = Rect::from_min_size(
        Pos2::new(pill.left() + 4.0, pill.top() + 3.0),
        Vec2::new(112.0, 26.0),
    );
    let (body, body_a) = if enabled {
        (0xFFB95F, if hover { 0.36 } else { 0.24 })
    } else {
        (0x3A3A3C, 0.42)
    };
    paint_glass(
        painter,
        seg,
        egui::CornerRadius::same(13),
        frost(seg),
        body,
        body_a,
        a,
        0.0,
    );
    let text_col = if !enabled {
        rgb(0x9A9691)
    } else if hover {
        rgb(0xFFF1DC)
    } else {
        rgb(0xFFD599)
    };
    glass_text(
        painter,
        seg.center(),
        Align2::CENTER_CENTER,
        label,
        font(11.5, Weight::SemiBold),
        text_col,
        a,
    );
}

/// Shared "Checking System" / "About WSA Next" page: left-aligned logo
/// (aligned with the card's left border), title + description to its right
/// with decorative sparkles, and a tall glass card with a heading bar and
/// empty placeholder body.
fn paint_status_page(
    mut ui: Option<&mut egui::Ui>,
    painter: &egui::Painter,
    content: Rect,
    offset: Vec2,
    alpha: f32,
    icon: Option<egui::TextureId>,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
    head_title: &str,
    body: StatusBody<'_>,
) {
    let a = alpha.clamp(0.0, 1.0);
    let t = content.top() + offset.y;
    let card_left = content.center().x - 230.0 + offset.x;
    let card_right = content.center().x + 230.0 + offset.x;

    // App mark at the left, aligned with the card's left border.
    let ir = Rect::from_min_size(Pos2::new(card_left, t + 17.0), Vec2::new(54.0, 54.0));
    let icr = egui::CornerRadius::same(14);
    if let Some(id) = icon {
        painter.add(
            egui::epaint::RectShape::filled(
                ir,
                icr,
                Color32::from_white_alpha((a * 255.0).round() as u8),
            )
            .with_texture(id, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))),
        );
    } else {
        paint_glass(painter, ir, icr, frost(ir), 0x0A84FF, 0.22, a, 0.0);
        glass_text(
            painter,
            ir.center(),
            Align2::CENTER_CENTER,
            "WSA",
            font(13.0, Weight::SemiBold),
            rgb(0xEDE6DD),
            a,
        );
    }
    grad_rect(
        painter,
        ir,
        icr,
        with_alpha(rgba(0xFFFFFF, 0.22), a),
        with_alpha(rgba(0xFFFFFF, 0.0), a),
    );
    painter.rect_stroke(
        ir,
        icr,
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.38), a)),
        egui::StrokeKind::Inside,
    );

    // Title + two-line description to the right of the logo.
    let tx = ir.right() + 14.0;
    let title_y = ir.top() + 14.0;
    glass_text(
        painter,
        Pos2::new(tx, title_y),
        Align2::LEFT_CENTER,
        "WSA Next",
        font(19.0, Weight::SemiBold),
        rgb(0xEDE6DD),
        a,
    );
    // Decorative sparkles filling the empty space to the right of the title.
    let title_w = painter
        .layout_no_wrap(
            "WSA Next".to_owned(),
            font(19.0, Weight::SemiBold),
            rgb(0xEDE6DD),
        )
        .size()
        .x;
    let sx0 = tx + title_w + 14.0;
    let deco = with_alpha(rgb(0xFFB95F), a);
    let deco_soft = with_alpha(rgb(0xFFE3BD), a * 0.75);
    paint_sparkle(painter, Pos2::new(sx0 + 1.0, title_y), 4.2, deco);
    paint_sparkle(painter, Pos2::new(sx0 + 15.0, title_y - 4.0), 2.6, deco_soft);
    paint_sparkle(painter, Pos2::new(sx0 + 26.0, title_y + 2.5), 1.8, deco);
    paint_sparkle(painter, Pos2::new(sx0 + 38.0, title_y - 1.5), 1.4, deco_soft);
    glass_text(
        painter,
        Pos2::new(tx, ir.top() + 35.0),
        Align2::LEFT_CENTER,
        "This installer will set up Windows Subsystem for Android Next",
        font(10.5, Weight::Regular),
        rgb(0xFFFFFF),
        a,
    );
    glass_text(
        painter,
        Pos2::new(tx, ir.top() + 49.0),
        Align2::LEFT_CENTER,
        "with Android 17 and Google Play Store included.",
        font(10.5, Weight::Regular),
        rgb(0xFFFFFF),
        a,
    );

    // Tall glass card: grown upward into the header gap and downward into
    // half of the space above the global footer.
    let card_bottom = match &body {
        StatusBody::About(_) => t + 362.0,
        _ => t + 350.0,
    };
    let card = Rect::from_min_max(
        Pos2::new(card_left, t + 85.0),
        Pos2::new(card_right, card_bottom),
    );
    let ccr = egui::CornerRadius::same(14);
    paint_glass(painter, card, ccr, frost(card), 0x18181B, 0.42, a, 1.0);

    // Heading bar spanning the full inner width of the card, with sparkles.
    let head_pill = Rect::from_min_max(
        Pos2::new(card.left() + 12.0, card.top() + 13.0),
        Pos2::new(card.right() - 12.0, card.top() + 41.0),
    );
    paint_glass(
        painter,
        head_pill,
        egui::CornerRadius::same(12),
        frost(head_pill),
        0x1C1C1E,
        0.46,
        a,
        0.0,
    );
    glass_text(
        painter,
        head_pill.center(),
        Align2::CENTER_CENTER,
        head_title,
        font(11.5, Weight::SemiBold),
        rgb(0xFFFFFF),
        a,
    );
    let tw = painter
        .layout_no_wrap(
            head_title.to_owned(),
            font(11.5, Weight::SemiBold),
            rgb(0xFFFFFF),
        )
        .size()
        .x;
    let star_col = with_alpha(rgb(0xFFB95F), a);
    let hc = head_pill.center();
    for side in [-1.0_f32, 1.0_f32] {
        paint_sparkle(
            painter,
            Pos2::new(hc.x + side * (tw * 0.5 + 19.0), hc.y),
            4.6,
            star_col,
        );
        paint_sparkle(
            painter,
            Pos2::new(hc.x + side * (tw * 0.5 + 36.0), hc.y - 3.5),
            2.5,
            star_col,
        );
        paint_sparkle(
            painter,
            Pos2::new(hc.x + side * (tw * 0.5 + 49.0), hc.y + 4.0),
            1.7,
            star_col,
        );
    }

    // Body card: empty placeholder on Install WSA; on About it holds a short
    // description plus a segmented pill of external links.
    let body_card = Rect::from_min_max(
        Pos2::new(card.left() + 12.0, card.top() + 47.0),
        Pos2::new(card.right() - 12.0, card.bottom() - 8.0),
    );
    paint_glass(
        painter,
        body_card,
        egui::CornerRadius::same(10),
        frost(body_card),
        0x1C1C1E,
        0.34,
        a,
        0.0,
    );
    match body {
        StatusBody::Empty => {}
        StatusBody::About(link_icons) => {
        const ABOUT_DESC: &str = "WSA Next is a free, source-available Android 17 (LineageOS) experience that runs alongside Windows 10 and 11 on the same device, feeling native on a PC while adapting to tablet and phone-sized window modes. It brings Google Play Store, root access, key mapping, and WebDAV drive mounting together with system repair and management tools, and is built to grow with deeper Windows integration and more capabilities over time, by AT Tech Zone (MR CYBER).";
        let wrap_w = body_card.width() - 32.0;
        let g = painter.layout(
            ABOUT_DESC.to_owned(),
            font(12.5, Weight::Regular),
            with_alpha(rgb(0xFFFFFF), a),
            wrap_w,
        );
        let pad = 4.0_f32;
        let pill_h = 46.0_f32;
        let top = body_card.top() + 16.0;
        let pill_top = body_card.bottom() - 14.0 - pill_h;
        let dpos = Pos2::new(body_card.left() + 16.0, top);
        painter.galley_with_override_text_color(
            dpos + Vec2::new(0.0, 1.0),
            g.clone(),
            with_alpha(rgba(0x000000, 0.55), a),
        );
        painter.galley_with_override_text_color(
            dpos,
            g,
            with_alpha(rgb(0xFFFFFF), a),
        );

        // Segmented link pill (same visual language as the bottom tab pill).
        let pill = Rect::from_min_size(
            Pos2::new(body_card.left() + 12.0, pill_top),
            Vec2::new(body_card.width() - 24.0, pill_h),
        );
        paint_glass(
            painter,
            pill,
            egui::CornerRadius::same(15),
            frost(pill),
            0x1C1C1E,
            0.46,
            a,
            0.0,
        );
        let links: [(&str, &str, u32); 4] = [
            ("YouTube", "https://www.youtube.com/@AT_Tech_Zone", 0xFF3B30),
            ("GitHub", "https://github.com/WSA-Next/wsa-next", 0xE8E8EA),
            ("Get a Coffee", "https://buymeacoffee.com/mrcyberdev", 0xFFB95F),
            (
                "Website",
                "https://wsa-installer-website.vercel.app/",
                0x0A84FF,
            ),
        ];
        let seg_w = (pill.width() - pad * 2.0) / 4.0;
        let seg_h = pill.height() - pad * 2.0;
        let mut hovered = [false; 4];
        let mut clicked: Option<usize> = None;
        if let Some(ui) = ui.as_deref_mut() {
            for i in 0..4 {
                let seg = Rect::from_min_size(
                    Pos2::new(pill.left() + pad + seg_w * i as f32, pill.top() + pad),
                    Vec2::new(seg_w, seg_h),
                );
                let resp = ui.interact(
                    seg,
                    ui.id().with(("about-link", i)),
                    Sense::click(),
                );
                hovered[i] = resp.hovered();
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    clicked = Some(i);
                }
            }
        }
        for (i, (label, _url, accent)) in links.iter().enumerate() {
            let seg = Rect::from_min_size(
                Pos2::new(pill.left() + pad + seg_w * i as f32, pill.top() + pad),
                Vec2::new(seg_w, seg_h),
            );
            if hovered[i] {
                paint_glass(
                    painter,
                    seg,
                    egui::CornerRadius::same(11),
                    frost(seg),
                    *accent,
                    0.26,
                    a,
                    0.0,
                );
            }
            let icon_r = 7.0_f32;
            let tw = painter
                .layout_no_wrap(
                    (*label).to_owned(),
                    font(10.0, Weight::SemiBold),
                    with_alpha(rgb(0xFFFFFF), a),
                )
                .size()
                .x;
            let gap_i = 5.0_f32;
            let total = icon_r * 2.0 + gap_i + tw;
            let ic = Pos2::new(seg.center().x - total * 0.5 + icon_r, seg.center().y);
            let accent_col = with_alpha(rgb(*accent), a);
            if i == 3 {
                paint_icon_globe(
                    painter,
                    ic,
                    icon_r,
                    with_alpha(rgb(0xDCEBFF), a),
                );
            } else if let Some(tex) = link_icons[i] {
                let dst = if i == 1 {
                    // Black GitHub mark sits on a light macOS-style tile.
                    let tile = Rect::from_center_size(ic, Vec2::splat(icon_r * 2.0 + 2.0));
                    paint_app_tile(
                        painter,
                        tile,
                        egui::CornerRadius::same(4),
                        0xFFFFFF,
                        0xE6E6EA,
                        a,
                    );
                    Rect::from_center_size(ic, Vec2::splat(icon_r * 2.0 - 1.0))
                } else {
                    Rect::from_center_size(ic, Vec2::splat(icon_r * 2.0 + 1.0))
                };
                painter.image(
                    tex,
                    dst,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::from_white_alpha((a * 255.0).round() as u8),
                );
            } else {
                match i {
                    0 => paint_icon_youtube(painter, ic, icon_r, accent_col),
                    1 => paint_icon_github(painter, ic, icon_r, accent_col),
                    2 => paint_icon_coffee(painter, ic, icon_r, accent_col),
                    _ => paint_icon_star(painter, ic, icon_r, accent_col),
                }
            }
            glass_text(
                painter,
                Pos2::new(ic.x + icon_r + gap_i, seg.center().y),
                Align2::LEFT_CENTER,
                label,
                font(10.0, Weight::SemiBold),
                rgb(0xFFFFFF),
                a,
            );
        }
        if let Some(i) = clicked {
            wsa_settings::open_url(links[i].1);
        }
        }
        StatusBody::SystemScan {
            result,
            progress,
            checking,
            time,
        } => {
            let green = rgb(0x7EE2A8);
            let amber = rgb(0xFFB95F);
            let muted = rgb(0x9A9691);
            let honey = rgb(0xFFD599);
            let coral = rgb(0xFF6B62);
            let state_rows = progress
                .map(|p| p.rows)
                .or_else(|| result.map(|r| r.rows));
            if let Some(rows) = state_rows {
                let mut items: Vec<(&str, &str, Color32, bool)> = Vec::with_capacity(7);
                for (i, row) in rows.iter().enumerate() {
                    let label = syscheck::SCAN_ROWS[i];
                    let (value, col, busy) = match row.status {
                        syscheck::ScanStatus::Pending => ("Pending", muted, false),
                        syscheck::ScanStatus::Checking => (
                            if row.detail.is_empty() {
                                "Checking..."
                            } else {
                                row.detail
                            },
                            honey,
                            true,
                        ),
                        syscheck::ScanStatus::Ready => {
                            (if row.detail.is_empty() { "Ready" } else { row.detail }, green, false)
                        }
                        syscheck::ScanStatus::PendingRestart => (
                            if row.detail.is_empty() {
                                "Restart pending"
                            } else {
                                row.detail
                            },
                            amber,
                            false,
                        ),
                        syscheck::ScanStatus::Disabled => {
                            (if row.detail.is_empty() { "Disabled" } else { row.detail }, coral, false)
                        }
                        syscheck::ScanStatus::Warning => {
                            (if row.detail.is_empty() { "Unknown" } else { row.detail }, amber, false)
                        }
                        syscheck::ScanStatus::Failed => {
                            (if row.detail.is_empty() { "Failed" } else { row.detail }, coral, false)
                        }
                    };
                    items.push((label, value, col, busy));
                }
                paint_status_rows(painter, body_card, a, time, &items);
            } else {
                let busy = checking;
                let v = if busy { "Checking..." } else { "Pending" };
                let c = if busy { honey } else { muted };
                let items: Vec<(&str, &str, Color32, bool)> = syscheck::SCAN_ROWS
                    .iter()
                    .map(|label| (*label, v, c, busy))
                    .collect();
                paint_status_rows(painter, body_card, a, time, &items);
            }
        }
        StatusBody::SetupPc {
            result,
            progress,
            checking,
            time,
        } => {
            let green = rgb(0x7EE2A8);
            let amber = rgb(0xFFB95F);
            let muted = rgb(0x9A9691);
            let honey = rgb(0xFFD599);
            let state_rows = progress
                .map(|p| p.rows)
                .or_else(|| result.map(|r| r.rows));
            let restart_needed = progress
                .map(|p| p.restart_needed)
                .or_else(|| result.map(|r| r.restart_needed))
                .unwrap_or(false);
            if let Some(rows) = state_rows {
                let mut items: Vec<(&str, &str, Color32, bool)> = Vec::with_capacity(6);
                for (i, row) in rows.iter().enumerate() {
                    let label = syscheck::ROWS[i];
                    let (value, col, busy) = match row.phase {
                        syscheck::RowPhase::Pending => ("Pending", muted, false),
                        syscheck::RowPhase::Checking => ("Checking...", honey, true),
                        syscheck::RowPhase::Done => {
                            let tone = if restart_needed && (i == 0 || i == 2) {
                                amber
                            } else {
                                green
                            };
                            (row.detail, tone, false)
                        }
                    };
                    items.push((label, value, col, busy));
                }
                paint_status_rows(painter, body_card, a, time, &items);
            } else {
                let busy = checking;
                let v = if busy { "Checking..." } else { "Pending" };
                let c = if busy { honey } else { muted };
                let items: Vec<(&str, &str, Color32, bool)> = syscheck::ROWS
                    .iter()
                    .map(|label| (*label, v, c, busy))
                    .collect();
                paint_status_rows(painter, body_card, a, time, &items);
            }
        }
    }
}

/// Step 0 of the WSA Next flow — the intro page. The wording is app.py's
/// `page_intro`; the visuals are this app's own classic style.
fn paint_wsa_intro(
    painter: &egui::Painter,
    content: Rect,
    offset: Vec2,
    alpha: f32,
    step: u8,
    acc: Color32,
    icon: Option<egui::TextureId>,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
    cta_hover: bool,
    scan_result: Option<&syscheck::ScanResult>,
    scan_progress: Option<&syscheck::ScanProgress>,
    scan_checking: bool,
    bypass_result: Option<&syscheck::CheckResult>,
    bypass_progress: Option<&syscheck::CheckProgress>,
    bypass_checking: bool,
    sys_time: f32,
) {
    if step > 0 {
        if step == 1 {
            paint_status_page(
                None,
                painter,
                content,
                offset,
                alpha,
                icon,
                frost,
                "System Check",
                StatusBody::SystemScan {
                    result: scan_result,
                    progress: scan_progress,
                    checking: scan_checking,
                    time: sys_time,
                },
            );
            let (label, enabled) = if scan_checking || scan_result.is_none() {
                ("Checking...", false)
            } else if let Some(res) = scan_result {
                if res.bios_disabled || res.missing_features {
                    ("Enable", true)
                } else {
                    ("Next", true)
                }
            } else {
                ("Checking...", false)
            };
            paint_cta_pill(
                painter,
                content,
                offset,
                alpha,
                frost,
                label,
                enabled && cta_hover,
                enabled,
            );
        } else if step == 2 {
            paint_status_page(
                None,
                painter,
                content,
                offset,
                alpha,
                icon,
                frost,
                "Setup Your PC",
                StatusBody::SetupPc {
                    result: bypass_result,
                    progress: bypass_progress,
                    checking: bypass_checking,
                    time: sys_time,
                },
            );
            let (label, enabled) = if bypass_checking || bypass_result.is_none() {
                ("Checking...", false)
            } else {
                ("Next", true)
            };
            paint_cta_pill(
                painter,
                content,
                offset,
                alpha,
                frost,
                label,
                enabled && cta_hover,
                enabled,
            );
        } else {
            paint_status_page(
                None,
                painter,
                content,
                offset,
                alpha,
                icon,
                frost,
                "Install WSA",
                StatusBody::Empty,
            );
        }
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let cx = content.center().x + offset.x;
    let t = content.top() + offset.y;

    // App mark: original WSA Installer artwork straight on the backdrop
    // (no card/tile under it), with a light glassic sheen + rim.
    // The whole intro stack sits 40 px lower so breathing room is above the
    // icon (was empty below the card) while the Next button stays anchored.
    let ir = Rect::from_center_size(Pos2::new(cx, t + 76.0), Vec2::new(66.0, 66.0));
    let icr = egui::CornerRadius::same(16);
    if let Some(id) = icon {
        painter.add(
            egui::epaint::RectShape::filled(ir, icr, Color32::from_white_alpha((a * 255.0).round() as u8))
                .with_texture(id, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))),
        );
    } else {
        paint_glass(painter, ir, icr, frost(ir), 0x0A84FF, 0.22, a, 0.0);
        glass_text(
            painter,
            ir.center(),
            Align2::CENTER_CENTER,
            "WSA",
            font(16.0, Weight::SemiBold),
            rgb(0xEDE6DD),
            a,
        );
    }
    grad_rect(
        painter,
        ir,
        icr,
        with_alpha(rgba(0xFFFFFF, 0.22), a),
        with_alpha(rgba(0xFFFFFF, 0.0), a),
    );
    painter.rect_stroke(
        ir,
        icr,
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.38), a)),
        egui::StrokeKind::Inside,
    );

    // Centered title + two-line subtitle for the intro step.
    glass_text(
        painter,
        Pos2::new(cx, t + 130.0),
        Align2::CENTER_CENTER,
        "WSA Next",
        font(23.0, Weight::SemiBold),
        rgb(0xEDE6DD),
        a,
    );
    glass_text(
        painter,
        Pos2::new(cx, t + 151.0),
        Align2::CENTER_CENTER,
        "This installer will set up Windows Subsystem for Android Next",
        font(12.0, Weight::Regular),
        rgb(0xFFFFFF),
        a,
    );
    glass_text(
        painter,
        Pos2::new(cx, t + 167.0),
        Align2::CENTER_CENTER,
        "with Android 17 and Google Play Store included.",
        font(12.0, Weight::Regular),
        rgb(0xFFFFFF),
        a,
    );

    // Requirements card — same five checks as app.py, with Windows 10 and
    // Windows 11 both listed.
    let card = wsa_card_rect(content, offset);
    let ccr = egui::CornerRadius::same(14);
    paint_glass(painter, card, ccr, frost(card), 0x18181B, 0.42, a, 1.0);
    // Header bar (Minimum Requirements on the intro / Checking System on
    // step 2) spanning the full inner width of the card, flanked by sparkles.
    let head_title = "Minimum Requirements";
    let head_pill = Rect::from_min_max(
        Pos2::new(card.left() + 12.0, card.top() + 13.0),
        Pos2::new(card.right() - 12.0, card.top() + 41.0),
    );
    paint_glass(
        painter,
        head_pill,
        egui::CornerRadius::same(12),
        frost(head_pill),
        0x1C1C1E,
        0.46,
        a,
        0.0,
    );
    glass_text(
        painter,
        head_pill.center(),
        Align2::CENTER_CENTER,
        head_title,
        font(11.5, Weight::SemiBold),
        rgb(0xFFFFFF),
        a,
    );
    let tw = painter
        .layout_no_wrap(
            head_title.to_owned(),
            font(11.5, Weight::SemiBold),
            rgb(0xFFFFFF),
        )
        .size()
        .x;
    let star_col = with_alpha(rgb(0xFFB95F), a);
    let hc = head_pill.center();
    for side in [-1.0_f32, 1.0_f32] {
        paint_sparkle(painter, Pos2::new(hc.x + side * (tw * 0.5 + 19.0), hc.y), 4.6, star_col);
        paint_sparkle(
            painter,
            Pos2::new(hc.x + side * (tw * 0.5 + 36.0), hc.y - 3.5),
            2.5,
            star_col,
        );
        paint_sparkle(
            painter,
            Pos2::new(hc.x + side * (tw * 0.5 + 49.0), hc.y + 4.0),
            1.7,
            star_col,
        );
    }

    // Second glass card holding the requirement checklist (ticks + white text).
    let req_card = Rect::from_min_max(
        Pos2::new(card.left() + 12.0, card.top() + 47.0),
        Pos2::new(card.right() - 12.0, card.bottom() - 8.0),
    );
    paint_glass(
        painter,
        req_card,
        egui::CornerRadius::same(10),
        frost(req_card),
        0x1C1C1E,
        0.34,
        a,
        0.0,
    );
    if step == 0 {
        let reqs = [
            "Windows 10 or Windows 11",
            "Minimum 8 GB RAM",
            "10 GB free disk space",
            "Active internet connection",
            "Administrator privileges",
        ];
        for (i, r) in reqs.iter().enumerate() {
            let cy = req_card.top() + 18.0 + i as f32 * 19.6;
            let ic = Pos2::new(req_card.left() + 20.0, cy);
            painter.circle_stroke(ic, 5.8, Stroke::new(1.2_f32, with_alpha(acc, a)));
            painter.line_segment(
                [ic + Vec2::new(-2.7, 0.4), ic + Vec2::new(-0.8, 2.4)],
                Stroke::new(1.5_f32, with_alpha(acc, a)),
            );
            painter.line_segment(
                [ic + Vec2::new(-0.8, 2.4), ic + Vec2::new(3.1, -2.5)],
                Stroke::new(1.5_f32, with_alpha(acc, a)),
            );
            glass_text(
                painter,
                Pos2::new(req_card.left() + 38.0, cy),
                Align2::LEFT_CENTER,
                r,
                font(11.5, Weight::Medium),
                rgb(0xFFFFFF),
                a,
            );
        }
    }

    if step == 0 {
        paint_cta_pill(painter, content, offset, alpha, frost, "Next", cta_hover, true);
    }
}

// ---------------------------------------------------------------------------
// Modal Liquid-Glass dialogs (Restart Required / Enable Virtualization)
// ---------------------------------------------------------------------------

fn dialog_button(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    rect: Rect,
    id: &'static str,
    label: &str,
    primary: bool,
    accent: u32,
    enabled: bool,
    alpha: f32,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
) -> bool {
    let resp = if enabled {
        Some(ui.interact(rect, ui.id().with(id), Sense::click()))
    } else {
        None
    };
    let hover = resp.as_ref().is_some_and(|r| r.hovered());
    if enabled && hover {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let a = alpha.clamp(0.0, 1.0) * if enabled { 1.0 } else { 0.45 };
    let cr = egui::CornerRadius::same(9);
    if primary {
        paint_glass(
            painter,
            rect,
            cr,
            frost(rect),
            accent,
            if hover { 0.98 } else { 0.88 },
            a,
            0.0,
        );
        let txt_col = if accent == 0xFFB95F || accent == 0xFFD599 {
            rgb(0x1C1C1E)
        } else {
            rgb(0xFFFFFF)
        };
        glass_text(
            painter,
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            font(10.3, Weight::SemiBold),
            txt_col,
            a,
        );
    } else {
        paint_glass(
            painter,
            rect,
            cr,
            frost(rect),
            0x2A2A2E,
            if hover { 0.82 } else { 0.56 },
            a,
            0.0,
        );
        glass_text(
            painter,
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            font(10.3, Weight::Medium),
            if hover { rgb(0xFFFFFF) } else { rgb(0xE6E2DC) },
            a,
        );
    }
    resp.is_some_and(|r| r.clicked())
}

/// Paint the modal backdrop + centered 22 px Tahoe glass dialog and handle
/// its button clicks. Input to the underlying page is gated by `dialog_open`.
fn paint_wsa_dialog(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    win_rect: Rect,
    win_cr: egui::CornerRadius,
    dialog: DialogKind,
    t: f32,
    restart_countdown: Option<f32>,
    restart_fired: bool,
    frost: &dyn Fn(Rect) -> Option<(egui::TextureId, Rect)>,
) -> DialogAction {
    if dialog == DialogKind::None {
        return DialogAction::None;
    }
    let e = 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3);
    let a = e.clamp(0.0, 1.0);
    let dp = painter.with_clip_rect(win_rect);

    // Modal dark frosted backdrop over the whole app window.
    paint_glass(
        &dp,
        win_rect,
        win_cr,
        frost(win_rect),
        0x050506,
        0.78,
        a,
        0.0,
    );
    dp.rect_filled(win_rect, win_cr, with_alpha(rgba(0x000000, 0.42), a));

    // Full-window blocker above the page widgets, below the dialog buttons.
    let _ = ui.interact(win_rect, ui.id().with("wsa-dialog-backdrop"), Sense::click_and_drag());

    let card_base = Rect::from_center_size(
        win_rect.center(),
        match dialog {
            DialogKind::RestartRequired => Vec2::new(372.0, 278.0),
            _ => Vec2::new(372.0, 252.0),
        },
    );
    let scale = 0.94 + 0.06 * e;
    let off = Vec2::new(0.0, 10.0 * (1.0 - e));
    let map_rect = |r: Rect| -> Rect {
        let c = win_rect.center();
        Rect::from_min_max(c + (r.min - c) * scale + off, c + (r.max - c) * scale + off)
    };
    let card = map_rect(card_base);

    // Layered floating drop shadow.
    for (spread, dy, sa) in [(13.0, 9.0, 0.16), (7.0, 5.0, 0.20), (2.5, 2.5, 0.26)] {
        dp.rect_filled(
            card.expand(spread).translate(Vec2::new(0.0, dy)),
            egui::CornerRadius::same((18.0 + spread * 0.45) as u8),
            with_alpha(rgba(0x000000, sa), a),
        );
    }
    let card_cr = egui::CornerRadius::same(18);
    paint_glass(&dp, card, card_cr, frost(card), 0x1A1816, 0.62, a, 1.0);
    dp.rect_stroke(
        card,
        card_cr,
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.16), a)),
        egui::StrokeKind::Inside,
    );

    let is_restart = dialog == DialogKind::RestartRequired;
    let accent_col: u32 = if is_restart { 0xFFB95F } else { 0xFF6B62 };
    let badge_c = Pos2::new(card.center().x, card.top() + 40.0);
    let badge = Rect::from_center_size(badge_c, Vec2::new(38.0, 38.0));
    paint_glass(
        &dp,
        badge,
        egui::CornerRadius::same(12),
        frost(badge),
        accent_col,
        0.30,
        a,
        0.0,
    );
    dp.rect_stroke(
        badge,
        egui::CornerRadius::same(12),
        Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.28), a)),
        egui::StrokeKind::Inside,
    );
    let icon_stroke = Stroke::new(1.5_f32, with_alpha(rgb(0xFFE3BD), a));
    if is_restart {
        let r = 6.4_f32;
        let start = -PI * 0.35;
        let end = PI * 1.25;
        let mut pts = Vec::new();
        for i in 0..=28 {
            let ang = start + (end - start) * i as f32 / 28.0;
            pts.push(badge_c + Vec2::new(ang.cos() * r, ang.sin() * r));
        }
        dp.add(egui::Shape::line(pts, icon_stroke));
        let p_end = badge_c + Vec2::new(end.cos() * r, end.sin() * r);
        let tan = Vec2::new(-end.sin(), end.cos());
        let rad = Vec2::new(end.cos(), end.sin());
        dp.line_segment([p_end, p_end - tan * 3.9 + rad * 2.7], icon_stroke);
        dp.line_segment([p_end, p_end - tan * 3.9 - rad * 2.7], icon_stroke);
    } else {
        let s = 6.0_f32;
        let chip = Rect::from_center_size(badge_c, Vec2::splat(s * 2.0));
        dp.rect_stroke(
            chip,
            egui::CornerRadius::same(2),
            Stroke::new(1.3_f32, with_alpha(rgb(0xFFE3BD), a)),
            egui::StrokeKind::Inside,
        );
        dp.rect_stroke(
            Rect::from_center_size(badge_c, Vec2::splat(s)),
            egui::CornerRadius::same(1),
            Stroke::new(1.0_f32, with_alpha(rgb(0xFFE3BD), a)),
            egui::StrokeKind::Inside,
        );
        for k in [-0.5_f32, 0.0, 0.5] {
            let o = s * 2.0 * k;
            let pin_st = Stroke::new(1.15_f32, with_alpha(rgb(0xFFE3BD), a));
            dp.line_segment(
                [
                    Pos2::new(badge_c.x + o, chip.top() - 2.7),
                    Pos2::new(badge_c.x + o, chip.top()),
                ],
                pin_st,
            );
            dp.line_segment(
                [
                    Pos2::new(badge_c.x + o, chip.bottom()),
                    Pos2::new(badge_c.x + o, chip.bottom() + 2.7),
                ],
                pin_st,
            );
            dp.line_segment(
                [
                    Pos2::new(chip.left() - 2.7, badge_c.y + o),
                    Pos2::new(chip.left(), badge_c.y + o),
                ],
                pin_st,
            );
            dp.line_segment(
                [
                    Pos2::new(chip.right(), badge_c.y + o),
                    Pos2::new(chip.right() + 2.7, badge_c.y + o),
                ],
                pin_st,
            );
        }
    }

    let title = if is_restart {
        "Restart Required"
    } else {
        "Enable Virtualization in BIOS"
    };
    glass_text(
        &dp,
        Pos2::new(card.center().x, card.top() + 79.0),
        Align2::CENTER_CENTER,
        title,
        font(15.5, Weight::SemiBold),
        rgb(0xF5F2EE),
        a,
    );

    if is_restart {
        glass_text(
            &dp,
            Pos2::new(card.center().x, card.top() + 103.0),
            Align2::CENTER_CENTER,
            "Windows features have been enabled successfully.",
            font(10.5, Weight::Regular),
            rgb(0xEDE6DD),
            a,
        );
        glass_text(
            &dp,
            Pos2::new(card.center().x, card.top() + 118.0),
            Align2::CENTER_CENTER,
            "A system restart is required to apply these changes.",
            font(10.5, Weight::Regular),
            rgb(0xEDE6DD),
            a,
        );
        let info = Rect::from_min_max(
            Pos2::new(card.left() + 22.0, card.top() + 134.0),
            Pos2::new(card.right() - 22.0, card.top() + 170.0),
        );
        dp.rect_filled(
            info,
            egui::CornerRadius::same(9),
            with_alpha(rgba(0x1C1C1E, 0.62), a),
        );
        dp.rect_stroke(
            info,
            egui::CornerRadius::same(9),
            Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.14), a)),
            egui::StrokeKind::Inside,
        );
        glass_text(
            &dp,
            info.center(),
            Align2::CENTER_CENTER,
            "The installer will automatically resume after restart.",
            font(9.5, Weight::Medium),
            rgb(0xC9C5BF),
            a,
        );
        if let Some(rem) = restart_countdown {
            let msg = if restart_fired {
                "Restarting...".to_string()
            } else {
                format!("Restarting in {}s...", rem.ceil().max(1.0) as i32)
            };
            glass_text(
                &dp,
                Pos2::new(card.center().x, card.top() + 196.0),
                Align2::CENTER_CENTER,
                &msg,
                font(10.5, Weight::SemiBold),
                rgb(0xFF6B62),
                a,
            );
        }
        let btn_top = card.bottom() - 45.0;
        let btn_h = 28.0_f32;
        let now_r = Rect::from_min_size(
            Pos2::new(card.right() - 18.0 - 98.0, btn_top),
            Vec2::new(98.0, btn_h),
        );
        let later_r = Rect::from_min_size(
            Pos2::new(now_r.left() - 8.0 - 96.0, btn_top),
            Vec2::new(96.0, btn_h),
        );
        let enabled = restart_countdown.is_none() && !restart_fired;
        let mut action = DialogAction::None;
        if dialog_button(
            ui,
            &dp,
            later_r,
            "dialog-restart-later",
            "Restart Later",
            false,
            0xFFB95F,
            enabled,
            a,
            frost,
        ) {
            action = DialogAction::RestartLater;
        }
        if dialog_button(
            ui,
            &dp,
            now_r,
            "dialog-restart-now",
            "Restart Now",
            true,
            0xFF453A,
            enabled,
            a,
            frost,
        ) {
            action = DialogAction::RestartNow;
        }
        action
    } else {
        glass_text(
            &dp,
            Pos2::new(card.center().x, card.top() + 102.0),
            Align2::CENTER_CENTER,
            "Hardware virtualization (VT-x/AMD-V) is disabled.",
            font(10.5, Weight::Regular),
            rgb(0xEDE6DD),
            a,
        );
        glass_text(
            &dp,
            Pos2::new(card.center().x, card.top() + 117.0),
            Align2::CENTER_CENTER,
            "Restart your PC, enter BIOS/UEFI setup according to",
            font(10.0, Weight::Regular),
            rgb(0xEDE6DD),
            a,
        );
        glass_text(
            &dp,
            Pos2::new(card.center().x, card.top() + 131.0),
            Align2::CENTER_CENTER,
            "your laptop model (F2 / Del / F10 / Esc), enable",
            font(10.0, Weight::Regular),
            rgb(0xEDE6DD),
            a,
        );
        glass_text(
            &dp,
            Pos2::new(card.center().x, card.top() + 145.0),
            Align2::CENTER_CENTER,
            "Intel VT-x / AMD-V, save and exit.",
            font(10.0, Weight::Regular),
            rgb(0xEDE6DD),
            a,
        );
        let close_r = Rect::from_min_size(
            Pos2::new(card.right() - 18.0 - 86.0, card.bottom() - 45.0),
            Vec2::new(86.0, 28.0),
        );
        if dialog_button(
            ui,
            &dp,
            close_r,
            "dialog-bios-close",
            "Close",
            true,
            0xFFB95F,
            true,
            a,
            frost,
        ) {
            DialogAction::BiosClose
        } else {
            DialogAction::None
        }
    }
}

// ---------------------------------------------------------------------------
// Live wallpaper discovery + playback
// ---------------------------------------------------------------------------

/// Videos usable as a live wallpaper, newest first. Folders are probed at
/// startup and again every time the Control Center opens, so files dropped
/// into `assets\wallpaper` show up without a rebuild.
fn scan_wallpapers() -> Vec<PathBuf> {
    const EXTS: [&str; 6] = ["mp4", "mov", "m4v", "webm", "mkv", "avi"];
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("assets").join("wallpaper"));
            roots.push(dir.join("wallpaper"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("assets").join("wallpaper"));
        roots.push(cwd.join("wallpaper"));
    }

    let mut out: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Ok(rd) = fs::read_dir(&root) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if !ext.is_some_and(|e| EXTS.contains(&e.as_str())) {
                continue;
            }
            if !out.iter().any(|p| p == &path) {
                out.push(path);
            }
        }
    }
    out.sort_by_key(|p| {
        std::cmp::Reverse(
            fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH),
        )
    });
    out
}

/// Live wallpaper playback: a Media Foundation decoder thread publishes RGBA
/// frames into a shared slot; the UI uploads them into one texture.
struct LiveWallpaper {
    path: Option<PathBuf>,
    target: (u32, u32),
    slot: Arc<Mutex<mfw::FrameSlot>>,
    stop: Arc<AtomicBool>,
    /// Live Speed / Intensity values handed to the decoder (f32 bits).
    speed_ctl: Arc<AtomicU32>,
    int_ctl: Arc<AtomicU32>,
    /// Current clip generation; bumped on every switch so a detached old
    /// decoder can never publish a frame over the new clip.
    gen: u64,
    handle: Option<thread::JoinHandle<()>>,
    tex: Option<TextureHandle>,
    /// 1/8-resolution frost copy used by Control Center glass tiles.
    blur_tex: Option<TextureHandle>,
    blur_tick: u32,
    last_seq: u64,
    frame: (u32, u32),
    /// Frame counter right after the current clip spawned; used to know when
    /// a fresh frame has arrived (for the "Wallpaper as Picture" freeze).
    spawn_seq: u64,
    /// Still preview picture (PNG next to the clip) loaded in picture mode.
    pic_path: Option<PathBuf>,
    /// Original decoded RGBA of the picture preview (kept so Intensity can
    /// reshape it live without re-reading the PNG).
    pic_orig: Option<(u32, u32, Vec<u8>)>,
    /// Intensity last applied to the picture pixels.
    pic_inten: f32,
}

impl LiveWallpaper {
    fn new() -> Self {
        Self {
            path: None,
            target: (0, 0),
            slot: Arc::new(Mutex::new(mfw::FrameSlot::new())),
            stop: Arc::new(AtomicBool::new(false)),
            speed_ctl: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            int_ctl: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            gen: 0,
            handle: None,
            tex: None,
            blur_tex: None,
            // Start at 3 so the very first uploaded frame also builds the
            // frost snapshot (glass is ready on the first painted frame).
            blur_tick: 3,
            last_seq: 0,
            frame: (0, 0),
            spawn_seq: 0,
            pic_path: None,
            pic_orig: None,
            pic_inten: 1.0,
        }
    }

    /// Start (or restart) playback whenever the selection or decode box changes.
    fn set_path(&mut self, path: Option<PathBuf>, target: (u32, u32)) {
        // Retry when a previous spawn failed (no handle) even if the path
        // looks unchanged — that used to leave playback permanently dead.
        let retry = path.is_some() && self.handle.is_none();
        // Picture mode leaves `path == None` while a PNG texture is still on
        // screen. Switching to a manual backdrop theme must clear that stale
        // picture instead of hitting the unchanged-path early return.
        let stale_picture = path.is_none() && (self.tex.is_some() || self.blur_tex.is_some());
        if self.path == path && self.target == target && !retry && !stale_picture {
            return;
        }
        self.stop_thread();
        self.path = path.clone();
        self.target = target;
        // Supersede every frame a detached old decoder may still publish.
        self.gen += 1;
        if let Ok(mut g) = self.slot.lock() {
            g.gen = self.gen;
        }
        if let Some(p) = path {
            let stop = Arc::new(AtomicBool::new(false));
            self.stop = Arc::clone(&stop);
            self.handle = mfw::spawn(
                p,
                target.0,
                target.1,
                Arc::clone(&self.slot),
                stop,
                Arc::clone(&self.speed_ctl),
                Arc::clone(&self.int_ctl),
                self.gen,
            );
            self.spawn_seq = self.slot.lock().map(|g| g.seq).unwrap_or(0);
            // The old clip's last frame stays on screen until the new clip
            // decodes its first frame — that is the smooth switch.
        } else {
            // No video selected (manual backdrop theme): drop every trace of
            // the old clip so no stale frame ever flashes over the theme.
            self.last_seq = 0;
            self.tex = None;
            self.blur_tex = None;
            self.blur_tick = 0;
            self.frame = (0, 0);
        }
    }

    /// Picture mode: show the clip's preview PNG directly — no video decoder
    /// is started. Passing `None` just forgets the picture (the last texture
    /// stays on screen until video frames replace it). The same Intensity
    /// contrast/saturation shaping used by video frames is applied here too.
    fn set_picture(&mut self, ctx: &egui::Context, path: Option<PathBuf>, intensity: f32) {
        if self.pic_path == path {
            if self.pic_orig.is_some() && self.tex.is_none() {
                self.pic_inten = f32::NAN;
            }
            self.set_picture_intensity(ctx, intensity);
            return;
        }
        self.pic_path = path.clone();
        let Some(p) = path else {
            self.pic_orig = None;
            return;
        };
        let Some((w, h, rgba)) = fs::read(&p).ok().and_then(|b| decode_png_rgba(&b)) else {
            self.pic_orig = None;
            self.tex = None;
            self.blur_tex = None;
            self.frame = (0, 0);
            return;
        };
        self.pic_orig = Some((w, h, rgba));
        self.pic_inten = f32::NAN;
        self.set_picture_intensity(ctx, intensity);
    }

    /// Re-shape and upload the current picture preview whenever Intensity
    /// changed, mirroring the video decoder's contrast + saturation look.
    fn set_picture_intensity(&mut self, ctx: &egui::Context, intensity: f32) {
        let ii = if intensity.is_finite() {
            intensity.clamp(0.0, 1.5)
        } else {
            1.0
        };
        if (ii - self.pic_inten).abs() < 0.0005 {
            return;
        }
        let Some((w, h, orig)) = self.pic_orig.as_ref() else {
            return;
        };
        let (w, h) = (*w, *h);
        if w == 0 || h == 0 {
            return;
        }
        let shaped = shape_picture_rgba(orig, ii);
        self.pic_inten = ii;

        let (wu, hu) = (w as usize, h as usize);
        let image = egui::ColorImage::from_rgba_unmultiplied([wu, hu], &shaped);
        match &mut self.tex {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => {
                self.tex = Some(ctx.load_texture(
                    "wsa-live-wallpaper",
                    image,
                    TextureOptions::LINEAR,
                ));
            }
        }
        self.frame = (w, h);
        self.last_seq = 0;

        // Frost snapshot for the glass panes.
        let ds = 8usize;
        let bw = (wu / ds).max(1);
        let bh = (hu / ds).max(1);
        let mut bbuf = Vec::with_capacity(bw * bh * 4);
        for by in 0..bh {
            for bx in 0..bw {
                let (mut r, mut gr, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                for yy in (by * ds)..((by + 1) * ds).min(hu) {
                    for xx in (bx * ds)..((bx + 1) * ds).min(wu) {
                        let o = (yy * wu + xx) * 4;
                        r += shaped[o] as u32;
                        gr += shaped[o + 1] as u32;
                        b += shaped[o + 2] as u32;
                        a += shaped[o + 3] as u32;
                        n += 1;
                    }
                }
                let n = n.max(1);
                bbuf.push((r / n) as u8);
                bbuf.push((gr / n) as u8);
                bbuf.push((b / n) as u8);
                bbuf.push((a / n) as u8);
            }
        }
        let bimg = egui::ColorImage::from_rgba_unmultiplied([bw, bh], &bbuf);
        match &mut self.blur_tex {
            Some(t) => t.set(bimg, TextureOptions::LINEAR),
            None => {
                self.blur_tex = Some(
                    ctx.load_texture("wsa-live-wallpaper-blur", bimg, TextureOptions::LINEAR),
                );
            }
        }
    }

    /// Push the Speed / Intensity slider values to the decoder thread.
    fn set_controls(&self, speed: f32, intensity: f32) {
        self.speed_ctl.store(speed.to_bits(), Ordering::Relaxed);
        self.int_ctl.store(intensity.to_bits(), Ordering::Relaxed);
    }

    /// True once the current clip has published a frame newer than the one
    /// that was on screen when it spawned.
    fn fresh_frame(&self) -> bool {
        self.slot.lock().map(|g| g.seq != self.spawn_seq).unwrap_or(false)
    }

    fn stop_thread(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Never join on the UI thread: a blocked reader would freeze the
        // panel (the old "switch hangs" bug). Dropping the handle detaches
        // the thread; it sees the stop flag and exits on its own.
        self.handle = None;
    }

    /// Upload fresh frames, then keep the repaint cadence alive while the
    /// decoder runs (a finished decoder stops the busy repaint loop).
    fn pump(&mut self, ctx: &egui::Context) {
        if self.handle.is_none() {
            return;
        }
        self.upload(ctx);
        if self.handle.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    fn upload(&mut self, ctx: &egui::Context) {
        let Ok(g) = self.slot.lock() else {
            return;
        };
        if g.seq == self.last_seq || g.w == 0 || g.h == 0 {
            return;
        }
        let (w, h) = (g.w as usize, g.h as usize);
        if g.rgba.len() < w * h * 4 {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &g.rgba);
        match &mut self.tex {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => {
                self.tex = Some(ctx.load_texture("wsa-live-wallpaper", image, TextureOptions::LINEAR));
            }
        }
        self.frame = (g.w, g.h);
        self.last_seq = g.seq;

        // Frost snapshot for the Control Center glass (every 4th frame).
        self.blur_tick += 1;
        if self.blur_tick % 4 == 0 {
            let ds = 8usize;
            let bw = (w / ds).max(1);
            let bh = (h / ds).max(1);
            let mut bbuf = Vec::with_capacity(bw * bh * 4);
            for by in 0..bh {
                for bx in 0..bw {
                    let (mut r, mut gr, mut b, mut a, mut n) =
                        (0u32, 0u32, 0u32, 0u32, 0u32);
                    for yy in (by * ds)..((by + 1) * ds).min(h) {
                        for xx in (bx * ds)..((bx + 1) * ds).min(w) {
                            let o = (yy * w + xx) * 4;
                            r += g.rgba[o] as u32;
                            gr += g.rgba[o + 1] as u32;
                            b += g.rgba[o + 2] as u32;
                            a += g.rgba[o + 3] as u32;
                            n += 1;
                        }
                    }
                    let n = n.max(1);
                    bbuf.push((r / n) as u8);
                    bbuf.push((gr / n) as u8);
                    bbuf.push((b / n) as u8);
                    bbuf.push((a / n) as u8);
                }
            }
            let bimg = egui::ColorImage::from_rgba_unmultiplied([bw, bh], &bbuf);
            match &mut self.blur_tex {
                Some(t) => t.set(bimg, TextureOptions::LINEAR),
                None => {
                    self.blur_tex = Some(
                        ctx.load_texture("wsa-live-wallpaper-blur", bimg, TextureOptions::LINEAR),
                    );
                }
            }
        }
    }

    /// Aspect-preserving cover fit: texture UVs are inset so the frame fills
    /// `rect` without distortion (cropping the longer axis).
    fn cover_uv(&self, rect: Rect) -> Option<(TextureId, Rect)> {
        let tex = self.tex.as_ref()?;
        let (fw, fh) = self.frame;
        if fw == 0 || fh == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return None;
        }
        let dest = rect.width() / rect.height();
        let src = fw as f32 / fh as f32;
        let uv = if src > dest {
            let inset = (1.0 - dest / src) * 0.5;
            Rect::from_min_max(Pos2::new(inset, 0.0), Pos2::new(1.0 - inset, 1.0))
        } else {
            let inset = (1.0 - src / dest) * 0.5;
            Rect::from_min_max(Pos2::new(0.0, inset), Pos2::new(1.0, 1.0 - inset))
        };
        Some((tex.id(), uv))
    }

    /// Paint the current frame over `rect`, rounded to the window's bottom
    /// corners so the video can never spill past the rounded card.
    fn paint_into(&self, painter: &egui::Painter, rect: Rect) {
        if let Some((id, uv)) = self.cover_uv(rect) {
            painter.add(
                egui::epaint::RectShape::filled(
                    rect,
                    egui::CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: WIN_RADIUS as u8,
                        se: WIN_RADIUS as u8,
                    },
                    Color32::WHITE,
                )
                .with_texture(id, uv),
            );
        }
    }

    /// Paint the current frame clipped to rounded corners (preview strips).
    fn paint_rounded(&self, painter: &egui::Painter, rect: Rect, cr: egui::CornerRadius) {
        if let Some((id, uv)) = self.cover_uv(rect) {
            painter.add(
                egui::epaint::RectShape::filled(rect, cr, Color32::WHITE).with_texture(id, uv),
            );
        }
    }

    /// Blurred backdrop frost for `rect`, UV-mapped inside `content`.
    fn frost(&self, rect: Rect, content: Rect) -> Option<(egui::TextureId, Rect)> {
        let tex = self.blur_tex.as_ref()?;
        let cover = self.cover_uv(content)?.1;
        Some((tex.id(), uv_in(content, rect, cover)))
    }
}

impl Drop for LiveWallpaper {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogKind {
    None,
    RestartRequired,
    BiosVirtualization,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogAction {
    None,
    RestartLater,
    RestartNow,
    BiosClose,
}

struct HelloApp {
    pal: Palette,
    comb: CombBackdrop,
    /// Separate backdrop instance for the Themes page preview strip.
    preview: CombBackdrop,
    live: LiveWallpaper,
    wallpapers: Vec<PathBuf>,
    wall_sel: usize,
    /// True while the live video wallpaper is active; false when a manual
    /// backdrop theme is selected (video keeps its own selection meanwhile).
    live_on: bool,
    last_newest: Option<PathBuf>,
    anim_style: AnimStyle,
    section: AppSection,
    /// Tab-switch animation: source tab + 0..1 progress (1 = settled).
    section_from: AppSection,
    section_t: f32,
    /// One tab switch per swipe: armed, then disarms until the fingers lift.
    swipe_armed: bool,
    swipe_acc: f32,
    /// WSA Next setup flow: 0 = intro, 1 = System Check, 2 = Setup Your PC,
    /// 3 = Install WSA.
    wsa_step: u8,
    /// Current WSA installation state, kept in sync while the app is open:
    /// installed -> "WSA Next"; not installed -> "WSA Next Installer".
    wsa_installed: bool,
    /// Last background check of the WSA installed state.
    wsa_watch_last: Instant,
    /// Title-bar Update button state: update placeholder page + label.
    update_page: bool,
    update_checking: bool,
    /// Original WSA Installer artwork (assets/icon.png), decoded once.
    icon_tex: Option<egui::TextureHandle>,
    /// Real brand PNGs for the About page links (YouTube, GitHub, Buy Me a
    /// Coffee) compiled into the binary; Website reuses `icon_tex`.
    link_tex: [Option<egui::TextureHandle>; 4],
    /// Step 1 System Check result / live progress / worker.
    scan_result: Option<syscheck::ScanResult>,
    scan_progress: Option<syscheck::ScanProgress>,
    scan_rx: Option<std::sync::mpsc::Receiver<syscheck::ScanEvent>>,
    scan_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    scan_checking: bool,
    scan_restart_prompted: bool,
    /// Step 2 Setup Your PC: latest completed WSA Virtualization Bypass result.
    sys_check: Option<syscheck::CheckResult>,
    /// Live sequential progress snapshot for the bypass rows.
    sys_progress: Option<syscheck::CheckProgress>,
    /// Background bypass thread receiver while a scan is running.
    sys_check_rx: Option<std::sync::mpsc::Receiver<syscheck::CheckEvent>>,
    /// Cancellation flag for the active background bypass thread.
    sys_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    sys_checking: bool,
    bypass_restart_prompted: bool,
    /// Modal glass dialog state + materialize animation clock.
    dialog: DialogKind,
    dialog_t: f32,
    restart_countdown: Option<f32>,
    restart_fired: bool,
    cc_open_target: bool,
    cc_open: f32,
    cc_vel: f32,
    cc_age: f32,
    cc_page: CcPage,
    cc_sub: f32,
    cursor_follow: bool,
    pulse_enabled: bool,
    intensity: f32,
    speed: f32,
    /// Wallpaper as Picture: show one captured frame instead of decoding.
    still_image: bool,
    /// Liquid-Glass strength applied to every glassic component (0..2).
    glass_level: f32,
    /// Apply the glassic effect to the Control Center settings menu too.
    glass_menu: bool,
    /// Vertical scroll of the fixed-height main settings page.
    cc_scroll: f32,
    /// Scroll range implied by the current main-page content height.
    cc_max: f32,
    /// Auto theme changing: on/off, interval (seconds), timer, rng state.
    auto_theme: bool,
    auto_interval: f32,
    auto_timer: f32,
    /// Auto Update: keep WSA Next updated in the background (hides the
    /// title-bar Update button and reveals Check Update in Settings).
    auto_update: bool,
    /// Manifest-driven file installer / updater state (Install WSA + Update).
    filesync: filesync::State,
    rng_state: u64,
    last_bar_press: Option<(Instant, Pos2)>,
    wave_origin: Vec2,
    wave_last: Instant,
    /// Last settings snapshot written to / read from the registry.
    saved_settings: Persisted,
    /// First frame a setting diverged from `saved_settings` (debounce).
    save_pending_since: Option<Instant>,
    /// True once the large taskbar/Alt-Tab icon has been attached to the HWND.
    taskbar_icon_set: bool,
}

impl HelloApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        preload: (LiveWallpaper, Vec<PathBuf>, usize),
        saved: Persisted,
        wsa_installed: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        let (live, wallpapers, wall_sel) = preload;
        // Keep the preload-selected clip (saved wallpaper or lanterns-dusk)
        // when `rescan_wallpapers` runs below: only a *changed* newest file
        // may reset the picked clip.
        let newest_preloaded = wallpapers.first().cloned();
        let start_theme = AnimStyle::from_label(&saved.theme).unwrap_or(AnimStyle::Hex);
        let mut app = Self {
            pal: Palette::hive(HiveVariant::Comb),
            comb: CombBackdrop::default(),
            preview: CombBackdrop::default(),
            live,
            wallpapers,
            wall_sel,
            live_on: saved.live_on,
            last_newest: newest_preloaded,
            anim_style: start_theme,
            section: AppSection::WsaNext,
            section_from: AppSection::WsaNext,
            section_t: 1.0,
            swipe_armed: true,
            swipe_acc: 0.0,
            wsa_step: 0,
            wsa_installed,
            wsa_watch_last: Instant::now(),
            update_page: false,
            update_checking: false,
            icon_tex: load_icon_texture(&cc.egui_ctx),
            link_tex: load_link_icon_textures(&cc.egui_ctx),
            scan_result: None,
            scan_progress: None,
            scan_rx: None,
            scan_cancel: None,
            scan_checking: false,
            scan_restart_prompted: false,
            sys_check: None,
            sys_progress: None,
            sys_check_rx: None,
            sys_cancel: None,
            sys_checking: false,
            bypass_restart_prompted: false,
            dialog: DialogKind::None,
            dialog_t: 0.0,
            restart_countdown: None,
            restart_fired: false,
            cc_open_target: false,
            cc_open: 0.0,
            cc_vel: 0.0,
            cc_age: 0.0,
            cc_page: CcPage::Main,
            cc_sub: 0.0,
            cursor_follow: saved.cursor_follow,
            pulse_enabled: saved.pulse_enabled,
            intensity: saved.intensity,
            still_image: saved.still_image,
            glass_level: saved.glass_level,
            glass_menu: saved.glass_menu,
            speed: saved.speed,
            cc_scroll: 0.0,
            cc_max: 0.0,
            auto_theme: saved.auto_theme,
            auto_interval: saved.auto_interval,
            auto_timer: 0.0,
            auto_update: saved.auto_update,
            filesync: filesync::State::new(),
            rng_state: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| (d.as_nanos() as u64) | 1)
                .unwrap_or(0xD1B5_4A32_D192_ED03),
            last_bar_press: None,
            wave_origin: Vec2::ZERO,
            wave_last: Instant::now(),
            saved_settings: saved,
            save_pending_since: None,
            taskbar_icon_set: false,
        };
        app.taskbar_icon_set = win_icon::apply();
        // Clear a pending one-time resume entry now that we are running.
        runonce::remove();
        glass_set_level(app.glass_level);
        GLASS_MENU_ON.store(app.glass_menu, Ordering::Relaxed);
        // Upload the frame that main() decoded before the window existed so
        // the very first paint already shows the live wallpaper (no comb flash).
        app.live.upload(&cc.egui_ctx);
        app.rescan_wallpapers(&cc.egui_ctx);
        // Wallpaper as Picture: freeze on the preloaded frame right away.
        if app.still_image && app.live.tex.is_some() {
            app.live.stop_thread();
        }
        app
    }

    /// Current settings as a registry snapshot (theme label + clip filename).
    fn snapshot(&self) -> Persisted {
        let live_wallpaper = self
            .wallpapers
            .get(self.wall_sel)
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        Persisted {
            glass_level: self.glass_level,
            glass_menu: self.glass_menu,
            still_image: self.still_image,
            live_on: self.live_on,
            theme: self.anim_style.label().to_string(),
            live_wallpaper,
            intensity: self.intensity,
            speed: self.speed,
            auto_theme: self.auto_theme,
            auto_interval: self.auto_interval,
            auto_update: self.auto_update,
            cursor_follow: self.cursor_follow,
            pulse_enabled: self.pulse_enabled,
        }
    }

    /// Discover wallpaper videos (startup + every Control Center open) and
    /// auto-pick `lanterns-dusk` as the default clip — falling back to the
    /// newest one when it isn't in the folder.
    fn rescan_wallpapers(&mut self, ctx: &egui::Context) {
        self.wallpapers = scan_wallpapers();
        let newest = self.wallpapers.first().cloned();
        if newest != self.last_newest {
            self.wall_sel = self
                .wallpapers
                .iter()
                .position(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("lanterns-dusk.mp4"))
                })
                .unwrap_or(0);
            self.last_newest = newest;
        }
        if self.wall_sel >= self.wallpapers.len() {
            self.wall_sel = 0;
        }
        self.apply_wallpaper(ctx);
    }

    /// Hand the current selection (and content-sized decode box) to the player.
    /// With "Wallpaper as Picture" on, the clip's preview PNG is applied
    /// directly (no video decode at all); otherwise the clip is played.
    fn apply_wallpaper(&mut self, ctx: &egui::Context) {
        let ppp = ctx.pixels_per_point();
        let tw = ((WP_TARGET_W as f32 * ppp).round() as u32).clamp(320, 1600) & !1;
        let th = ((WP_TARGET_H as f32 * ppp).round() as u32).clamp(200, 1200) & !1;
        let desired = if self.live_on {
            self.wallpapers.get(self.wall_sel).cloned()
        } else {
            None
        };
        if self.still_image {
            if let Some(pic) = desired.as_ref().and_then(|v| picture_for(v)) {
                if self.live.path.is_some() || self.live.handle.is_some() {
                    self.live.set_path(None, (tw, th));
                }
                self.live.set_picture(ctx, Some(pic), self.intensity);
                return;
            }
        }
        self.live.set_picture(ctx, None, self.intensity);
        self.live.set_path(desired, (tw, th));
    }

    /// Show the WSA Next Update page and close Control Center. Refreshes the
    /// manifest and local file scan unless a download is already running.
    fn open_update_page(&mut self) {
        self.update_page = true;
        self.cc_open_target = false;
        self.cc_page = CcPage::Main;
        self.cc_sub = 0.0;
        self.set_section(AppSection::WsaNext);
        if self.filesync.phase != filesync::Phase::Syncing {
            self.filesync.start_check(false);
        }
        self.update_checking = self.filesync.phase == filesync::Phase::Checking;
    }

    /// Enter the Install WSA step and start the manifest / file check.
    fn open_install_page(&mut self) {
        self.wsa_step = 3;
        self.filesync.start_check(false);
        self.filesync.list_scroll = 0.0;
    }

    /// Start downloading/updating either one file or every actionable file.
    fn start_file_sync(&mut self, only: Option<usize>) {
        if self.filesync.start_sync(only, false) && self.update_page {
            self.update_checking = false;
        }
    }

    /// Drain file-sync worker events and let Auto Update schedule background
    /// refresh / update passes.
    fn poll_filesync(&mut self, ctx: &egui::Context) {
        self.filesync.auto_update = self.auto_update;
        self.filesync.wsa_installed = self.wsa_installed;
        self.filesync.tick(ctx);
        self.update_checking =
            self.update_page && self.filesync.phase == filesync::Phase::Checking;
    }

    /// Hide the Update page and stop the Checking Update state.
    fn close_update_page(&mut self) {
        self.update_page = false;
        self.update_checking = false;
    }

    /// Clicking Update / Check Update again closes the Update page.
    fn toggle_update_page(&mut self) {
        if self.update_page {
            self.close_update_page();
        } else {
            self.open_update_page();
        }
    }

    /// Apple-style tab switch: remember the source tab, then the paint loop
    /// replays a slide+fade from it to `next`.
    fn set_section(&mut self, next: AppSection) {
        if next != self.section {
            self.section_from = self.section;
            self.section = next;
            self.section_t = 0.0;
        }
    }

    /// Drop all in-memory System Check state and cancel its worker.
    fn reset_scan(&mut self) {
        if let Some(cancel) = self.scan_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.scan_result = None;
        self.scan_progress = None;
        self.scan_rx = None;
        self.scan_checking = false;
        self.scan_restart_prompted = false;
    }

    /// Drop all in-memory bypass state and cancel the current worker.
    fn reset_sys_check(&mut self) {
        if let Some(cancel) = self.sys_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.sys_check = None;
        self.sys_progress = None;
        self.sys_check_rx = None;
        self.sys_checking = false;
        self.bypass_restart_prompted = false;
    }

    /// Back / shortcut reset: cancel both workers, clear all results + dialog.
    fn reset_setup_state(&mut self) {
        self.reset_scan();
        self.reset_sys_check();
        self.filesync.reset();
        self.dialog = DialogKind::None;
        self.dialog_t = 0.0;
        self.restart_countdown = None;
        self.restart_fired = false;
    }

    /// Start the System Check scan on a background thread.
    fn start_scan(&mut self) {
        self.reset_scan();
        self.scan_progress = Some(syscheck::ScanProgress::initial());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.scan_cancel = Some(cancel.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.scan_rx = Some(rx);
        self.scan_checking = true;
        thread::spawn(move || {
            let res = syscheck::run_scan(cancel, |p| {
                let _ = tx.send(syscheck::ScanEvent::Progress(p));
            });
            let _ = tx.send(syscheck::ScanEvent::Done(res));
        });
    }

    /// Enable the missing Windows features sequentially, then rescan.
    fn start_sys_enable(&mut self, missing: [bool; 4]) {
        self.reset_scan();
        self.scan_progress = Some(syscheck::ScanProgress::initial());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.scan_cancel = Some(cancel.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.scan_rx = Some(rx);
        self.scan_checking = true;
        thread::spawn(move || {
            let res = syscheck::enable_features_and_scan(cancel, missing, |p| {
                let _ = tx.send(syscheck::ScanEvent::Progress(p));
            });
            let _ = tx.send(syscheck::ScanEvent::Done(res));
        });
    }

    /// Start the WSA Virtualization Bypass on a background thread. Any prior
    /// result/worker is cleared first so this always rescans from the start.
    fn start_sys_check(&mut self) {
        self.reset_sys_check();
        self.sys_progress = Some(syscheck::CheckProgress::initial());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.sys_cancel = Some(cancel.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.sys_check_rx = Some(rx);
        self.sys_checking = true;
        thread::spawn(move || {
            let res = syscheck::run(cancel, |p| {
                let _ = tx.send(syscheck::CheckEvent::Progress(p));
            });
            let _ = tx.send(syscheck::CheckEvent::Done(res));
        });
    }

    /// Open the Restart Required glass dialog (registers the one-time
    /// RunOnce entry so Restart Later / Restart Now both keep it).
    fn open_restart_dialog(&mut self) {
        if self.dialog != DialogKind::RestartRequired {
            self.dialog = DialogKind::RestartRequired;
            self.dialog_t = 0.0;
            self.restart_countdown = None;
            self.restart_fired = false;
            runonce::register();
        }
    }

    /// Open the BIOS virtualization glass dialog (Close registers RunOnce).
    fn open_bios_dialog(&mut self) {
        if self.dialog == DialogKind::None {
            self.dialog = DialogKind::BiosVirtualization;
            self.dialog_t = 0.0;
            self.restart_countdown = None;
            self.restart_fired = false;
        }
    }

    /// Poll both background setup workers without blocking the paint loop.
    fn poll_sys_tasks(&mut self, ctx: &egui::Context) {
        // System Check scan / feature enable worker.
        let mut new_scan_progress: Option<syscheck::ScanProgress> = None;
        let mut scan_result: Option<syscheck::ScanResult> = None;
        let mut scan_failed = false;
        if let Some(rx) = self.scan_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(syscheck::ScanEvent::Progress(p)) => new_scan_progress = Some(p),
                    Ok(syscheck::ScanEvent::Done(res)) => {
                        scan_result = Some(res);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        scan_failed = true;
                        break;
                    }
                }
            }
        }
        if let Some(p) = new_scan_progress {
            self.scan_progress = Some(p);
        }
        if let Some(res) = scan_result {
            let need_restart = res.restart_needed;
            self.scan_result = Some(res);
            self.scan_rx = None;
            self.scan_checking = false;
            if need_restart && !self.scan_restart_prompted && self.wsa_step == 1 {
                self.scan_restart_prompted = true;
                self.open_restart_dialog();
            }
        } else if scan_failed {
            self.scan_result = Some(syscheck::failed_scan_result());
            self.scan_rx = None;
            self.scan_checking = false;
        }

        // Setup Your PC bypass worker.
        let mut new_progress: Option<syscheck::CheckProgress> = None;
        let mut check_result: Option<syscheck::CheckResult> = None;
        let mut check_failed = false;
        if let Some(rx) = self.sys_check_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(syscheck::CheckEvent::Progress(p)) => {
                        new_progress = Some(p);
                    }
                    Ok(syscheck::CheckEvent::Done(res)) => {
                        check_result = Some(res);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        check_failed = true;
                        break;
                    }
                }
            }
        }
        if let Some(p) = new_progress {
            self.sys_progress = Some(p);
        }
        if let Some(res) = check_result {
            let need_restart = res.restart_needed;
            self.sys_check = Some(res);
            self.sys_check_rx = None;
            self.sys_checking = false;
            if need_restart && !self.bypass_restart_prompted && self.wsa_step == 2 {
                self.bypass_restart_prompted = true;
                self.open_restart_dialog();
            }
        } else if check_failed {
            self.sys_check = Some(syscheck::CheckResult {
                rows: [syscheck::RowState {
                    phase: syscheck::RowPhase::Done,
                    detail: "Unknown",
                }; 6],
                restart_needed: false,
            });
            self.sys_check_rx = None;
            self.sys_checking = false;
        }

        if self.scan_checking || self.sys_checking {
            ctx.request_repaint_after(std::time::Duration::from_millis(70));
        }
    }

    /// Watch the WSA installation state while the app stays open. Installing
    /// or uninstalling WSA elsewhere automatically swaps the Installer flow
    /// and the WSA Next page without restarting the app.
    fn poll_wsa_installed(&mut self, ctx: &egui::Context) {
        const WSA_WATCH_INTERVAL: Duration = Duration::from_millis(700);
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.wsa_watch_last);
        if elapsed < WSA_WATCH_INTERVAL {
            ctx.request_repaint_after(WSA_WATCH_INTERVAL - elapsed);
            return;
        }
        self.wsa_watch_last = now;
        let installed = wsa_check::is_installed();
        if installed != self.wsa_installed {
            self.wsa_installed = installed;
            self.wsa_step = 0;
            self.update_page = false;
            self.update_checking = false;
            self.reset_setup_state();
            self.set_section(AppSection::WsaNext);
            ctx.request_repaint();
        }
        ctx.request_repaint_after(WSA_WATCH_INTERVAL);
    }

    /// Backdrop frost under `rect`: live wallpaper first (only while it is the
    /// active theme), comb theme fallback. Never let a leftover picture frost
    /// bleed onto a manual backdrop theme's cards/tabs/settings menu.
    fn frost_for(&self, rect: Rect, content: Rect) -> Option<(egui::TextureId, Rect)> {
        if self.live_on {
            if let Some(f) = self.live.frost(rect, content) {
                return Some(f);
            }
        }
        self.comb.frost(rect, content)
    }
}

impl eframe::App for HelloApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // winit only supplies ICON_SMALL from RGBA; Windows' taskbar and
        // Alt-Tab need ICON_BIG as well. Attach the ICO from the EXE resource
        // (or assets\icon.ico) as soon as the HWND exists.
        if !self.taskbar_icon_set {
            self.taskbar_icon_set = win_icon::apply();
        }
        // Keep the global glass strength / menu-glass flags in sync with UI.
        glass_set_level(self.glass_level);
        GLASS_MENU_ON.store(self.glass_menu, Ordering::Relaxed);
        // Keyboard shortcuts: 1-9 pick backdrop theme, Esc steps back / closes CC.
        // Everything is blocked while a modal glass dialog is up.
        let mut theme_picked = false;
        if self.dialog == DialogKind::None {
            ctx.input(|i| {
                let keys = [
                    egui::Key::Num1,
                    egui::Key::Num2,
                    egui::Key::Num3,
                    egui::Key::Num4,
                    egui::Key::Num5,
                    egui::Key::Num6,
                    egui::Key::Num7,
                    egui::Key::Num8,
                    egui::Key::Num9,
                ];
                for (idx, k) in keys.iter().enumerate() {
                    if i.key_pressed(*k) {
                        self.anim_style = AnimStyle::ALL[idx];
                        theme_picked = true;
                    }
                }
                // Left/Right switch app tabs (W → Apps → Advanced → About),
                // same as a two-finger trackpad swipe — see the swipe handler
                // below; both funnel through `set_section`.
                if i.key_pressed(egui::Key::ArrowRight) {
                    let idx = AppSection::ALL.iter().position(|s| *s == self.section).unwrap_or(0);
                    let next = AppSection::ALL[(idx + 1) % AppSection::ALL.len()];
                    self.set_section(next);
                } else if i.key_pressed(egui::Key::ArrowLeft) {
                    let idx = AppSection::ALL.iter().position(|s| *s == self.section).unwrap_or(0);
                    let next =
                        AppSection::ALL[(idx + AppSection::ALL.len() - 1) % AppSection::ALL.len()];
                    self.set_section(next);
                }
                if i.key_pressed(egui::Key::Escape) && self.cc_open_target {
                    if self.cc_page == CcPage::Themes {
                        self.cc_page = CcPage::Main;
                        self.cc_age = 0.0;
                    } else {
                        self.cc_open_target = false;
                    }
                }
            });
        }
        // Choosing a backdrop theme (keys / arrows) retires the live video,
        // exactly like clicking its row in the Themes page.
        if theme_picked {
            self.live_on = false;
            self.apply_wallpaper(ctx);
        }

        let now = Instant::now();
        let dt = now.duration_since(self.wave_last).as_secs_f32().clamp(0.0, 0.1);
        self.wave_last = now;
        // Advance background system-check / feature-enable workers.
        self.poll_sys_tasks(ctx);
        // Keep the Installer <-> WSA Next state in sync with WSA installs or
        // uninstalls made elsewhere while the app stays open.
        self.poll_wsa_installed(ctx);
        // Drain manifest check / download worker events.
        self.poll_filesync(ctx);

        // Modal dialog materialize animation + Restart Now countdown.
        if self.dialog != DialogKind::None {
            if self.dialog_t < 1.0 {
                self.dialog_t = (self.dialog_t + dt / 0.18).min(1.0);
            }
            if self.dialog == DialogKind::RestartRequired {
                if let Some(rem) = self.restart_countdown {
                    let next = rem - dt;
                    self.restart_countdown = Some(next.max(0.0));
                    if next <= 0.0 && !self.restart_fired {
                        self.restart_fired = true;
                        thread::spawn(syscheck::restart_pc);
                    }
                }
            }
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            self.dialog_t = 0.0;
        }

        // Two-finger trackpad swipe (left/right) = the arrow keys: switch
        // app tabs. Edge-triggered: the gesture's travel is accumulated and
        // fires exactly ONE tab change, then re-arms only after the fingers
        // come back to rest — no more rapid multi-tab skipping.
        let swipe_dx = if self.dialog == DialogKind::None {
            ctx.input(|i| i.smooth_scroll_delta.x)
        } else {
            0.0
        };
        if self.dialog != DialogKind::None {
            self.swipe_armed = true;
            self.swipe_acc = 0.0;
        } else if swipe_dx.abs() < 6.0 {
            self.swipe_armed = true;
            self.swipe_acc = 0.0;
        } else if self.swipe_armed {
            self.swipe_acc += swipe_dx;
            if self.swipe_acc.abs() >= 170.0 {
                let dir = self.swipe_acc.signum();
                self.swipe_armed = false;
                self.swipe_acc = 0.0;
                let idx = AppSection::ALL.iter().position(|s| *s == self.section).unwrap_or(0);
                let n = AppSection::ALL.len();
                let next = if dir > 0.0 {
                    AppSection::ALL[(idx + 1) % n]
                } else {
                    AppSection::ALL[(idx + n - 1) % n]
                };
                self.set_section(next);
            }
        }

        // Drive the Apple-style tab-switch animation to completion.
        if self.section_t < 1.0 {
            // Smooth ease-in-out over ~0.15 s; repaint at display rate so
            // the slide never steps at the 30 fps backdrop cadence.
            self.section_t = (self.section_t + dt / 0.15).min(1.0);
            ctx.request_repaint();
        }

        // The Speed / Intensity sliders drive the video too: speed paces the
        // decoder thread, intensity shapes every decoded frame and the PNG
        // picture wallpaper preview.
        self.live.set_controls(self.speed, self.intensity);
        self.live.set_picture_intensity(ctx, self.intensity);

        // "Wallpaper as Picture": freeze on a single frame. Once the clip has
        // delivered one frame the decoder thread is stopped, so the texture
        // keeps showing it with zero decode/CPU load. Toggling off restarts
        // playback through set_path's retry path.
        if self.still_image {
            if self.live.handle.is_some() && self.live.fresh_frame() {
                self.live.stop_thread();
            }
        } else if self.live.path.is_some() && self.live.handle.is_none() {
            let p = self.live.path.clone();
            let t = self.live.target;
            self.live.set_path(p, t);
        }

        // Auto theme changing: swap to a different random theme (backdrops
        // and the live wallpaper alike) once the interval elapses.
        if self.auto_theme {
            self.auto_timer += dt;
            if self.auto_timer >= self.auto_interval {
                self.auto_timer = 0.0;
                let n_styles = AnimStyle::ALL.len();
                let has_clips = !self.wallpapers.is_empty();
                let n = n_styles + usize::from(has_clips);
                if n > 1 {
                    // xorshift64* — randomness without an extra crate.
                    let mut r = self.rng_state;
                    r ^= r << 13;
                    r ^= r >> 7;
                    r ^= r << 17;
                    self.rng_state = r | 1;
                    let cur = if self.live_on && has_clips {
                        n_styles
                    } else {
                        self.anim_style as usize
                    };
                    // Pick uniformly from every option except the current one.
                    let mut pick = (r as usize) % (n - 1);
                    if pick >= cur {
                        pick += 1;
                    }
                    if pick >= n_styles {
                        self.live_on = true;
                    } else {
                        self.anim_style = AnimStyle::ALL[pick];
                        self.live_on = false;
                    }
                    self.apply_wallpaper(ctx);
                }
            }
        }

        // macOS Tahoe spring: the popover materializes with a soft overshoot
        // anchored at the gear (open: omega 27, zeta 0.76 / close: 34, 0.90).
        // Semi-implicit Euler diverges once a single step gets long (the old
        // 50 ms cap sat past the stability limit), which made the panel flash
        // on slower frames — long frames are now sub-stepped instead.
        let (goal, omega, zeta) = if self.cc_open_target {
            (1.0, 27.0, 0.76)
        } else {
            (0.0, 34.0, 0.90)
        };
        let steps = ((dt / 0.008).ceil() as i32).clamp(1, 16);
        let sdt = dt / steps as f32;
        for _ in 0..steps {
            let accel =
                (goal - self.cc_open) * omega * omega - self.cc_vel * 2.0 * zeta * omega;
            self.cc_vel += accel * sdt;
            self.cc_open += self.cc_vel * sdt;
        }
        // Numerical guard: a runaway step can never fling the panel around.
        self.cc_open = self.cc_open.clamp(-0.5, 1.5);
        self.cc_vel = self.cc_vel.clamp(-60.0, 60.0);
        if (self.cc_open - goal).abs() < 0.002 && self.cc_vel.abs() < 0.02 {
            self.cc_open = goal;
            self.cc_vel = 0.0;
        }
        // Row stagger clock: counts while open, freezes during close, resets
        // once the panel has fully faded away.
        if self.cc_open_target {
            self.cc_age += dt;
        } else if self.cc_open < 0.01 {
            self.cc_age = 0.0;
        }
        let sub_goal = if self.cc_page == CcPage::Themes { 1.0 } else { 0.0 };
        self.cc_sub += (sub_goal - self.cc_sub) * (1.0 - (-dt * 15.0).exp());
        if (self.cc_sub - sub_goal).abs() < 0.002 {
            self.cc_sub = sub_goal;
        }
        if (self.cc_open - goal).abs() > 0.001
            || self.cc_vel.abs() > 0.001
            || (self.cc_sub - sub_goal).abs() > 0.001
        {
            ctx.request_repaint();
        }

        let dialog_open = self.dialog != DialogKind::None;
        let pal = self.pal.clone();
        let win_cr = egui::CornerRadius::same(WIN_RADIUS as u8);
        let bar_cr = egui::CornerRadius {
            nw: WIN_RADIUS as u8,
            ne: WIN_RADIUS as u8,
            sw: 0,
            se: 0,
        };

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let rect = Rect::from_min_max(
                    Pos2::new(full.left() + SHADOW_PAD_X, full.top() + SHADOW_PAD_TOP),
                    Pos2::new(full.right() - SHADOW_PAD_X, full.bottom() - SHADOW_PAD_BOTTOM),
                );
                let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width(), BAR_H));
                let content_rect = Rect::from_min_max(Pos2::new(rect.left(), bar.bottom()), rect.max);
                // Cloned so the `ui` borrow ends here — `set_clip_rect`
                // below needs `&mut ui`, and the window outline at the end
                // must keep the window clip, not the panel clip.
                let painter = &ui.painter().clone();

                // 1) Floating macOS multi-layer drop shadow.
                paint_tahoe_shadow(painter, rect, WIN_RADIUS);

                // 2) Rounded base surface card.
                painter.rect_filled(rect, win_cr, pal.surface);

                // 3) Multi-style animated backdrop strictly BELOW the title bar.
                let target = if self.cursor_follow {
                    ctx.input(|i| i.pointer.hover_pos())
                        .filter(|p| content_rect.contains(*p))
                        .map(|p| Vec2::new(p.x - content_rect.left(), p.y - content_rect.top()))
                        .unwrap_or(self.wave_origin)
                } else {
                    Vec2::new(content_rect.width() * 0.5, content_rect.height() * 0.5)
                };
                let alpha = 1.0 - (-dt * 12.0).exp();
                self.wave_origin += (target - self.wave_origin) * alpha;
                let origin = (self.wave_origin.x, self.wave_origin.y);
                let style = comb_from_palette(
                    self.anim_style,
                    &pal,
                    origin,
                    self.intensity,
                    self.speed,
                    self.pulse_enabled,
                );
                self.comb.paint(ui, content_rect, style);

                // 3a) Live wallpaper video (decoded in Rust, no external exe)
                // plays over the comb backdrop while it is the active theme;
                // a manual backdrop theme turns playback off entirely.
                if self.live_on {
                    self.live.pump(ctx);
                    self.live.paint_into(painter, content_rect);
                }

                // Shared call-to-action interaction for the rect that carries
                // either the intro Next button or the Installer shortcut.
                // Only ONE interaction is registered, otherwise a second
                // overlapping widget steals the click and Next never fires.
                // Hit-tested before the page paints so hover feeds the draw.
                let next_active =
                    !dialog_open
                        && !self.wsa_installed
                        && !self.update_page
                        && self.section == AppSection::WsaNext
                        && self.section_t >= 0.999
                        && self.wsa_step == 0;
                let installer_active = !dialog_open
                    && !self.wsa_installed
                    && matches!(
                        self.section,
                        AppSection::Apps | AppSection::AdvancedSettings
                    )
                    && self.section_t >= 0.999;
                let step1_cta_ready = !dialog_open
                    && !self.wsa_installed
                    && !self.update_page
                    && self.section == AppSection::WsaNext
                    && self.section_t >= 0.999
                    && self.wsa_step == 1
                    && !self.scan_checking
                    && self.scan_result.is_some();
                let step2_cta_ready = !dialog_open
                    && !self.wsa_installed
                    && !self.update_page
                    && self.section == AppSection::WsaNext
                    && self.section_t >= 0.999
                    && self.wsa_step == 2
                    && !self.sys_checking
                    && self.sys_check.is_some();
                let cta_resp =
                    if next_active || installer_active || step1_cta_ready || step2_cta_ready {
                        Some(ui.interact(
                            wsa_next_rect(content_rect),
                            ui.id().with("wsa-cta"),
                            Sense::click(),
                        ))
                    } else {
                        None
                    };
                let cta_hover = cta_resp.as_ref().is_some_and(|r| r.hovered());
                let cta_clicked = cta_resp.as_ref().is_some_and(|r| r.clicked());
                let next_hover = next_active && cta_hover;
                let installer_hover = installer_active && cta_hover;
                let step_cta_hover = if self.wsa_step == 1 {
                    step1_cta_ready && cta_hover
                } else if self.wsa_step == 2 {
                    step2_cta_ready && cta_hover
                } else {
                    next_hover
                };
                if cta_hover {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }

                // Texture ids for the About page's real PNG link icons.
                let about_link_icons: [Option<egui::TextureId>; 4] = [
                    self.link_tex[0].as_ref().map(|t| t.id()),
                    self.link_tex[1].as_ref().map(|t| t.id()),
                    self.link_tex[2].as_ref().map(|t| t.id()),
                    // Website uses a vector globe glyph (see paint_icon_globe).
                    None,
                ];
                let sys_time = ctx.input(|i| i.time) as f32;

                // 3b) Active app section view (WSA Next shows the setup flow).
                // Apple-style tab switch: smooth ease-in-out over ~0.15 s.
                {
                    let e = section_ease(self.section_t);
                    let idx_of = |s: AppSection| {
                        AppSection::ALL.iter().position(|x| *x == s).unwrap_or(0) as f32
                    };
                    let cur = idx_of(self.section);
                    let prev = idx_of(self.section_from);
                    let dir = if cur >= prev { 1.0 } else { -1.0 };
                    let slide = 30.0_f32;
                    // Backdrop frost resolver for the card's glass body.
                    let frost = |r: Rect| self.frost_for(r, content_rect);
                    let paint_one =
                        |ui: &mut egui::Ui, sec: AppSection, off: Vec2, a: f32| match sec {
                            AppSection::WsaNext => {
                                if self.update_page {
                                    paint_status_page(
                                        None,
                                        painter,
                                        content_rect,
                                        off,
                                        a,
                                        self.icon_tex.as_ref().map(|t| t.id()),
                                        &frost,
                                        "WSA Next Update",
                                        StatusBody::Empty,
                                    );
                                } else if !self.wsa_installed {
                                    paint_wsa_intro(
                                        painter,
                                        content_rect,
                                        off,
                                        a,
                                        self.wsa_step,
                                        self.anim_style.accent(),
                                        self.icon_tex.as_ref().map(|t| t.id()),
                                        &frost,
                                        step_cta_hover,
                                        self.scan_result.as_ref(),
                                        self.scan_progress.as_ref(),
                                        self.scan_checking,
                                        self.sys_check.as_ref(),
                                        self.sys_progress.as_ref(),
                                        self.sys_checking,
                                        sys_time,
                                    );
                                } else {
                                    paint_section_card(
                                        painter,
                                        content_rect,
                                        "WSA Next",
                                        "",
                                        &[],
                                        off,
                                        a,
                                        &frost,
                                    );
                                }
                            }
                            AppSection::Apps => {
                                if self.wsa_installed {
                                    paint_section_card(
                                        painter,
                                        content_rect,
                                        "Apps",
                                        "Installed Android packages & launcher will appear here.",
                                        &[],
                                        off,
                                        a,
                                        &frost,
                                    );
                                } else {
                                    paint_wsa_not_installed(
                                        painter,
                                        content_rect,
                                        off,
                                        a,
                                        self.icon_tex.as_ref().map(|t| t.id()),
                                        self.anim_style.accent(),
                                        &frost,
                                        installer_hover,
                                    );
                                }
                            }
                            AppSection::AdvancedSettings => {
                                if self.wsa_installed {
                                    paint_wsa_home(
                                        ui,
                                        painter,
                                        content_rect,
                                        off,
                                        a,
                                        &frost,
                                    );
                                } else {
                                    paint_wsa_not_installed(
                                        painter,
                                        content_rect,
                                        off,
                                        a,
                                        self.icon_tex.as_ref().map(|t| t.id()),
                                        self.anim_style.accent(),
                                        &frost,
                                        installer_hover,
                                    );
                                }
                            }
                            AppSection::About => paint_about(
                                ui,
                                painter,
                                content_rect,
                                off,
                                a,
                                self.icon_tex.as_ref().map(|t| t.id()),
                                &frost,
                                about_link_icons,
                            ),
                        };
                    if self.section_t < 1.0 && self.section_from != self.section {
                        // Outgoing page fades faster than the incoming one so
                        // the two layouts don't visibly double-expose.
                        let a_out = (1.0 - e).powi(2);
                        paint_one(
                            ui,
                            self.section_from,
                            Vec2::new(-dir * slide * e, 0.0),
                            a_out,
                        );
                        paint_one(
                            ui,
                            self.section,
                            Vec2::new(dir * slide * (1.0 - e), 0.0),
                            e,
                        );
                    } else {
                        paint_one(ui, self.section, Vec2::ZERO, 1.0);
                    }
                }

                // Advance the setup flow: Intro -> System Check.
                if cta_clicked && next_active {
                    self.wsa_step = 1;
                    self.start_scan();
                }
                // System Check CTA: BIOS dialog / enable features / Next.
                if cta_clicked && step1_cta_ready {
                    let info = self
                        .scan_result
                        .as_ref()
                        .map(|r| (r.bios_disabled, r.missing_features, r.missing));
                    if let Some((bios_disabled, missing_features, missing)) = info {
                        if bios_disabled {
                            self.open_bios_dialog();
                        } else if missing_features {
                            self.start_sys_enable(missing);
                        } else {
                            self.wsa_step = 2;
                            self.start_sys_check();
                        }
                    }
                }
                // Setup Your PC CTA: continue to the empty "Install WSA" page.
                if cta_clicked && step2_cta_ready {
                    self.wsa_step = 3;
                }

                // Installer shortcut from Apps / Advanced Settings jumps to
                // the WSA Next Installer tab (intro flow, starting at step 0).
                if cta_clicked && installer_active {
                    self.update_page = false;
                    self.update_checking = false;
                    self.reset_setup_state();
                    self.wsa_step = 0;
                    self.set_section(AppSection::WsaNext);
                }

                // "Made with <heart> by MR CYBER" footer on every tab.
                paint_made_with_footer(
                    painter,
                    content_rect.center().x,
                    content_rect.bottom() - 60.0,
                    1.0,
                );

                // 3b) Bottom floating macOS segmented pill for section navigation.
                // Width matches the 460 px requirements card ("Windows 10 or
                // Windows 11") so both cards share the same left/right edges.
                let seg_widths = [126.0_f32, 82.0_f32, 142.0_f32, 102.0_f32];
                let seg_h = 26.0_f32;
                let pad_x = 4.0_f32;
                let pad_y = 3.0_f32;
                let pill_w: f32 = seg_widths.iter().sum::<f32>() + pad_x * 2.0;
                let pill_h = seg_h + pad_y * 2.0;
                let pill_center = Pos2::new(content_rect.center().x, content_rect.bottom() - 28.0);
                let pill = Rect::from_center_size(pill_center, Vec2::new(pill_w, pill_h));
                let pill_cr = egui::CornerRadius::same(16);
                paint_glass(
                    painter,
                    pill,
                    pill_cr,
                    self.frost_for(pill, content_rect),
                    0x1C1C1E,
                    0.46,
                    1.0,
                    1.0,
                );
                // Sliding active-pill highlight: eases from the old segment
                // to the new one with the same tab-switch animation.
                {
                    let se = section_ease(self.section_t);
                    let seg_left = |i: usize| {
                        pill.left() + pad_x + seg_widths[..i].iter().sum::<f32>()
                    };
                    let i_from = AppSection::ALL
                        .iter()
                        .position(|s| *s == self.section_from)
                        .unwrap_or(0);
                    let i_to = AppSection::ALL
                        .iter()
                        .position(|s| *s == self.section)
                        .unwrap_or(0);
                    let hx = seg_left(i_from) + (seg_left(i_to) - seg_left(i_from)) * se;
                    let hw = seg_widths[i_from] + (seg_widths[i_to] - seg_widths[i_from]) * se;
                    let hi = Rect::from_min_size(
                        Pos2::new(hx, pill.top() + pad_y),
                        Vec2::new(hw, seg_h),
                    );
                    let hi_cr = egui::CornerRadius::same(13);
                    paint_glass(
                        painter,
                        hi,
                        hi_cr,
                        self.frost_for(hi, content_rect),
                        0xFFB95F,
                        0.24,
                        1.0,
                        0.0,
                    );
                }
                let mut sx = pill.left() + pad_x;
                for (idx, sec) in AppSection::ALL.iter().enumerate() {
                    let sw = seg_widths[idx];
                    let seg_rect = Rect::from_min_size(
                        Pos2::new(sx, pill.top() + pad_y),
                        Vec2::new(sw, seg_h),
                    );
                    sx += sw;
                    let resp = ui.interact(
                        seg_rect,
                        ui.id().with(("app-section-seg", idx)),
                        Sense::click(),
                    );
                    let active = *sec == self.section;
                    if !active && resp.hovered() {
                        painter.rect_filled(
                            seg_rect,
                            egui::CornerRadius::same(13),
                            rgba(0xFFFFFF, 0.06),
                        );
                    }
                    let txt_color = if active {
                        rgb(0xFFD599)
                    } else if resp.hovered() {
                        rgb(0xE0DCD6)
                    } else {
                        rgb(0x9A9691)
                    };
                    painter.text(
                        seg_rect.center(),
                        Align2::CENTER_CENTER,
                        sec.label(self.wsa_installed, self.update_page),
                        font(11.5, if active { Weight::SemiBold } else { Weight::Medium }),
                        txt_color,
                    );
                    if resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() && !dialog_open {
                        self.set_section(*sec);
                    }
                }

                // 4) Solid dark/black macOS title bar (no animation behind it).
                painter.rect_filled(bar, bar_cr, rgb(0x1C1C1E));
                painter.line_segment(
                    [
                        Pos2::new(bar.left() + WIN_RADIUS, bar.top() + 1.0),
                        Pos2::new(bar.right() - WIN_RADIUS, bar.top() + 1.0),
                    ],
                    Stroke::new(1.0_f32, rgba(0xFFFFFF, 0.08)),
                );
                painter.line_segment(
                    [
                        Pos2::new(bar.left() + 1.0, bar.bottom()),
                        Pos2::new(bar.right() - 1.0, bar.bottom()),
                    ],
                    Stroke::new(1.0_f32, rgb(0x0A0A0C)),
                );

                // 4b) macOS-style back button, left of the traffic lights —
                // every back operation in the app routes through here.
                let back_c = Pos2::new(bar.left() + 20.0, bar.center().y);
                let back_rect = Rect::from_center_size(back_c, Vec2::new(26.0, 26.0));
                let back_resp = ui.interact(back_rect, ui.id().with("win-back"), Sense::click());
                let can_back = !dialog_open
                    && ((self.cc_open_target && self.cc_page == CcPage::Themes)
                        || self.update_page
                        || (!self.wsa_installed && self.wsa_step > 0));
                let back_a = if !can_back {
                    0.42
                } else if back_resp.is_pointer_button_down_on() {
                    1.0
                } else if back_resp.hovered() {
                    0.90
                } else {
                    0.70
                };
                if can_back && back_resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                painter.circle_filled(back_c, 9.5, with_alpha(rgba(0xFFFFFF, 0.10), back_a));
                painter.circle_stroke(
                    back_c,
                    9.5,
                    Stroke::new(0.6_f32, with_alpha(rgba(0xFFFFFF, 0.18), back_a)),
                );
                let back_chev = Stroke::new(1.6_f32, with_alpha(rgb(0xE8E8EA), back_a));
                painter.line_segment(
                    [back_c + Vec2::new(2.6, -4.6), back_c + Vec2::new(-1.6, 0.0)],
                    back_chev,
                );
                painter.line_segment(
                    [back_c + Vec2::new(-1.6, 0.0), back_c + Vec2::new(2.6, 4.6)],
                    back_chev,
                );
                if can_back && back_resp.clicked() {
                    if self.cc_open_target && self.cc_page == CcPage::Themes {
                        self.cc_page = CcPage::Main;
                        self.cc_age = 0.0;
                    } else if self.update_page {
                        // Leave the Update placeholder back to the current
                        // first-tab page (Installer flow or WSA Next).
                        self.update_page = false;
                        self.update_checking = false;
                    } else if !self.wsa_installed && self.wsa_step > 0 {
                        // Back resets both scan/operation states so the next
                        // Next press rescans from the beginning.
                        self.wsa_step = 0;
                        self.reset_setup_state();
                    }
                }

                // 5) Real macOS matte traffic lights (no glow/halo/pill).
                let controls: [(&str, Color32, Color32); 3] = [
                    ("win-close", Color32::from_rgb(0xFF, 0x5F, 0x57), Color32::from_rgb(0xD4, 0x40, 0x38)),
                    ("win-min", Color32::from_rgb(0xFE, 0xBC, 0x2E), Color32::from_rgb(0xCF, 0x95, 0x1C)),
                    ("win-max", Color32::from_rgb(0x28, 0xC8, 0x40), Color32::from_rgb(0x1B, 0x9F, 0x2E)),
                ];
                // Shifted right so the back button fits to their left.
                let first_x = bar.left() + 46.0;
                let dot_step = 20.0;
                let dot_r = 6.0;
                let mut hits: [Option<Rect>; 3] = [None, None, None];
                let mut resps = Vec::with_capacity(3);
                for (i, (name, _, _)) in controls.iter().enumerate() {
                    let center = Pos2::new(first_x + dot_step * i as f32, bar.center().y);
                    let hit = Rect::from_center_size(center, Vec2::new(18.0, 22.0));
                    resps.push(ui.interact(hit, ui.id().with(*name), Sense::click()));
                    hits[i] = Some(hit);
                }
                let group_hover = resps.iter().any(|r| r.hovered());

                for (i, (_, color, border_color)) in controls.iter().enumerate() {
                    let center = Pos2::new(first_x + dot_step * i as f32, bar.center().y);
                    let resp = &resps[i];
                    let fill = if resp.is_pointer_button_down_on() {
                        tint(*color, rgba(0x000000, 0.16))
                    } else {
                        *color
                    };
                    painter.circle_filled(center, dot_r, fill);
                    painter.circle_stroke(center, dot_r, Stroke::new(0.6_f32, *border_color));
                    if group_hover {
                        let glyph_color = rgba(0x000000, if resp.hovered() { 0.72 } else { 0.55 });
                        let glyph_stroke = Stroke::new(1.25_f32, glyph_color);
                        match i {
                            0 => {
                                let r = 2.5;
                                painter.line_segment(
                                    [center + Vec2::new(-r, -r), center + Vec2::new(r, r)],
                                    glyph_stroke,
                                );
                                painter.line_segment(
                                    [center + Vec2::new(-r, r), center + Vec2::new(r, -r)],
                                    glyph_stroke,
                                );
                            }
                            1 => {
                                let r = 3.0;
                                painter.line_segment(
                                    [center + Vec2::new(-r, 0.0), center + Vec2::new(r, 0.0)],
                                    glyph_stroke,
                                );
                            }
                            _ => {
                                let d = 2.5;
                                let top_right = vec![
                                    center + Vec2::new(-0.3, -d),
                                    center + Vec2::new(d, -d),
                                    center + Vec2::new(d, 0.3),
                                ];
                                let bot_left = vec![
                                    center + Vec2::new(0.3, d),
                                    center + Vec2::new(-d, d),
                                    center + Vec2::new(-d, -0.3),
                                ];
                                painter.add(egui::Shape::convex_polygon(
                                    top_right,
                                    glyph_color,
                                    Stroke::NONE,
                                ));
                                painter.add(egui::Shape::convex_polygon(
                                    bot_left,
                                    glyph_color,
                                    Stroke::NONE,
                                ));
                            }
                        }
                    }
                    if resp.clicked() && !dialog_open {
                        match i {
                            0 => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                            1 => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                            _ => {}
                        }
                    }
                }

                // 6) Centered title in bundled Inter SemiBold with macOS tracking.
                let mut title_job = egui::text::LayoutJob::default();
                title_job.append(
                    APP_NAME,
                    0.0,
                    egui::TextFormat {
                        font_id: font(13.0, Weight::SemiBold),
                        color: rgb(0xE8E8EA),
                        extra_letter_spacing: -0.15,
                        ..Default::default()
                    },
                );
                let title_galley = painter.layout_job(title_job);
                let title_pos = Pos2::new(
                    (rect.center().x - title_galley.size().x * 0.5).round(),
                    (bar.center().y - title_galley.size().y * 0.5).round(),
                );
                painter.galley(title_pos, title_galley, rgb(0xE8E8EA));

                // 6b) macOS-style Update button left of the Settings gear.
                // Hidden while Auto Update handles updates in the background;
                // otherwise clicking swaps the label to "Checking Update..."
                // and shows the placeholder WSA Next Update page. Its pill
                // width hugs the icon + current label.
                if !self.auto_update {
                    let update_label = if self.update_checking {
                        "Checking Update..."
                    } else {
                        "Update"
                    };
                    let update_font = font(11.0, Weight::Medium);
                    let update_text_w = painter
                        .layout_no_wrap(
                            update_label.to_owned(),
                            update_font.clone(),
                            Color32::WHITE,
                        )
                        .size()
                        .x;
                    let update_w = (update_text_w + 37.0).max(70.0);
                    let update_right = bar.right() - 44.0;
                    let update_rect = Rect::from_min_max(
                        Pos2::new(update_right - update_w, bar.center().y - 12.0),
                        Pos2::new(update_right, bar.center().y + 12.0),
                    );
                    let update_resp =
                        ui.interact(update_rect, ui.id().with("win-update"), Sense::click());
                    let update_active = self.update_page;
                    let update_hover = update_resp.hovered();
                    if update_active || update_hover {
                        painter.rect_filled(
                            update_rect,
                            egui::CornerRadius::same(7),
                            if update_active {
                                rgba(0xFFB95F, 0.16)
                            } else {
                                rgba(0xFFFFFF, 0.08)
                            },
                        );
                        if update_active {
                            painter.rect_stroke(
                                update_rect,
                                egui::CornerRadius::same(7),
                                Stroke::new(1.0_f32, rgba(0xFFB95F, 0.35)),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                    let update_color = if update_active {
                        rgb(0xFFB95F)
                    } else if update_hover {
                        rgb(0xE8E8EA)
                    } else {
                        rgb(0xA8A4A0)
                    };
                    let update_phase = if self.update_checking {
                        ctx.request_repaint_after(Duration::from_millis(16));
                        let t = ctx.input(|i| i.time);
                        Some((t * 1.15).rem_euclid(1.0) as f32)
                    } else {
                        None
                    };
                    paint_update_icon(
                        painter,
                        Pos2::new(update_rect.left() + 16.0, update_rect.center().y),
                        5.3,
                        update_color,
                        update_phase,
                    );
                    glass_text(
                        painter,
                        Pos2::new(update_rect.left() + 27.0, update_rect.center().y),
                        Align2::LEFT_CENTER,
                        update_label,
                        update_font,
                        update_color,
                        1.0,
                    );
                    if update_hover {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if update_resp.clicked() && !dialog_open {
                        self.toggle_update_page();
                    }
                }

                // 7) Right-side vector Settings gear button (opens Control Center).
                let gear_center = Pos2::new(bar.right() - 22.0, bar.center().y);
                let gear_rect = Rect::from_center_size(gear_center, Vec2::new(28.0, 26.0));
                let gear_resp = ui.interact(gear_rect, ui.id().with("win-settings-gear"), Sense::click());
                let gear_active = self.cc_open_target;
                if gear_active || gear_resp.hovered() {
                    painter.rect_filled(
                        gear_rect,
                        egui::CornerRadius::same(7),
                        if gear_active {
                            rgba(0xFFB95F, 0.16)
                        } else {
                            rgba(0xFFFFFF, 0.08)
                        },
                    );
                    if gear_active {
                        painter.rect_stroke(
                            gear_rect,
                            egui::CornerRadius::same(7),
                            Stroke::new(1.0_f32, rgba(0xFFB95F, 0.35)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }
                let gear_color = if gear_active {
                    rgb(0xFFB95F)
                } else if gear_resp.hovered() {
                    rgb(0xE8E8EA)
                } else {
                    rgb(0xA8A4A0)
                };
                paint_gear_icon(
                    painter,
                    gear_center,
                    7.2,
                    self.cc_open * (PI * 0.25),
                    gear_color,
                );
                if gear_resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if gear_resp.clicked() && !dialog_open {
                    self.cc_open_target = !self.cc_open_target;
                    if self.cc_open_target {
                        // Re-discover videos dropped into assets\wallpaper.
                        self.rescan_wallpapers(ctx);
                    } else {
                        self.cc_page = CcPage::Main;
                    }
                }

                // 7b) Liquid Glass macOS Control Center popover, materialized
                // with the researched spring "bento" anchored at the gear.
                let mut cc_rect: Option<Rect> = None;
                if self.cc_open > 0.001 && !dialog_open {
                    let a_raw = self.cc_open;
                    let a = a_raw.clamp(0.0, 1.0);
                    let alpha = 1.0 - (1.0 - a).powi(3);
                    let s = 0.86 + 0.14 * a_raw.clamp(0.0, 1.05);
                    let off = Vec2::new(0.0, -8.0 * (1.0 - a));
                    let panel_w = 256.0_f32;
                    let main_h = 268.0_f32;
                    let themes_h = 413.0_f32;
                    let panel_h = main_h + (themes_h - main_h) * self.cc_sub;
                    let panel_base = Rect::from_min_size(
                        Pos2::new(rect.right() - panel_w - 10.0, bar.bottom() + 8.0),
                        Vec2::new(panel_w, panel_h),
                    );
                    let map = |r: Rect| scale_about(r, gear_center, s, off);
                    let map_p = |p: Pos2| gear_center + (p - gear_center) * s + off;
                    let panel = map(panel_base);
                    cc_rect = Some(panel);

                    // No popover layer may ever paint outside the rounded
                    // window card (the old glass sheen spilled past corners).
                    // `with_clip_rect` returns an owned Painter — re-bind it
                    // as a reference so every downstream call keeps taking
                    // `&Painter`.
                    let painter = &painter.with_clip_rect(rect);

                    // Light 10% dim over the content while the panel is up.
                    painter.rect_filled(
                        content_rect,
                        egui::CornerRadius {
                            nw: 0,
                            ne: 0,
                            sw: WIN_RADIUS as u8,
                            se: WIN_RADIUS as u8,
                        },
                        with_alpha(rgba(0x0E0E14, 0.10), a),
                    );

                    // Soft floating Control Center drop shadow.
                    for (spread, dy, sa) in [(14.0, 9.0, 0.15), (7.0, 5.0, 0.19), (2.5, 2.0, 0.25)] {
                        painter.rect_filled(
                            panel.expand(spread).translate(Vec2::new(0.0, dy)),
                            egui::CornerRadius::same((16.0 + spread * 0.5) as u8),
                            with_alpha(rgba(0x000000, sa), alpha),
                        );
                    }

                    // Page content — and every hit-test inside it — stays
                    // clipped to the popover card itself.
                    ui.set_clip_rect(panel);
                    let painter = &painter.with_clip_rect(panel);

                    // Settings card: flat near-black by default; when the
                    // "Glass in Settings" option is ON the whole popover
                    // uses the same glassic pane as the rest of the UI.
                    let panel_cr = egui::CornerRadius::same(16);
                    if self.glass_menu {
                        paint_glass(
                            painter,
                            panel,
                            panel_cr,
                            self.frost_for(panel, content_rect),
                            0x5A3B12,
                            0.42,
                            alpha,
                            1.0,
                        );
                    } else {
                        painter.rect_filled(
                            panel,
                            panel_cr,
                            with_alpha(rgba(0x18181B, 0.95), alpha),
                        );
                        painter.rect_stroke(
                            panel,
                            panel_cr,
                            Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.10), alpha)),
                            egui::StrokeKind::Inside,
                        );
                    }

                    // The fixed-height main page scrolls under the wheel;
                    // sub-pages (Themes) size to their own content instead.
                    if self.cc_page == CcPage::Main {
                        let over_panel = ctx
                            .input(|i| i.pointer.hover_pos())
                            .is_some_and(|p| panel.contains(p));
                        if over_panel {
                            // Positive delta moves content down → scroll back.
                            let dy = ctx.input(|i| i.smooth_scroll_delta.y);
                            if dy != 0.0 {
                                self.cc_scroll = (self.cc_scroll - dy).clamp(0.0, self.cc_max);
                            }
                        }
                    }

                    // Render either Main Settings or Themes sub-page with cross-fade.
                    if self.cc_sub < 0.5 {
                        let pa = alpha * (1.0 - self.cc_sub * 2.0).clamp(0.0, 1.0);
                        let inner_x = panel_base.left() + 12.0;
                        let inner_w = panel_base.width() - 24.0;
                        let tile_cr = egui::CornerRadius::same(11);
                        let acc = self.anim_style.accent();
                        // Fixed-height page: rows scroll beneath the wheel.
                        self.cc_scroll = self.cc_scroll.min(self.cc_max);
                        let mut y = panel_base.top() + 10.0 - self.cc_scroll;

                        // Row 0 — header
                        let g0 = tile_grow(self.cc_age, 0).clamp(0.0, 1.0);
                        glass_text(
                            painter,
                            map_p(Pos2::new(inner_x + 2.0, y + 11.0)),
                            Align2::LEFT_CENTER,
                            "Settings",
                            font(12.5, Weight::SemiBold),
                            rgb(0xE8E8EA),
                            pa * g0,
                        );
                        painter.text(
                            map_p(Pos2::new(panel_base.right() - 14.0, y + 11.0)),
                            Align2::RIGHT_CENTER,
                            "v1.2",
                            font(10.5, Weight::Medium),
                            with_alpha(rgb(0x9A9691), pa * g0),
                        );
                        y += 32.0;

                        // Row 1 — connectivity module: Cursor / Pulse / Theme.
                        let g1 = tile_grow(self.cc_age, 1).clamp(0.0, 1.0);
                        let conn = Rect::from_min_size(
                            Pos2::new(inner_x, y),
                            Vec2::new(inner_w, 46.0),
                        );
                        let conn_g = grow_rect(conn, g1);
                        let conn_r = map(conn_g);
                        paint_glass_tile(painter, conn_r, tile_cr, content_rect, None, pa * g1);
                        let cell_w = (inner_w - 16.0) / 3.0;
                        for idx in 0..3 {
                            let cell = Rect::from_min_size(
                                Pos2::new(
                                    conn_g.left() + 8.0 + cell_w * idx as f32,
                                    conn_g.top() + 5.0,
                                ),
                                Vec2::new(cell_w, 36.0),
                            );
                            let cell_r = map(cell);
                            let resp = ui.interact(
                                cell_r,
                                ui.id().with(("cc-cell", idx)),
                                Sense::click(),
                            );
                            let (on, name): (bool, String) = match idx {
                                0 => (self.cursor_follow, "Cursor".to_string()),
                                1 => (self.pulse_enabled, "Pulse".to_string()),
                                _ => {
                                    // Applied theme: live/PNG wallpaper clip name
                                    // while a clip is active, else manual theme.
                                    let name = if self.live_on {
                                        self.wallpapers
                                            .get(self.wall_sel)
                                            .and_then(|p| p.file_stem())
                                            .and_then(|s| s.to_str())
                                            .map(|s| truncate_label(s, 10))
                                            .unwrap_or_else(|| "Live Wall…".to_string())
                                    } else {
                                        truncate_label(self.anim_style.label(), 10)
                                    };
                                    (true, name)
                                }
                            };
                            let cell_a = pa * g1;
                            if resp.hovered() {
                                painter.rect_filled(
                                    cell_r,
                                    egui::CornerRadius::same(8),
                                    with_alpha(rgba(0xFFFFFF, 0.07), cell_a),
                                );
                            }
                            if resp.hovered() && cell_a > 0.5 {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() && cell_a > 0.5 {
                                match idx {
                                    0 => self.cursor_follow = !self.cursor_follow,
                                    1 => self.pulse_enabled = !self.pulse_enabled,
                                    _ => {
                                        self.cc_page = CcPage::Themes;
                                        self.cc_age = 0.0;
                                    }
                                }
                            }
                            let icon_col = with_alpha(if on { acc } else { rgb(0x8A8783) }, cell_a);
                            let c_c = Pos2::new(cell.center().x, cell.top() + 13.0);
                            match idx {
                                0 => paint_icon_crosshair(painter, map_p(c_c), 5.0, icon_col),
                                1 => paint_icon_wave(painter, map_p(c_c), 5.6, icon_col),
                                _ => paint_icon_theme(painter, map_p(c_c), 5.2, icon_col),
                            }
                            glass_text(
                                painter,
                                map_p(Pos2::new(cell.center().x, cell.top() + 29.0)),
                                Align2::CENTER_CENTER,
                                &name,
                                font(9.5, Weight::SemiBold),
                                if on { rgb(0xEDE6DD) } else { rgb(0x8A8783) },
                                cell_a,
                            );
                        }
                        y += 54.0;

                        // Row 2 — Intensity capsule slider with sun glyph.
                        let g2 = tile_grow(self.cc_age, 2).clamp(0.0, 1.0);
                        let int_r = map(grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 50.0)),
                            g2,
                        ));
                        paint_glass_tile(painter, int_r, tile_cr, content_rect, None, pa * g2);
                        let int_txt = format!("{}%", (self.intensity * 100.0).round() as i32);
                        paint_cc_slider(
                            ui,
                            "cc-intensity",
                            int_r,
                            "Intensity",
                            &int_txt,
                            &mut self.intensity,
                            0.0,
                            1.50,
                            pa * g2,
                            SliderIcon::Sun,
                        );
                        y += 58.0;

                        // Row 3 — Speed capsule slider with speedometer glyph.
                        let g3 = tile_grow(self.cc_age, 3).clamp(0.0, 1.0);
                        let spd_r = map(grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 50.0)),
                            g3,
                        ));
                        paint_glass_tile(painter, spd_r, tile_cr, content_rect, None, pa * g3);
                        let spd_txt = format!("{:.1}x", self.speed);
                        paint_cc_slider(
                            ui,
                            "cc-speed",
                            spd_r,
                            "Speed",
                            &spd_txt,
                            &mut self.speed,
                            0.25,
                            2.50,
                            pa * g3,
                            SliderIcon::Speed,
                        );
                        y += 58.0;

                        // Row 4 — Now Playing tile for the live wallpaper.
                        let g4 = tile_grow(self.cc_age, 4).clamp(0.0, 1.0);
                        let np_g = grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 46.0)),
                            g4,
                        );
                        let np_r = map(np_g);
                        let np_a = pa * g4;
                        paint_glass_tile(painter, np_r, tile_cr, content_rect, None, np_a);
                        let np_resp = ui.interact(np_r, ui.id().with("cc-now-playing"), Sense::click());
                        if np_resp.hovered() && np_a > 0.5 {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if np_resp.clicked() && np_a > 0.5 {
                            self.cc_page = CcPage::Themes;
                            self.cc_age = 0.0;
                        }
                        let (title, sub) = if !self.live_on {
                            (
                                self.anim_style.label().to_string(),
                                "Backdrop theme".to_string(),
                            )
                        } else {
                            match self
                                .wallpapers
                                .get(self.wall_sel)
                                .and_then(|p| p.file_stem())
                                .and_then(|s| s.to_str())
                            {
                                Some(stem) => (
                                    truncate_label(stem, 18),
                                    if self.live.tex.is_some() {
                                        "Live wallpaper".to_string()
                                    } else {
                                        "Loading…".to_string()
                                    },
                                ),
                                None => (
                                    self.anim_style.label().to_string(),
                                    "Drop videos in assets/wallpaper".to_string(),
                                ),
                            }
                        };
                        let icon_c = Pos2::new(np_g.left() + 22.0, np_g.center().y);
                        painter.circle_filled(
                            map_p(icon_c),
                            13.0,
                            with_alpha(acc, 0.22 * np_a),
                        );
                        paint_icon_play(painter, map_p(icon_c), 7.5, with_alpha(acc, np_a));
                        glass_text(
                            painter,
                            map_p(Pos2::new(np_g.left() + 42.0, np_g.center().y - 7.0)),
                            Align2::LEFT_CENTER,
                            &title,
                            font(11.5, Weight::SemiBold),
                            rgb(0xEDE6DD),
                            np_a,
                        );
                        glass_text(
                            painter,
                            map_p(Pos2::new(np_g.left() + 42.0, np_g.center().y + 8.0)),
                            Align2::LEFT_CENTER,
                            &sub,
                            font(10.0, Weight::Regular),
                            rgb(0x9A9691),
                            np_a,
                        );

                        // Row 5 — Auto theme changing: toggle switch, with
                        // the adjustable interval right below it.
                        y += 54.0;
                        let g5 = tile_grow(self.cc_age, 5).clamp(0.0, 1.0);
                        let at_g = grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 46.0)),
                            g5,
                        );
                        let at_r = map(at_g);
                        let at_a = pa * g5;
                        paint_glass_tile(painter, at_r, tile_cr, content_rect, None, at_a);
                        let at_resp =
                            ui.interact(at_r, ui.id().with("cc-auto-theme"), Sense::click());
                        if at_resp.hovered() && at_a > 0.5 {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if at_resp.clicked() && at_a > 0.5 {
                            self.auto_theme = !self.auto_theme;
                            self.auto_timer = 0.0;
                        }
                        glass_text(
                            painter,
                            map_p(Pos2::new(at_g.left() + 12.0, at_g.center().y - 6.0)),
                            Align2::LEFT_CENTER,
                            "Auto Theme",
                            font(11.0, Weight::SemiBold),
                            rgb(0xEDE6DD),
                            at_a,
                        );
                        glass_text(
                            painter,
                            map_p(Pos2::new(at_g.left() + 12.0, at_g.center().y + 8.0)),
                            Align2::LEFT_CENTER,
                            "Random theme on a timer",
                            font(9.5, Weight::Regular),
                            if self.auto_theme {
                                rgb(0xC9C5BF)
                            } else {
                                rgb(0x8A8783)
                            },
                            at_a,
                        );
                        // macOS-style switch at the right edge.
                        let sw = Rect::from_center_size(
                            Pos2::new(at_g.right() - 24.0, at_g.center().y),
                            Vec2::new(38.0, 22.0),
                        );
                        let sw_r = map(sw);
                        painter.rect_filled(
                            sw_r,
                            egui::CornerRadius::same(11),
                            with_alpha(
                                if self.auto_theme {
                                    rgba(0xFFB95F, 0.95)
                                } else {
                                    rgba(0x55555C, 0.90)
                                },
                                at_a,
                            ),
                        );
                        let knob_x = if self.auto_theme {
                            sw_r.right() - 11.0
                        } else {
                            sw_r.left() + 11.0
                        };
                        painter.circle_filled(
                            Pos2::new(knob_x, sw_r.center().y),
                            8.5,
                            with_alpha(rgb(0xF5F2EE), at_a),
                        );

                        if self.auto_theme {
                            y += 54.0;
                            let g6 = tile_grow(self.cc_age, 6).clamp(0.0, 1.0);
                            let iv_g = grow_rect(
                                Rect::from_min_size(
                                    Pos2::new(inner_x, y),
                                    Vec2::new(inner_w, 50.0),
                                ),
                                g6,
                            );
                            let iv_r = map(iv_g);
                            paint_glass_tile(painter, iv_r, tile_cr, content_rect, None, pa * g6);
                            let iv_txt = if self.auto_interval < 60.0 {
                                format!("{}s", self.auto_interval.round() as i32)
                            } else {
                                format!("{:.1}m", self.auto_interval / 60.0)
                            };
                            paint_cc_slider(
                                ui,
                                "cc-auto-interval",
                                iv_r,
                                "Every",
                                &iv_txt,
                                &mut self.auto_interval,
                                15.0,
                                600.0,
                                pa * g6,
                                SliderIcon::Speed,
                            );
                        }

                        // Row 7 — Live Wallpaper: ON plays the video clip;
                        // OFF shows the clip's PNG preview (no decoder/CPU).
                        y += 54.0;
                        let g7 = tile_grow(self.cc_age, 7).clamp(0.0, 1.0);
                        let si_g = grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 46.0)),
                            g7,
                        );
                        let si_r = map(si_g);
                        let si_a = pa * g7;
                        paint_glass_tile(painter, si_r, tile_cr, content_rect, None, si_a);
                        let si_resp =
                            ui.interact(si_r, ui.id().with("cc-still-image"), Sense::click());
                        if si_resp.hovered() && si_a > 0.5 {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if si_resp.clicked() && si_a > 0.5 {
                            self.still_image = !self.still_image;
                            self.apply_wallpaper(ctx);
                        }
                        let live_video = !self.still_image;
                        glass_text(
                            painter,
                            map_p(Pos2::new(si_g.left() + 12.0, si_g.center().y - 6.0)),
                            Align2::LEFT_CENTER,
                            "Live Wallpaper",
                            font(11.0, Weight::SemiBold),
                            rgb(0xEDE6DD),
                            si_a,
                        );
                        glass_text(
                            painter,
                            map_p(Pos2::new(si_g.left() + 12.0, si_g.center().y + 8.0)),
                            Align2::LEFT_CENTER,
                            if live_video {
                                "Live video wallpaper"
                            } else {
                                "PNG picture only — saves CPU & RAM"
                            },
                            font(9.5, Weight::Regular),
                            if live_video {
                                rgb(0xC9C5BF)
                            } else {
                                rgb(0x8A8783)
                            },
                            si_a,
                        );
                        // macOS-style switch at the right edge.
                        let si_sw = Rect::from_center_size(
                            Pos2::new(si_g.right() - 24.0, si_g.center().y),
                            Vec2::new(38.0, 22.0),
                        );
                        let si_sw_r = map(si_sw);
                        painter.rect_filled(
                            si_sw_r,
                            egui::CornerRadius::same(11),
                            with_alpha(
                                if live_video {
                                    rgba(0xFFB95F, 0.95)
                                } else {
                                    rgba(0x55555C, 0.90)
                                },
                                si_a,
                            ),
                        );
                        let si_knob_x = if live_video {
                            si_sw_r.right() - 11.0
                        } else {
                            si_sw_r.left() + 11.0
                        };
                        painter.circle_filled(
                            Pos2::new(si_knob_x, si_sw_r.center().y),
                            8.5,
                            with_alpha(rgb(0xF5F2EE), si_a),
                        );

                        // Row 8 — Glass Effect: global Liquid-Glass strength
                        // (drives every glassic card/button/pill via a global).
                        y += 54.0;
                        let g8 = tile_grow(self.cc_age, 8).clamp(0.0, 1.0);
                        let gl_r = map(grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 50.0)),
                            g8,
                        ));
                        paint_glass_tile(painter, gl_r, tile_cr, content_rect, None, pa * g8);
                        let gl_txt = format!("{:.0}%", self.glass_level * 100.0);
                        paint_cc_slider(
                            ui,
                            "cc-glass-level",
                            gl_r,
                            "Glass Effect",
                            &gl_txt,
                            &mut self.glass_level,
                            0.0,
                            2.0,
                            pa * g8,
                            SliderIcon::Sun,
                        );
                        glass_set_level(self.glass_level);
                        y += 58.0;

                        // Row 9 — Apply the glassic effect to this settings
                        // menu as well (off = classic flat black panel).
                        let g9 = tile_grow(self.cc_age, 9).clamp(0.0, 1.0);
                        let gm_g = grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 46.0)),
                            g9,
                        );
                        let gm_r = map(gm_g);
                        let gm_a = pa * g9;
                        paint_glass_tile(painter, gm_r, tile_cr, content_rect, None, gm_a);
                        let gm_resp =
                            ui.interact(gm_r, ui.id().with("cc-glass-menu"), Sense::click());
                        if gm_resp.hovered() && gm_a > 0.5 {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if gm_resp.clicked() && gm_a > 0.5 {
                            self.glass_menu = !self.glass_menu;
                            GLASS_MENU_ON.store(self.glass_menu, Ordering::Relaxed);
                        }
                        glass_text(
                            painter,
                            map_p(Pos2::new(gm_g.left() + 12.0, gm_g.center().y - 6.0)),
                            Align2::LEFT_CENTER,
                            "Glass in Settings",
                            font(11.0, Weight::SemiBold),
                            rgb(0xEDE6DD),
                            gm_a,
                        );
                        glass_text(
                            painter,
                            map_p(Pos2::new(gm_g.left() + 12.0, gm_g.center().y + 8.0)),
                            Align2::LEFT_CENTER,
                            "Glass effect on this menu",
                            font(9.5, Weight::Regular),
                            if self.glass_menu {
                                rgb(0xC9C5BF)
                            } else {
                                rgb(0x8A8783)
                            },
                            gm_a,
                        );
                        let gm_sw = Rect::from_center_size(
                            Pos2::new(gm_g.right() - 24.0, gm_g.center().y),
                            Vec2::new(38.0, 22.0),
                        );
                        let gm_sw_r = map(gm_sw);
                        painter.rect_filled(
                            gm_sw_r,
                            egui::CornerRadius::same(11),
                            with_alpha(
                                if self.glass_menu {
                                    rgba(0xFFB95F, 0.95)
                                } else {
                                    rgba(0x55555C, 0.90)
                                },
                                gm_a,
                            ),
                        );
                        let gm_knob_x = if self.glass_menu {
                            gm_sw_r.right() - 11.0
                        } else {
                            gm_sw_r.left() + 11.0
                        };
                        painter.circle_filled(
                            Pos2::new(gm_knob_x, gm_sw_r.center().y),
                            8.5,
                            with_alpha(rgb(0xF5F2EE), gm_a),
                        );

                        // Row 10 — Auto Update: keep WSA Next updated in the
                        // background; hides the title-bar Update button.
                        y += 54.0;
                        let g10 = tile_grow(self.cc_age, 10).clamp(0.0, 1.0);
                        let au_g = grow_rect(
                            Rect::from_min_size(Pos2::new(inner_x, y), Vec2::new(inner_w, 46.0)),
                            g10,
                        );
                        let au_r = map(au_g);
                        let au_a = pa * g10;
                        paint_glass_tile(painter, au_r, tile_cr, content_rect, None, au_a);
                        let au_resp =
                            ui.interact(au_r, ui.id().with("cc-auto-update"), Sense::click());
                        if au_resp.hovered() && au_a > 0.5 {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if au_resp.clicked() && au_a > 0.5 {
                            self.auto_update = !self.auto_update;
                        }
                        glass_text(
                            painter,
                            map_p(Pos2::new(au_g.left() + 12.0, au_g.center().y - 6.0)),
                            Align2::LEFT_CENTER,
                            "Auto Update",
                            font(11.0, Weight::SemiBold),
                            rgb(0xEDE6DD),
                            au_a,
                        );
                        glass_text(
                            painter,
                            map_p(Pos2::new(au_g.left() + 12.0, au_g.center().y + 8.0)),
                            Align2::LEFT_CENTER,
                            if self.auto_update {
                                "Background updates enabled"
                            } else {
                                "Update manually from title bar"
                            },
                            font(9.5, Weight::Regular),
                            if self.auto_update {
                                rgb(0xC9C5BF)
                            } else {
                                rgb(0x8A8783)
                            },
                            au_a,
                        );
                        let au_sw = Rect::from_center_size(
                            Pos2::new(au_g.right() - 24.0, au_g.center().y),
                            Vec2::new(38.0, 22.0),
                        );
                        let au_sw_r = map(au_sw);
                        painter.rect_filled(
                            au_sw_r,
                            egui::CornerRadius::same(11),
                            with_alpha(
                                if self.auto_update {
                                    rgba(0xFFB95F, 0.95)
                                } else {
                                    rgba(0x55555C, 0.90)
                                },
                                au_a,
                            ),
                        );
                        let au_knob_x = if self.auto_update {
                            au_sw_r.right() - 11.0
                        } else {
                            au_sw_r.left() + 11.0
                        };
                        painter.circle_filled(
                            Pos2::new(au_knob_x, au_sw_r.center().y),
                            8.5,
                            with_alpha(rgb(0xF5F2EE), au_a),
                        );

                        if self.auto_update {
                            // Row 11 — manual Check Update option, shown only
                            // while Auto Update is enabled.
                            y += 54.0;
                            let g11 = tile_grow(self.cc_age, 11).clamp(0.0, 1.0);
                            let cu_g = grow_rect(
                                Rect::from_min_size(
                                    Pos2::new(inner_x, y),
                                    Vec2::new(inner_w, 46.0),
                                ),
                                g11,
                            );
                            let cu_r = map(cu_g);
                            let cu_a = pa * g11;
                            paint_glass_tile(painter, cu_r, tile_cr, content_rect, None, cu_a);
                            let cu_resp =
                                ui.interact(cu_r, ui.id().with("cc-check-update"), Sense::click());
                            if cu_resp.hovered() && cu_a > 0.5 {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if cu_resp.clicked() && cu_a > 0.5 {
                                self.toggle_update_page();
                            }
                            glass_text(
                                painter,
                                map_p(Pos2::new(cu_g.left() + 12.0, cu_g.center().y - 6.0)),
                                Align2::LEFT_CENTER,
                                "Check Update",
                                font(11.0, Weight::SemiBold),
                                rgb(0xEDE6DD),
                                cu_a,
                            );
                            glass_text(
                                painter,
                                map_p(Pos2::new(cu_g.left() + 12.0, cu_g.center().y + 8.0)),
                                Align2::LEFT_CENTER,
                                "Check for updates manually now",
                                font(9.5, Weight::Regular),
                                rgb(0xC9C5BF),
                                cu_a,
                            );
                            let cu_btn = map(Rect::from_center_size(
                                Pos2::new(cu_g.right() - 34.0, cu_g.center().y),
                                Vec2::new(52.0, 24.0),
                            ));
                            painter.rect_filled(
                                cu_btn,
                                egui::CornerRadius::same(8),
                                with_alpha(rgba(0xFFB95F, 0.18), cu_a),
                            );
                            painter.rect_stroke(
                                cu_btn,
                                egui::CornerRadius::same(8),
                                Stroke::new(1.0_f32, with_alpha(rgba(0xFFB95F, 0.45), cu_a)),
                                egui::StrokeKind::Inside,
                            );
                            glass_text(
                                painter,
                                cu_btn.center(),
                                Align2::CENTER_CENTER,
                                "Check",
                                font(9.8, Weight::SemiBold),
                                rgb(0xFFB95F),
                                cu_a,
                            );
                        }

                        // Scroll range of the fixed-height main page.
                        let content_bottom = y + 46.0;
                        self.cc_max =
                            (content_bottom + self.cc_scroll + 10.0 - panel_base.top() - main_h)
                                .max(0.0);
                    } else {
                        let pa = alpha * ((self.cc_sub - 0.5) * 2.0).clamp(0.0, 1.0);
                        let inner_x = panel_base.left() + 12.0;
                        let inner_w = panel_base.width() - 24.0;
                        let top = panel_base.top();
                        let col_w = (inner_w - 8.0) * 0.5;
                        let acc = self.anim_style.accent();

                        // Row 0 — in-page back chip + "Themes" header.
                        let g0 = tile_grow(self.cc_age, 0).clamp(0.0, 1.0);
                        let back_a = pa * g0;
                        let back_c = Pos2::new(inner_x + 12.0, top + 22.0);
                        let back_p = map_p(back_c);
                        let back_r = map(Rect::from_center_size(
                            back_c,
                            Vec2::new(22.0, 22.0),
                        ));
                        let back_resp =
                            ui.interact(back_r, ui.id().with("cc-themes-back"), Sense::click());
                        let back_hover = back_resp.hovered() && back_a > 0.5;
                        if back_hover {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        paint_glass(
                            painter,
                            back_r,
                            egui::CornerRadius::same(10),
                            None,
                            0x2A2A2E,
                            if back_hover { 0.80 } else { 0.55 },
                            back_a,
                            0.0,
                        );
                        let back_st = Stroke::new(
                            1.5_f32,
                            with_alpha(
                                if back_hover { rgb(0xFFFFFF) } else { rgb(0xD8D4CE) },
                                back_a,
                            ),
                        );
                        painter.line_segment(
                            [back_p + Vec2::new(2.2, -3.6), back_p + Vec2::new(-1.2, 0.0)],
                            back_st,
                        );
                        painter.line_segment(
                            [back_p + Vec2::new(-1.2, 0.0), back_p + Vec2::new(2.2, 3.6)],
                            back_st,
                        );
                        if back_resp.clicked() && back_a > 0.5 {
                            self.cc_page = CcPage::Main;
                            self.cc_age = 0.0;
                        }
                        glass_text(
                            painter,
                            map_p(Pos2::new(inner_x + 30.0, top + 22.0)),
                            Align2::LEFT_CENTER,
                            "Themes",
                            font(12.5, Weight::SemiBold),
                            rgb(0xC9C5BF),
                            back_a,
                        );

                        // Row 1 — preview strip (h54): the live video plays
                        // here while it is the active theme, else the comb
                        // backdrop of the currently selected manual theme.
                        let g1 = tile_grow(self.cc_age, 1).clamp(0.0, 1.0);
                        let strip = map(grow_rect(
                            Rect::from_min_size(
                                Pos2::new(inner_x, top + 38.0),
                                Vec2::new(inner_w, 54.0),
                            ),
                            g1,
                        ));
                        let strip_cr = egui::CornerRadius::same(11);
                        if self.live_on && self.live.tex.is_some() {
                            self.live.paint_rounded(painter, strip, strip_cr);
                        } else {
                            let mut pv = comb_from_palette(
                                self.anim_style,
                                &pal,
                                origin,
                                self.intensity,
                                self.speed,
                                self.pulse_enabled,
                            );
                            pv.bottom_radius = 0.0;
                            self.preview.paint_round(ui, strip, pv, strip_cr);
                        }
                        painter.rect_stroke(
                            strip,
                            strip_cr,
                            Stroke::new(1.0_f32, with_alpha(rgba(0xFFFFFF, 0.16), pa * g1)),
                            egui::StrokeKind::Inside,
                        );

                        // Column headers.
                        let g2 = tile_grow(self.cc_age, 2).clamp(0.0, 1.0);
                        let head_y = top + 101.0;
                        glass_text(
                            painter,
                            map_p(Pos2::new(inner_x, head_y)),
                            Align2::LEFT_CENTER,
                            "Themes",
                            font(10.0, Weight::SemiBold),
                            rgb(0x9A9691),
                            pa * g2,
                        );
                        glass_text(
                            painter,
                            map_p(Pos2::new(inner_x + col_w + 8.0, head_y)),
                            Align2::LEFT_CENTER,
                            "Clips",
                            font(10.0, Weight::SemiBold),
                            rgb(0x9A9691),
                            pa * g2,
                        );

                        // Left column — backdrop themes (row stagger 2 + idx/2).
                        for (idx, mode) in AnimStyle::ALL.iter().enumerate() {
                            let g = tile_grow(self.cc_age, 2 + idx / 2).clamp(0.0, 1.0);
                            let gb = grow_rect(
                                Rect::from_min_size(
                                    Pos2::new(inner_x, top + 110.0 + 21.0 * idx as f32),
                                    Vec2::new(col_w, 18.0),
                                ),
                                g,
                            );
                            let row = map(gb);
                            let resp = ui.interact(
                                row,
                                ui.id().with(("cc-theme-row", idx)),
                                Sense::click(),
                            );
                            let a = pa * g;
                            let active = !self.live_on && *mode == self.anim_style;
                            let row_cr = egui::CornerRadius::same(7);
                            let mode_acc = mode.accent();
                            if active {
                                painter.rect_filled(row, row_cr, with_alpha(mode_acc, 0.20 * a));
                                painter.rect_stroke(
                                    row,
                                    row_cr,
                                    Stroke::new(1.0_f32, with_alpha(mode_acc, 0.45 * a)),
                                    egui::StrokeKind::Inside,
                                );
                            } else if resp.hovered() {
                                painter.rect_filled(
                                    row,
                                    row_cr,
                                    with_alpha(rgba(0xFFFFFF, 0.07), a),
                                );
                            }
                            painter.circle_filled(
                                map_p(Pos2::new(gb.left() + 12.0, gb.center().y)),
                                3.6,
                                with_alpha(mode_acc, if active { a } else { 0.72 * a }),
                            );
                            glass_text(
                                painter,
                                map_p(Pos2::new(gb.left() + 22.0, gb.center().y)),
                                Align2::LEFT_CENTER,
                                mode.label(),
                                font(
                                    10.5,
                                    if active { Weight::SemiBold } else { Weight::Medium },
                                ),
                                if active { rgb(0xF5F2EE) } else { rgb(0xC2BEB8) },
                                a,
                            );
                            if active {
                                let ck = map_p(Pos2::new(gb.right() - 12.0, gb.center().y));
                                let st = Stroke::new(1.6_f32, with_alpha(mode_acc, a));
                                painter.line_segment(
                                    [ck + Vec2::new(-4.0, 0.5), ck + Vec2::new(-1.0, 3.5)],
                                    st,
                                );
                                painter.line_segment(
                                    [ck + Vec2::new(-1.0, 3.5), ck + Vec2::new(4.5, -3.5)],
                                    st,
                                );
                            }
                            if resp.hovered() && a > 0.5 {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() && a > 0.5 {
                                self.anim_style = *mode;
                                self.live_on = false;
                                self.apply_wallpaper(ctx);
                            }
                        }

                        // Left column tail — the live video wallpaper is a
                        // theme row too, sitting below every manual theme.
                        let li = AnimStyle::ALL.len();
                        let has_clips = !self.wallpapers.is_empty();
                        {
                            let g = tile_grow(self.cc_age, 2 + (li + 1) / 2).clamp(0.0, 1.0);
                            let gb = grow_rect(
                                Rect::from_min_size(
                                    Pos2::new(inner_x, top + 110.0 + 21.0 * li as f32),
                                    Vec2::new(col_w, 18.0),
                                ),
                                g,
                            );
                            let row = map(gb);
                            let resp = ui.interact(
                                row,
                                ui.id().with("cc-live-theme-row"),
                                Sense::click(),
                            );
                            let a = pa * g;
                            let live_acc = rgb(0x66D4FF);
                            let active = self.live_on && has_clips;
                            let row_cr = egui::CornerRadius::same(7);
                            if active {
                                painter.rect_filled(row, row_cr, with_alpha(live_acc, 0.20 * a));
                                painter.rect_stroke(
                                    row,
                                    row_cr,
                                    Stroke::new(1.0_f32, with_alpha(live_acc, 0.45 * a)),
                                    egui::StrokeKind::Inside,
                                );
                            } else if resp.hovered() {
                                painter.rect_filled(
                                    row,
                                    row_cr,
                                    with_alpha(rgba(0xFFFFFF, 0.07), a),
                                );
                            }
                            paint_icon_play(
                                painter,
                                map_p(Pos2::new(gb.left() + 12.0, gb.center().y)),
                                4.6,
                                with_alpha(live_acc, if active { a } else { 0.72 * a }),
                            );
                            glass_text(
                                painter,
                                map_p(Pos2::new(gb.left() + 22.0, gb.center().y)),
                                Align2::LEFT_CENTER,
                                "Live Wallpaper",
                                font(
                                    10.5,
                                    if active { Weight::SemiBold } else { Weight::Medium },
                                ),
                                if active { rgb(0xF5F2EE) } else { rgb(0xC2BEB8) },
                                a,
                            );
                            if active {
                                let ck = map_p(Pos2::new(gb.right() - 12.0, gb.center().y));
                                let st = Stroke::new(1.6_f32, with_alpha(live_acc, a));
                                painter.line_segment(
                                    [ck + Vec2::new(-4.0, 0.5), ck + Vec2::new(-1.0, 3.5)],
                                    st,
                                );
                                painter.line_segment(
                                    [ck + Vec2::new(-1.0, 3.5), ck + Vec2::new(4.5, -3.5)],
                                    st,
                                );
                            }
                            if resp.hovered() && a > 0.5 {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() && a > 0.5 && has_clips {
                                self.live_on = true;
                                self.apply_wallpaper(ctx);
                            }
                        }

                        // Right column — discovered wallpaper videos (clips
                        // for the Live Wallpaper theme above).
                        if self.wallpapers.is_empty() {
                            glass_text(
                                painter,
                                map_p(Pos2::new(
                                    inner_x + col_w + 8.0 + col_w * 0.5,
                                    top + 161.0,
                                )),
                                Align2::CENTER_CENTER,
                                "No videos found\nDrop .mp4 files into\nassets\\wallpaper",
                                font(10.0, Weight::Medium),
                                rgb(0x8A8783),
                                pa * g2,
                            );
                        }
                        let mut pick: Option<usize> = None;
                        for (idx, path) in self.wallpapers.iter().enumerate().take(14) {
                            let g = tile_grow(self.cc_age, 2 + idx / 2).clamp(0.0, 1.0);
                            let gb = grow_rect(
                                Rect::from_min_size(
                                    Pos2::new(
                                        inner_x + col_w + 8.0,
                                        top + 110.0 + 21.0 * idx as f32,
                                    ),
                                    Vec2::new(col_w, 18.0),
                                ),
                                g,
                            );
                            let row = map(gb);
                            let resp = ui.interact(
                                row,
                                ui.id().with(("cc-wall-row", idx)),
                                Sense::click(),
                            );
                            let a = pa * g;
                            let active = idx == self.wall_sel && self.live_on;
                            let row_cr = egui::CornerRadius::same(7);
                            if active {
                                painter.rect_filled(row, row_cr, with_alpha(acc, 0.20 * a));
                                painter.rect_stroke(
                                    row,
                                    row_cr,
                                    Stroke::new(1.0_f32, with_alpha(acc, 0.45 * a)),
                                    egui::StrokeKind::Inside,
                                );
                            } else if resp.hovered() {
                                painter.rect_filled(
                                    row,
                                    row_cr,
                                    with_alpha(rgba(0xFFFFFF, 0.07), a),
                                );
                            }
                            let stem = path
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("video");
                            glass_text(
                                painter,
                                map_p(Pos2::new(gb.left() + 12.0, gb.center().y)),
                                Align2::LEFT_CENTER,
                                &truncate_label(stem, 13),
                                font(
                                    10.5,
                                    if active { Weight::SemiBold } else { Weight::Medium },
                                ),
                                if active { rgb(0xF5F2EE) } else { rgb(0xC2BEB8) },
                                a,
                            );
                            if active {
                                let ck = map_p(Pos2::new(gb.right() - 12.0, gb.center().y));
                                let st = Stroke::new(1.6_f32, with_alpha(acc, a));
                                painter.line_segment(
                                    [ck + Vec2::new(-4.0, 0.5), ck + Vec2::new(-1.0, 3.5)],
                                    st,
                                );
                                painter.line_segment(
                                    [ck + Vec2::new(-1.0, 3.5), ck + Vec2::new(4.5, -3.5)],
                                    st,
                                );
                            }
                            if resp.hovered() && a > 0.5 {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() && a > 0.5 {
                                pick = Some(idx);
                            }
                        }
                        if let Some(i) = pick {
                            self.wall_sel = i;
                            self.live_on = true;
                            self.apply_wallpaper(ctx);
                        }
                    }
                }

                // --- title bar input: click / drag & click-outside close ------
                let press = ctx.input(|i| {
                    if i.pointer.primary_pressed() {
                        i.pointer.interact_pos()
                    } else {
                        None
                    }
                });
                if !dialog_open {
                    if let Some(p) = press {
                        let over_gear = gear_rect.contains(p);
                        let over_cc = cc_rect.is_some_and(|r| r.contains(p));
                        if self.cc_open_target && !over_gear && !over_cc {
                            self.cc_open_target = false;
                            self.cc_page = CcPage::Main;
                        }
                        let over_control = hits.iter().any(|h| h.is_some_and(|r| r.contains(p)))
                            || over_gear;
                        if bar.contains(p) && !over_control {
                            let now = Instant::now();
                            let double = self.last_bar_press.is_some_and(|(t, pos)| {
                                now.duration_since(t).as_millis() < 400
                                    && (pos - p).length() < 6.0
                            });
                            self.last_bar_press = Some((now, p));
                            if double {
                                self.last_bar_press = None;
                            }
                        } else {
                            self.last_bar_press = None;
                        }
                    }
                    if ctx.input(|i| i.pointer.primary_down()) {
                        if let Some((_, start)) = self.last_bar_press {
                            if let Some(cur) = ctx.input(|i| i.pointer.interact_pos()) {
                                if (cur - start).length() > 4.0 {
                                    self.last_bar_press = None;
                                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                                }
                            }
                        }
                    }
                } else {
                    self.last_bar_press = None;
                }

                // 8) Clean macOS dark window outline (subtle outer + inner hairline).
                painter.rect_stroke(
                    rect,
                    win_cr,
                    Stroke::new(1.0_f32, rgba(0x000000, 0.55)),
                    egui::StrokeKind::Inside,
                );
                painter.rect_stroke(
                    rect.shrink(1.0),
                    egui::CornerRadius::same((WIN_RADIUS - 1.0) as u8),
                    Stroke::new(1.0_f32, rgba(0xFFFFFF, 0.11)),
                    egui::StrokeKind::Inside,
                );

                // 9) Modal Tahoe-glass dialogs above the whole app window.
                if self.dialog != DialogKind::None {
                    let dlg = self.dialog;
                    let dlg_t = self.dialog_t;
                    let countdown = self.restart_countdown;
                    let fired = self.restart_fired;
                    let frost_dlg = |r: Rect| self.frost_for(r, content_rect);
                    let action = paint_wsa_dialog(
                        ui, painter, rect, win_cr, dlg, dlg_t, countdown, fired, &frost_dlg,
                    );
                    match action {
                        DialogAction::None => {}
                        DialogAction::RestartLater => {
                            self.dialog = DialogKind::None;
                            self.dialog_t = 0.0;
                            self.restart_countdown = None;
                            self.restart_fired = false;
                        }
                        DialogAction::RestartNow => {
                            if self.restart_countdown.is_none() {
                                runonce::register();
                                self.restart_countdown = Some(5.0);
                                self.restart_fired = false;
                            }
                        }
                        DialogAction::BiosClose => {
                            // Same one-time RunOnce resume entry as Restart Now,
                            // but no automatic shutdown — user enters BIOS.
                            runonce::register();
                            self.dialog = DialogKind::None;
                            self.dialog_t = 0.0;
                        }
                    }
                }
            });

        // Persist every setting in the registry (debounced ~350 ms so
        // dragging a slider doesn't hammer the hive).
        let cur = self.snapshot();
        let save_now = Instant::now();
        if cur != self.saved_settings {
            match self.save_pending_since {
                Some(t) if save_now.saturating_duration_since(t) >= Duration::from_millis(350) => {
                    persist::save(&cur);
                    self.saved_settings = cur;
                    self.save_pending_since = None;
                }
                Some(_) => {
                    ctx.request_repaint_after(Duration::from_millis(380));
                }
                None => {
                    self.save_pending_since = Some(save_now);
                    ctx.request_repaint_after(Duration::from_millis(380));
                }
            }
        } else {
            self.save_pending_since = None;
        }
    }

    /// Last-chance flush if the window closes inside the debounce window.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let cur = self.snapshot();
        if cur != self.saved_settings {
            persist::save(&cur);
            self.saved_settings = cur;
        }
    }
}

/// Apply the Intensity slider's contrast + saturation look to straight RGBA
/// picture pixels (same formula as the video decoder's frame shaping).
fn shape_picture_rgba(rgba: &[u8], intensity: f32) -> Vec<u8> {
    let ii = intensity.clamp(0.0, 1.5);
    let contrast = 0.55 + 0.45 * ii;
    let sat = 0.40 + 0.60 * ii;
    let shaped = (contrast - 1.0).abs() > 0.002 || (sat - 1.0).abs() > 0.002;
    let mut out = rgba.to_vec();
    if !shaped {
        return out;
    }
    for px in out.chunks_exact_mut(4) {
        let (rf, gf, bf) = (px[0] as f32, px[1] as f32, px[2] as f32);
        let lum = 0.299 * rf + 0.587 * gf + 0.114 * bf;
        let sr = (lum + (rf - lum) * sat - 128.0) * contrast + 128.0;
        let sg = (lum + (gf - lum) * sat - 128.0) * contrast + 128.0;
        let sb = (lum + (bf - lum) * sat - 128.0) * contrast + 128.0;
        px[0] = sr.clamp(0.0, 255.0) as u8;
        px[1] = sg.clamp(0.0, 255.0) as u8;
        px[2] = sb.clamp(0.0, 255.0) as u8;
    }
    out
}

// Decodes PNG bytes to raw RGBA (8-bit, straight alpha).
fn decode_png_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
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

// Decodes assets\icon.png (compiled in) to raw RGBA for the window icon.
fn load_icon_rgba() -> Option<(u32, u32, Vec<u8>)> {
    decode_png_rgba(include_bytes!("../assets/icon.png"))
}

/// Decodes assets\icon.png once for the intro's glassic app tile: flood-fills
/// the white studio background from the border to transparent, feathers the
/// edge and crops to the artwork's bounding box.
fn load_icon_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let (w, h, mut rgba) = load_icon_rgba()?;
    let (wu, hu) = (w as usize, h as usize);
    let n = wu * hu;
    let white = |i: usize, rgba: &[u8]| {
        let o = i * 4;
        rgba[o] > 236 && rgba[o + 1] > 236 && rgba[o + 2] > 236
    };
    let mut bg = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    for x in 0..wu {
        for y in [0usize, hu - 1] {
            let i = y * wu + x;
            if !bg[i] && white(i, &rgba) {
                bg[i] = true;
                stack.push(i);
            }
        }
    }
    for y in 0..hu {
        for x in [0usize, wu - 1] {
            let i = y * wu + x;
            if !bg[i] && white(i, &rgba) {
                bg[i] = true;
                stack.push(i);
            }
        }
    }
    while let Some(i) = stack.pop() {
        let x = i % wu;
        let y = i / wu;
        let mut nb = [usize::MAX; 4];
        let mut k = 0;
        if x > 0 {
            nb[k] = i - 1;
            k += 1;
        }
        if x + 1 < wu {
            nb[k] = i + 1;
            k += 1;
        }
        if y > 0 {
            nb[k] = i - wu;
            k += 1;
        }
        if y + 1 < hu {
            nb[k] = i + wu;
            k += 1;
        }
        for &j in &nb[..k] {
            if !bg[j] && white(j, &rgba) {
                bg[j] = true;
                stack.push(j);
            }
        }
    }
    for i in 0..n {
        if bg[i] {
            rgba[i * 4 + 3] = 0;
        }
    }
    // Feather the anti-aliased white fringe next to the cleared background.
    for y in 1..hu.saturating_sub(1) {
        for x in 1..wu.saturating_sub(1) {
            let i = y * wu + x;
            if bg[i] {
                continue;
            }
            if bg[i - 1] || bg[i + 1] || bg[i - wu] || bg[i + wu] {
                let o = i * 4;
                let m = rgba[o].min(rgba[o + 1]).min(rgba[o + 2]);
                if m > 185 {
                    let f = ((255 - m) as f32 / 70.0).clamp(0.0, 1.0);
                    rgba[o + 3] = (rgba[o + 3] as f32 * f) as u8;
                }
            }
        }
    }
    // Crop to the artwork's bounding box.
    let (mut x0, mut y0, mut x1, mut y1) = (wu, hu, 0usize, 0usize);
    for y in 0..hu {
        for x in 0..wu {
            let o = (y * wu + x) * 4;
            if rgba[o + 3] > 8 {
                if x < x0 {
                    x0 = x;
                }
                if y < y0 {
                    y0 = y;
                }
                if x > x1 {
                    x1 = x;
                }
                if y > y1 {
                    y1 = y;
                }
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let cw = x1 - x0 + 1;
    let ch = y1 - y0 + 1;
    let mut cropped = Vec::with_capacity(cw * ch * 4);
    for y in y0..=y1 {
        let start = (y * wu + x0) * 4;
        cropped.extend_from_slice(&rgba[start..start + cw * 4]);
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([cw, ch], &cropped);
    Some(ctx.load_texture("wsa-next-icon", image, egui::TextureOptions::LINEAR))
}

/// Real brand PNG icons baked directly into the source (no external folder).
mod about_icons {
    pub const YOUTUBE_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 144, 0, 0, 0, 144,
        8, 3, 0, 0, 0, 208, 152, 18, 138, 0, 0, 0, 99, 80, 76, 84, 69, 0, 0, 0, 255, 0, 0, 255,
        0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255,
        0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 159, 159, 255,
        80, 80, 255, 191, 191, 255, 255, 255, 255, 175, 175, 255, 32, 32, 255, 239, 239, 255, 128, 128, 255, 207, 207, 255,
        64, 64, 255, 16, 16, 255, 96, 96, 255, 48, 48, 255, 223, 223, 255, 143, 143, 255, 112, 112, 248, 145, 149, 7,
        0, 0, 0, 17, 116, 82, 78, 83, 0, 64, 48, 32, 112, 128, 191, 207, 255, 223, 159, 80, 143, 239, 96, 16,
        175, 9, 254, 89, 236, 0, 0, 2, 20, 73, 68, 65, 84, 120, 1, 237, 219, 85, 98, 224, 48, 12, 69, 81,
        67, 236, 40, 156, 50, 195, 254, 87, 57, 37, 13, 149, 235, 192, 253, 208, 89, 193, 11, 152, 101, 103, 140, 49,
        198, 24, 99, 140, 49, 72, 254, 67, 193, 173, 36, 122, 239, 171, 244, 32, 63, 169, 229, 251, 154, 252, 164, 77,
        15, 42, 255, 192, 253, 128, 239, 82, 159, 243, 32, 43, 208, 144, 125, 26, 125, 116, 95, 48, 141, 109, 35, 155,
        169, 219, 241, 227, 84, 177, 149, 205, 205, 222, 189, 103, 106, 101, 23, 57, 184, 55, 117, 131, 236, 37, 185, 55,
        180, 178, 163, 121, 162, 228, 81, 245, 68, 201, 163, 90, 247, 143, 94, 118, 87, 185, 191, 120, 217, 223, 16, 221,
        31, 141, 40, 198, 71, 171, 4, 33, 82, 94, 144, 234, 41, 127, 144, 106, 52, 80, 18, 8, 29, 66, 178, 40,
        72, 203, 23, 5, 105, 103, 65, 40, 106, 247, 100, 20, 12, 216, 63, 173, 127, 245, 44, 24, 29, 171, 145, 233,
        68, 77, 56, 90, 90, 160, 172, 173, 30, 213, 238, 189, 128, 20, 5, 58, 56, 148, 197, 21, 117, 67, 71, 199,
        39, 167, 178, 176, 80, 22, 232, 248, 236, 92, 150, 229, 203, 2, 61, 184, 184, 92, 60, 208, 92, 18, 232, 193,
        193, 213, 194, 61, 99, 46, 10, 244, 224, 236, 26, 19, 72, 29, 221, 96, 2, 169, 243, 43, 89, 68, 95, 28,
        72, 221, 30, 46, 54, 118, 72, 97, 32, 117, 114, 202, 10, 164, 157, 18, 38, 144, 118, 74, 168, 64, 229, 157,
        82, 179, 112, 160, 242, 78, 105, 209, 64, 218, 41, 129, 2, 105, 167, 4, 11, 164, 157, 18, 35, 144, 118, 74,
        156, 64, 218, 41, 145, 2, 21, 116, 74, 206, 197, 229, 3, 169, 187, 43, 192, 27, 42, 232, 148, 168, 129, 2,
        255, 147, 45, 255, 83, 35, 154, 253, 189, 117, 140, 31, 13, 29, 31, 125, 45, 27, 92, 143, 78, 165, 0, 123,
        130, 6, 152, 194, 10, 109, 146, 95, 243, 151, 65, 128, 133, 34, 110, 41, 141, 218, 108, 200, 180, 237, 152, 158,
        184, 97, 133, 219, 210, 67, 109, 122, 86, 236, 109, 97, 192, 198, 185, 167, 29, 45, 68, 226, 225, 75, 16, 16,
        220, 1, 30, 51, 16, 238, 16, 120, 22, 140, 138, 86, 72, 224, 105, 165, 22, 17, 86, 140, 50, 208, 202, 117,
        50, 173, 160, 41, 209, 74, 190, 188, 99, 85, 52, 13, 180, 178, 193, 150, 86, 88, 25, 184, 165, 167, 188, 226,
        92, 66, 67, 235, 96, 5, 222, 9, 86, 2, 223, 58, 197, 40, 58, 31, 89, 215, 40, 26, 207, 186, 104, 210,
        79, 31, 92, 197, 25, 100, 99, 67, 27, 81, 151, 149, 58, 247, 21, 126, 76, 109, 206, 178, 158, 38, 231, 148,
        186, 240, 163, 123, 118, 93, 122, 48, 255, 232, 190, 155, 170, 243, 163, 57, 61, 24, 189, 247, 209, 45, 47, 250,
        79, 5, 103, 140, 49, 198, 24, 99, 140, 49, 68, 191, 0, 98, 184, 200, 59, 169, 181, 28, 70, 0, 0, 0,
        0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    pub const GITHUB_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 1, 0, 0, 0, 1, 0,
        8, 6, 0, 0, 0, 92, 114, 168, 102, 0, 0, 0, 9, 112, 72, 89, 115, 0, 0, 11, 19, 0, 0, 11,
        19, 1, 0, 154, 156, 24, 0, 0, 23, 108, 73, 68, 65, 84, 120, 156, 237, 157, 121, 180, 85, 197, 149, 198,
        191, 7, 162, 81, 132, 56, 5, 199, 182, 21, 141, 138, 129, 68, 196, 164, 77, 226, 136, 56, 7, 167, 86, 8,
        70, 113, 138, 18, 181, 213, 56, 68, 146, 24, 149, 76, 198, 21, 181, 5, 9, 216, 104, 140, 160, 209, 180, 196,
        196, 1, 4, 20, 53, 130, 168, 237, 44, 4, 113, 192, 86, 196, 41, 162, 226, 35, 136, 3, 40, 213, 107, 175,
        222, 111, 173, 23, 194, 187, 247, 220, 247, 170, 78, 237, 170, 243, 253, 214, 250, 254, 112, 225, 187, 247, 212, 174,
        125, 234, 158, 179, 107, 215, 222, 0, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33,
        132, 16, 66, 8, 33, 132, 16, 66, 8, 177, 193, 166, 0, 250, 2, 216, 31, 192, 209, 0, 206, 0, 48, 2,
        192, 104, 0, 215, 1, 152, 168, 154, 4, 96, 250, 42, 154, 212, 234, 223, 175, 211, 191, 25, 161, 159, 33, 159,
        181, 159, 126, 182, 124, 7, 33, 36, 18, 91, 1, 56, 4, 192, 249, 0, 198, 2, 152, 2, 224, 57, 0, 31,
        1, 112, 37, 73, 190, 107, 158, 126, 247, 88, 189, 150, 129, 122, 109, 132, 16, 15, 116, 6, 240, 101, 0, 195,
        244, 38, 123, 16, 64, 115, 137, 55, 121, 123, 37, 215, 56, 19, 192, 24, 0, 167, 232, 24, 58, 197, 54, 38,
        33, 214, 89, 23, 192, 62, 0, 46, 2, 48, 13, 192, 18, 3, 55, 179, 47, 201, 88, 166, 2, 184, 16, 64,
        127, 0, 93, 99, 27, 155, 16, 11, 244, 4, 112, 150, 190, 131, 127, 108, 224, 70, 45, 75, 43, 0, 204, 2,
        48, 28, 64, 63, 0, 77, 177, 39, 130, 144, 50, 88, 19, 192, 65, 0, 174, 1, 176, 208, 192, 141, 104, 69,
        175, 2, 24, 7, 224, 64, 0, 93, 98, 79, 18, 33, 190, 223, 229, 119, 3, 48, 10, 192, 219, 6, 110, 54,
        235, 90, 12, 224, 6, 13, 42, 114, 49, 32, 201, 210, 79, 131, 119, 239, 24, 184, 169, 82, 213, 34, 13, 38,
        238, 28, 123, 50, 9, 41, 66, 119, 141, 124, 63, 105, 224, 230, 201, 77, 207, 106, 204, 96, 131, 216, 147, 76,
        200, 170, 124, 89, 147, 103, 62, 48, 112, 163, 228, 174, 165, 0, 126, 171, 54, 39, 36, 42, 187, 105, 6, 221,
        74, 3, 55, 70, 21, 53, 75, 99, 5, 220, 69, 32, 165, 33, 129, 169, 227, 0, 204, 49, 112, 3, 80, 255,
        175, 103, 0, 28, 203, 160, 33, 9, 137, 100, 179, 29, 5, 96, 190, 1, 135, 167, 86, 175, 5, 26, 131, 89,
        35, 182, 179, 144, 252, 110, 252, 23, 12, 56, 56, 85, 76, 47, 235, 66, 32, 91, 176, 132, 180, 27, 121, 191,
        156, 107, 192, 161, 169, 246, 105, 142, 38, 94, 17, 210, 16, 219, 3, 184, 203, 128, 3, 83, 126, 116, 47, 128,
        222, 177, 157, 138, 216, 103, 125, 205, 216, 91, 97, 192, 105, 41, 191, 90, 161, 233, 198, 95, 136, 237, 100, 196,
        30, 178, 141, 116, 50, 128, 247, 12, 56, 42, 21, 86, 239, 2, 56, 145, 91, 135, 164, 245, 137, 188, 123, 13,
        56, 38, 85, 174, 102, 232, 171, 30, 169, 40, 107, 232, 81, 92, 102, 239, 85, 87, 31, 106, 217, 51, 230, 15,
        84, 140, 47, 1, 120, 202, 128, 3, 82, 54, 244, 4, 128, 94, 177, 157, 146, 132, 167, 73, 247, 135, 151, 25,
        112, 58, 202, 150, 62, 210, 39, 66, 198, 6, 50, 165, 135, 230, 237, 199, 118, 52, 202, 182, 166, 177, 242, 113,
        126, 72, 50, 8, 139, 113, 80, 69, 245, 150, 150, 65, 39, 137, 211, 164, 103, 200, 63, 51, 224, 84, 84, 90,
        90, 9, 224, 82, 86, 52, 78, 187, 56, 199, 109, 6, 28, 137, 74, 91, 147, 53, 65, 140, 36, 132, 20, 139,
        120, 201, 128, 243, 80, 121, 104, 62, 128, 62, 177, 157, 154, 20, 227, 48, 238, 237, 83, 129, 42, 17, 13, 140,
        237, 220, 164, 54, 178, 141, 243, 169, 1, 103, 161, 242, 212, 167, 218, 43, 145, 24, 163, 179, 30, 226, 137, 237,
        32, 84, 53, 52, 138, 193, 65, 59, 172, 3, 224, 118, 3, 78, 65, 85, 75, 127, 6, 176, 118, 108, 231, 175,
        58, 210, 79, 239, 126, 3, 206, 64, 85, 83, 51, 117, 183, 137, 68, 64, 182, 102, 30, 49, 224, 4, 84, 181,
        245, 4, 128, 13, 99, 223, 12, 85, 76, 235, 125, 198, 192, 228, 83, 148, 211, 166, 37, 76, 31, 46, 137, 205,
        1, 60, 111, 96, 210, 41, 202, 181, 210, 115, 234, 155, 36, 32, 82, 206, 105, 158, 129, 201, 166, 40, 183, 26,
        189, 8, 96, 147, 216, 55, 73, 174, 172, 199, 51, 252, 84, 34, 149, 136, 55, 136, 125, 179, 228, 134, 68, 90,
        31, 51, 48, 185, 20, 229, 10, 232, 81, 0, 221, 98, 223, 52, 57, 237, 243, 63, 104, 96, 82, 41, 202, 53,
        160, 7, 152, 39, 208, 113, 58, 105, 194, 69, 236, 201, 164, 40, 215, 14, 73, 1, 26, 118, 39, 234, 0, 76,
        239, 165, 82, 215, 21, 177, 111, 162, 84, 249, 190, 129, 201, 163, 40, 231, 65, 60, 64, 212, 32, 7, 243, 84,
        31, 149, 145, 62, 211, 99, 234, 164, 96, 49, 15, 158, 231, 167, 114, 172, 39, 208, 59, 246, 205, 149, 66, 126,
        255, 124, 3, 147, 69, 81, 46, 80, 162, 144, 228, 179, 144, 54, 34, 254, 147, 13, 76, 18, 69, 185, 128, 186,
        147, 181, 4, 86, 207, 79, 13, 76, 14, 69, 185, 18, 116, 65, 236, 155, 205, 98, 221, 126, 150, 238, 166, 170,
        162, 207, 0, 236, 27, 251, 166, 179, 116, 180, 247, 45, 3, 147, 66, 81, 174, 68, 73, 163, 154, 141, 81, 113,
        164, 113, 7, 219, 117, 81, 85, 213, 148, 170, 247, 34, 60, 195, 192, 36, 80, 148, 139, 168, 239, 161, 194, 45,
        186, 63, 52, 48, 1, 109, 73, 206, 32, 92, 4, 224, 114, 0, 215, 2, 152, 8, 224, 62, 0, 175, 26, 184,
        54, 234, 159, 245, 129, 158, 24, 149, 2, 177, 55, 0, 24, 13, 224, 151, 0, 126, 12, 160, 217, 192, 245, 185,
        54, 180, 172, 138, 173, 201, 215, 48, 126, 182, 255, 46, 189, 198, 182, 144, 189, 220, 221, 1, 156, 6, 96, 60,
        128, 191, 25, 184, 230, 42, 105, 5, 128, 25, 0, 70, 0, 56, 2, 192, 182, 117, 182, 214, 246, 6, 240, 137,
        129, 235, 118, 109, 232, 241, 58, 254, 150, 29, 63, 52, 96, 244, 182, 244, 126, 59, 130, 51, 242, 30, 183, 139,
        62, 49, 60, 105, 96, 12, 57, 170, 89, 23, 219, 65, 237, 76, 166, 25, 97, 96, 12, 174, 134, 206, 67, 69,
        216, 206, 248, 163, 255, 57, 30, 198, 184, 51, 128, 113, 154, 254, 25, 123, 60, 169, 75, 30, 235, 79, 2, 208,
        181, 131, 115, 242, 57, 0, 47, 27, 24, 143, 171, 241, 42, 208, 19, 153, 211, 164, 133, 18, 156, 81, 45, 245,
        92, 231, 93, 62, 235, 108, 221, 242, 137, 61, 182, 212, 90, 115, 75, 103, 231, 126, 240, 203, 217, 6, 198, 230,
        106, 232, 222, 220, 119, 5, 134, 25, 48, 114, 45, 93, 31, 104, 220, 242, 235, 53, 28, 192, 187, 37, 143, 71,
        78, 84, 190, 9, 96, 174, 190, 51, 203, 77, 117, 147, 62, 157, 140, 211, 64, 217, 232, 86, 255, 125, 147, 254,
        63, 51, 245, 111, 222, 140, 112, 42, 115, 114, 128, 27, 191, 5, 121, 117, 248, 216, 128, 159, 185, 26, 58, 1,
        153, 34, 205, 19, 22, 27, 48, 112, 45, 201, 251, 101, 72, 196, 1, 175, 14, 144, 245, 184, 64, 3, 151, 151,
        2, 56, 14, 192, 158, 0, 182, 2, 208, 197, 195, 53, 203, 103, 108, 13, 96, 47, 117, 206, 95, 3, 152, 10,
        96, 161, 231, 49, 204, 47, 41, 59, 238, 30, 3, 126, 230, 106, 232, 29, 61, 20, 151, 29, 99, 12, 24, 183,
        158, 164, 236, 120, 25, 124, 93, 171, 199, 182, 247, 53, 229, 110, 13, 106, 29, 24, 217, 89, 54, 2, 240, 45,
        221, 110, 123, 160, 157, 191, 174, 203, 1, 252, 76, 223, 209, 203, 224, 92, 3, 126, 230, 234, 232, 74, 100, 70,
        111, 221, 186, 113, 134, 245, 70, 201, 54, 17, 135, 191, 74, 223, 119, 235, 93, 219, 211, 0, 126, 165, 219, 89,
        107, 194, 46, 93, 117, 65, 24, 163, 79, 37, 245, 198, 245, 191, 0, 190, 86, 242, 53, 238, 101, 192, 215, 92,
        129, 69, 113, 7, 100, 196, 116, 3, 70, 173, 39, 121, 52, 140, 193, 64, 221, 122, 92, 221, 222, 176, 196, 13,
        182, 65, 154, 52, 233, 147, 206, 72, 93, 92, 87, 29, 223, 196, 72, 141, 53, 55, 52, 224, 107, 174, 96, 154,
        112, 22, 28, 98, 192, 152, 69, 36, 123, 204, 177, 216, 65, 223, 129, 101, 183, 224, 178, 12, 51, 195, 164, 50,
        238, 161, 26, 59, 144, 160, 226, 197, 145, 163, 221, 169, 108, 207, 30, 136, 12, 38, 254, 89, 3, 134, 44, 34,
        9, 160, 197, 164, 155, 167, 160, 157, 117, 44, 4, 184, 82, 169, 58, 53, 59, 245, 226, 33, 223, 49, 96, 196,
        162, 146, 130, 36, 164, 26, 164, 148, 173, 57, 8, 9, 255, 250, 167, 212, 197, 87, 162, 234, 164, 26, 88, 62,
        135, 226, 86, 209, 11, 169, 158, 19, 56, 209, 128, 241, 184, 0, 144, 213, 241, 180, 1, 127, 115, 13, 232, 24,
        36, 70, 23, 221, 226, 137, 109, 56, 46, 0, 100, 117, 60, 99, 192, 223, 92, 3, 154, 159, 90, 124, 232, 120,
        3, 70, 107, 84, 146, 140, 66, 170, 193, 108, 3, 254, 230, 26, 148, 196, 211, 146, 33, 181, 21, 214, 105, 242,
        10, 169, 6, 41, 22, 117, 153, 157, 202, 65, 161, 3, 12, 24, 171, 61, 186, 53, 182, 225, 72, 41, 52, 25,
        47, 14, 226, 106, 104, 0, 18, 32, 133, 172, 191, 213, 233, 193, 216, 134, 35, 165, 85, 161, 118, 137, 106, 42,
        140, 211, 167, 96, 110, 187, 213, 182, 77, 36, 127, 250, 26, 240, 53, 215, 1, 125, 5, 134, 185, 206, 128, 129,
        218, 171, 165, 169, 188, 99, 145, 14, 55, 161, 113, 9, 235, 26, 24, 165, 91, 66, 57, 214, 109, 105, 179, 216,
        70, 36, 193, 57, 199, 128, 159, 57, 67, 85, 171, 188, 113, 170, 1, 227, 84, 34, 200, 66, 58, 196, 245, 6,
        252, 204, 117, 80, 39, 195, 32, 41, 229, 87, 183, 37, 105, 84, 66, 242, 230, 9, 3, 126, 230, 60, 20, 74,
        53, 197, 46, 6, 140, 226, 67, 99, 99, 27, 146, 4, 63, 159, 178, 204, 128, 159, 57, 15, 146, 96, 166, 25,
        174, 54, 96, 16, 31, 226, 86, 96, 222, 236, 96, 192, 199, 156, 39, 73, 49, 87, 19, 200, 73, 165, 69, 6,
        12, 226, 67, 31, 165, 150, 115, 77, 26, 226, 36, 3, 62, 230, 60, 105, 145, 149, 83, 130, 169, 102, 254, 181,
        165, 80, 37, 169, 73, 124, 114, 8, 0, 186, 86, 218, 7, 6, 248, 157, 1, 67, 248, 148, 244, 251, 35, 121,
        146, 74, 37, 32, 87, 80, 210, 203, 33, 42, 107, 38, 80, 235, 191, 81, 221, 24, 219, 168, 36, 8, 155, 26,
        240, 45, 23, 160, 135, 64, 212, 87, 214, 131, 13, 24, 193, 183, 164, 130, 45, 51, 2, 243, 99, 168, 1, 223,
        114, 1, 180, 127, 76, 163, 94, 107, 192, 0, 33, 180, 99, 76, 163, 146, 32, 252, 193, 128, 95, 185, 220, 182,
        174, 83, 60, 87, 93, 68, 103, 197, 52, 42, 9, 178, 255, 95, 118, 95, 70, 87, 146, 94, 137, 217, 237, 199,
        101, 170, 51, 99, 25, 149, 4, 65, 58, 22, 189, 110, 192, 175, 92, 32, 69, 233, 35, 241, 3, 3, 3, 15,
        161, 135, 245, 23, 131, 228, 197, 190, 9, 31, 85, 119, 117, 36, 109, 207, 75, 231, 126, 3, 3, 247, 45, 73,
        19, 253, 98, 12, 99, 146, 82, 24, 103, 192, 199, 92, 0, 73, 179, 216, 82, 89, 55, 225, 178, 74, 181, 116,
        126, 217, 134, 36, 165, 34, 199, 104, 223, 50, 224, 103, 46, 64, 6, 235, 218, 101, 26, 114, 128, 129, 65, 251,
        150, 148, 49, 95, 171, 76, 35, 146, 40, 164, 214, 175, 194, 21, 212, 158, 101, 26, 241, 98, 3, 3, 246, 173,
        195, 203, 52, 32, 137, 70, 39, 61, 78, 235, 50, 211, 5, 101, 26, 241, 110, 3, 3, 246, 29, 248, 35, 213,
        33, 199, 39, 216, 41, 101, 25, 79, 34, 228, 205, 6, 6, 236, 83, 3, 203, 50, 30, 49, 195, 195, 6, 252,
        206, 167, 154, 203, 234, 36, 188, 147, 129, 193, 250, 212, 188, 212, 91, 48, 147, 118, 113, 184, 1, 223, 243, 45,
        169, 202, 29, 156, 97, 6, 6, 234, 83, 210, 198, 140, 84, 143, 78, 25, 158, 14, 44, 165, 86, 224, 88, 3,
        3, 245, 89, 97, 85, 182, 52, 73, 53, 249, 137, 1, 31, 244, 169, 171, 202, 48, 218, 44, 3, 3, 245, 37,
        57, 204, 68, 170, 203, 22, 0, 62, 53, 224, 135, 190, 244, 64, 104, 131, 53, 101, 22, 0, 220, 45, 180, 193,
        136, 121, 238, 55, 224, 135, 190, 36, 181, 57, 130, 178, 181, 129, 65, 250, 210, 219, 12, 254, 17, 0, 231, 25,
        240, 69, 159, 146, 167, 154, 96, 28, 106, 96, 128, 190, 36, 109, 204, 8, 233, 99, 192, 23, 125, 74, 90, 159,
        5, 227, 124, 3, 3, 244, 165, 35, 66, 26, 138, 36, 67, 147, 86, 129, 114, 153, 72, 90, 159, 5, 35, 151,
        250, 255, 114, 44, 116, 195, 144, 134, 34, 73, 113, 135, 1, 159, 76, 98, 39, 96, 170, 129, 1, 250, 208, 75,
        33, 141, 68, 146, 227, 103, 6, 124, 210, 151, 38, 133, 52, 212, 243, 6, 6, 232, 67, 55, 135, 52, 18, 73,
        142, 127, 55, 224, 147, 190, 52, 55, 228, 187, 210, 135, 6, 6, 232, 67, 63, 12, 101, 36, 146, 36, 59, 25,
        240, 73, 95, 250, 32, 84, 85, 235, 156, 234, 170, 15, 10, 97, 32, 146, 44, 155, 26, 240, 73, 159, 234, 17,
        194, 72, 253, 12, 12, 204, 151, 190, 26, 194, 64, 36, 89, 214, 0, 240, 153, 1, 191, 244, 37, 121, 162, 241,
        206, 126, 6, 6, 230, 75, 27, 135, 48, 16, 73, 154, 102, 3, 126, 233, 75, 82, 239, 192, 59, 71, 27, 24,
        152, 47, 125, 46, 132, 129, 72, 210, 52, 27, 240, 75, 95, 26, 28, 194, 64, 103, 26, 24, 152, 15, 201, 225,
        15, 66, 86, 229, 239, 6, 124, 211, 151, 78, 71, 0, 70, 24, 24, 152, 15, 201, 68, 19, 178, 42, 75, 13,
        248, 166, 47, 93, 132, 0, 252, 198, 192, 192, 124, 213, 254, 39, 100, 85, 150, 27, 240, 77, 211, 217, 128, 227,
        13, 12, 204, 87, 26, 48, 79, 1, 146, 214, 172, 101, 192, 47, 205, 31, 116, 187, 217, 192, 192, 124, 137, 85,
        128, 72, 107, 54, 48, 224, 147, 62, 245, 123, 4, 224, 86, 3, 3, 243, 165, 77, 66, 24, 136, 36, 203, 191,
        26, 240, 73, 159, 250, 99, 8, 35, 77, 50, 48, 48, 95, 234, 27, 194, 64, 36, 89, 190, 105, 192, 39, 125,
        74, 78, 55, 122, 39, 167, 102, 32, 236, 2, 68, 90, 243, 109, 3, 62, 233, 83, 211, 16, 128, 191, 24, 24,
        88, 210, 237, 148, 137, 89, 90, 151, 5, 107, 214, 218, 122, 11, 181, 95, 164, 156, 174, 123, 66, 27, 137, 76,
        215, 155, 107, 98, 65, 253, 73, 255, 166, 69, 15, 234, 103, 205, 211, 207, 126, 91, 191, 203, 119, 26, 178, 220,
        171, 222, 121, 160, 3, 23, 36, 157, 132, 255, 6, 224, 57, 53, 192, 125, 0, 238, 81, 35, 221, 172, 109, 155,
        101, 235, 226, 82, 221, 195, 28, 222, 74, 50, 57, 167, 20, 208, 105, 173, 254, 230, 18, 253, 172, 145, 250, 217,
        215, 182, 154, 148, 169, 218, 219, 128, 144, 22, 172, 100, 134, 174, 15, 96, 115, 0, 189, 1, 236, 14, 224, 16,
        0, 67, 1, 156, 165, 121, 56, 15, 199, 172, 14, 60, 189, 224, 151, 223, 166, 23, 223, 71, 11, 20, 118, 13,
        113, 49, 132, 84, 144, 43, 11, 222, 131, 242, 227, 26, 173, 26, 16, 107, 237, 19, 18, 134, 223, 22, 188, 7,
        39, 135, 248, 242, 59, 11, 126, 249, 127, 135, 248, 114, 66, 8, 110, 105, 224, 41, 60, 90, 30, 192, 93, 33,
        190, 156, 144, 72, 116, 211, 119, 243, 45, 1, 244, 4, 240, 21, 173, 141, 209, 136, 250, 234, 223, 110, 169, 159,
        213, 222, 215, 226, 41, 5, 239, 65, 137, 117, 69, 75, 5, 158, 89, 227, 51, 214, 212, 106, 188, 98, 140, 237,
        212, 56, 223, 208, 243, 203, 210, 162, 251, 40, 0, 39, 104, 80, 239, 188, 85, 130, 129, 69, 116, 134, 254, 237,
        177, 250, 89, 135, 232, 103, 239, 169, 223, 181, 147, 126, 247, 214, 58, 177, 132, 92, 166, 129, 233, 23, 52, 50,
        191, 72, 35, 243, 43, 60, 71, 230, 87, 167, 143, 245, 187, 222, 208, 239, 158, 163, 247, 143, 60, 109, 79, 208,
        32, 246, 197, 122, 18, 87, 124, 250, 217, 130, 159, 251, 187, 16, 134, 26, 89, 240, 203, 197, 128, 215, 3, 184,
        29, 192, 12, 29, 212, 107, 90, 171, 204, 25, 146, 236, 74, 116, 14, 97, 40, 146, 84, 37, 160, 197, 6, 124,
        209, 183, 254, 51, 132, 177, 126, 106, 96, 96, 73, 84, 78, 33, 201, 176, 183, 1, 31, 12, 33, 121, 106, 240,
        206, 57, 6, 6, 230, 91, 220, 177, 168, 54, 227, 12, 248, 96, 8, 73, 222, 128, 119, 78, 48, 48, 48, 223,
        122, 79, 227, 18, 164, 154, 71, 128, 23, 27, 240, 193, 16, 58, 46, 132, 193, 14, 50, 48, 176, 182, 178, 12,
        223, 4, 240, 87, 141, 57, 76, 215, 211, 80, 45, 25, 134, 163, 52, 43, 240, 2, 13, 20, 158, 162, 139, 153,
        4, 9, 15, 102, 162, 82, 101, 233, 166, 175, 128, 135, 168, 47, 12, 85, 223, 56, 75, 253, 228, 98, 245, 155,
        43, 213, 143, 198, 183, 202, 36, 125, 20, 192, 124, 253, 1, 113, 6, 181, 127, 202, 205, 19, 86, 104, 30, 246,
        67, 122, 35, 143, 209, 214, 77, 50, 49, 199, 0, 56, 16, 192, 215, 24, 201, 39, 70, 104, 210, 157, 173, 47,
        2, 248, 55, 245, 79, 41, 160, 251, 31, 154, 214, 62, 70, 79, 231, 61, 174, 63, 84, 101, 148, 31, 151, 44,
        92, 239, 244, 240, 24, 125, 159, 165, 191, 208, 151, 233, 141, 125, 132, 26, 111, 51, 86, 235, 33, 21, 216, 121,
        216, 28, 192, 174, 122, 42, 85, 182, 174, 127, 5, 224, 38, 125, 178, 240, 241, 84, 33, 5, 78, 188, 211, 169,
        129, 186, 105, 75, 0, 60, 2, 224, 6, 0, 63, 209, 227, 150, 178, 15, 223, 61, 196, 133, 17, 146, 25, 235,
        107, 243, 154, 33, 122, 255, 140, 215, 60, 129, 34, 247, 222, 135, 161, 90, 131, 9, 11, 10, 94, 196, 232, 80,
        23, 64, 72, 69, 249, 77, 193, 123, 79, 98, 19, 193, 184, 55, 230, 105, 164, 58, 116, 209, 142, 63, 189, 0,
        236, 162, 1, 30, 209, 145, 26, 228, 249, 174, 6, 121, 206, 213, 32, 207, 207, 53, 200, 51, 90, 131, 60, 151,
        243, 245, 35, 123, 36, 241, 235, 191, 52, 152, 55, 94, 231, 189, 181, 46, 213, 199, 241, 225, 186, 237, 221, 58,
        171, 116, 127, 141, 61, 201, 187, 254, 70, 17, 146, 200, 138, 158, 198, 149, 32, 101, 48, 174, 46, 120, 17, 175,
        122, 248, 174, 13, 244, 92, 244, 65, 186, 173, 113, 182, 222, 180, 99, 245, 192, 145, 44, 50, 79, 234, 83, 137,
        175, 166, 14, 167, 122, 184, 110, 98, 151, 179, 61, 249, 137, 107, 85, 60, 228, 21, 0, 79, 105, 141, 139, 91,
        53, 183, 228, 215, 186, 136, 12, 213, 31, 161, 29, 1, 124, 190, 131, 215, 190, 208, 194, 211, 247, 57, 13, 148,
        222, 94, 167, 192, 59, 78, 75, 16, 68, 86, 222, 27, 181, 144, 193, 139, 17, 219, 144, 55, 107, 32, 146, 228,
        199, 86, 6, 210, 209, 151, 233, 153, 131, 25, 90, 185, 87, 158, 58, 191, 175, 79, 169, 59, 213, 168, 86, 221,
        85, 239, 169, 104, 73, 64, 45, 12, 108, 96, 176, 123, 104, 224, 111, 176, 6, 50, 38, 104, 96, 240, 157, 200,
        147, 80, 79, 82, 242, 137, 175, 2, 249, 69, 222, 103, 24, 240, 45, 215, 192, 46, 217, 120, 189, 111, 134, 232,
        107, 72, 209, 191, 151, 220, 150, 96, 108, 107, 192, 64, 101, 72, 12, 79, 242, 225, 18, 3, 62, 229, 74, 146,
        156, 118, 13, 70, 167, 204, 154, 40, 214, 106, 32, 218, 63, 164, 33, 73, 105, 28, 92, 82, 242, 141, 51, 160,
        37, 33, 183, 0, 91, 120, 168, 66, 198, 148, 226, 15, 36, 93, 250, 101, 214, 244, 211, 213, 145, 188, 230, 4,
        103, 172, 129, 129, 150, 165, 55, 180, 138, 11, 73, 15, 73, 21, 127, 203, 128, 15, 185, 212, 155, 130, 174, 202,
        48, 3, 3, 45, 83, 207, 105, 234, 38, 73, 43, 226, 95, 52, 115, 206, 101, 164, 147, 202, 48, 110, 89, 135,
        130, 44, 73, 246, 122, 183, 41, 195, 184, 196, 203, 47, 255, 203, 6, 124, 198, 69, 208, 151, 202, 48, 112, 231,
        138, 4, 2, 87, 213, 66, 77, 76, 34, 118, 217, 89, 95, 219, 92, 5, 245, 126, 153, 219, 215, 69, 211, 18,
        115, 211, 82, 61, 185, 72, 236, 113, 164, 38, 218, 184, 138, 106, 74, 153, 198, 206, 177, 62, 96, 81, 173, 212,
        98, 17, 44, 40, 106, 39, 201, 231, 23, 13, 100, 202, 229, 170, 139, 202, 52, 250, 190, 6, 6, 108, 97, 203,
        69, 250, 202, 147, 184, 239, 251, 69, 251, 229, 229, 174, 254, 101, 26, 126, 109, 0, 31, 25, 24, 116, 108, 53,
        235, 129, 15, 82, 46, 146, 236, 114, 162, 230, 106, 196, 246, 1, 103, 64, 203, 180, 198, 97, 169, 84, 53, 14,
        208, 214, 211, 64, 144, 50, 76, 228, 159, 216, 190, 129, 99, 233, 85, 209, 212, 24, 19, 113, 190, 129, 129, 91,
        146, 84, 75, 186, 66, 235, 195, 17, 255, 124, 65, 11, 188, 150, 209, 177, 199, 37, 38, 57, 165, 91, 58, 125,
        13, 12, 220, 162, 150, 104, 144, 116, 189, 24, 147, 146, 33, 235, 105, 29, 136, 42, 165, 244, 186, 6, 213, 39,
        214, 123, 216, 107, 6, 6, 111, 85, 139, 53, 58, 205, 250, 2, 237, 99, 11, 173, 206, 147, 107, 237, 126, 231,
        73, 82, 16, 199, 124, 157, 178, 170, 191, 26, 252, 1, 192, 215, 99, 78, 84, 66, 124, 83, 237, 85, 180, 0,
        109, 213, 53, 42, 230, 100, 237, 107, 36, 3, 234, 149, 68, 142, 124, 62, 167, 13, 74, 184, 125, 248, 143, 136,
        61, 46, 212, 106, 80, 177, 231, 200, 37, 166, 168, 199, 214, 187, 232, 13, 24, 99, 224, 243, 180, 172, 88, 11,
        18, 124, 59, 13, 192, 243, 6, 38, 165, 158, 86, 106, 27, 232, 243, 52, 170, 93, 69, 122, 105, 221, 60, 57,
        94, 94, 245, 36, 30, 215, 78, 189, 167, 137, 80, 81, 153, 16, 105, 240, 63, 106, 227, 122, 58, 107, 235, 175,
        215, 13, 76, 144, 107, 160, 148, 243, 72, 109, 83, 149, 235, 46, 194, 134, 90, 3, 82, 30, 89, 249, 75, 15,
        47, 186, 30, 6, 216, 47, 98, 180, 253, 176, 26, 215, 213, 93, 107, 23, 164, 246, 235, 34, 215, 59, 87, 175,
        253, 56, 61, 125, 41, 79, 90, 41, 209, 69, 139, 169, 156, 160, 85, 106, 231, 36, 242, 138, 230, 18, 147, 137,
        246, 246, 157, 35, 22, 94, 88, 169, 191, 40, 181, 30, 131, 164, 158, 251, 34, 3, 147, 213, 209, 6, 168, 79,
        107, 161, 200, 31, 107, 161, 213, 126, 6, 182, 26, 215, 213, 237, 224, 65, 26, 219, 24, 175, 61, 240, 62, 54,
        96, 179, 220, 245, 134, 165, 243, 40, 35, 35, 27, 99, 82, 157, 46, 191, 91, 104, 223, 53, 151, 233, 123, 224,
        92, 205, 142, 187, 81, 147, 145, 126, 160, 77, 45, 6, 107, 95, 133, 61, 26, 60, 202, 220, 87, 23, 206, 193,
        250, 57, 195, 181, 116, 251, 4, 237, 199, 32, 223, 199, 237, 57, 68, 149, 148, 20, 55, 195, 46, 6, 12, 50,
        189, 78, 62, 244, 58, 218, 165, 213, 85, 64, 210, 87, 225, 46, 237, 185, 32, 55, 243, 38, 13, 158, 21, 111,
        210, 46, 75, 59, 233, 103, 220, 17, 177, 87, 3, 133, 213, 202, 92, 189, 202, 167, 13, 24, 101, 98, 157, 170,
        168, 157, 181, 33, 131, 203, 84, 139, 244, 88, 168, 180, 174, 242, 205, 70, 250, 152, 95, 181, 58, 123, 206, 160,
        30, 131, 65, 190, 103, 192, 48, 181, 118, 7, 90, 144, 120, 193, 31, 13, 92, 167, 79, 173, 208, 71, 194, 90,
        175, 65, 62, 223, 251, 165, 173, 59, 19, 117, 16, 77, 210, 231, 210, 28, 221, 141, 228, 107, 47, 47, 240, 120,
        180, 166, 118, 95, 113, 25, 232, 89, 45, 133, 85, 54, 125, 52, 23, 35, 246, 248, 171, 166, 37, 53, 90, 136,
        69, 231, 26, 3, 6, 114, 26, 137, 174, 23, 33, 221, 56, 131, 179, 12, 127, 6, 208, 13, 241, 88, 87, 27,
        181, 198, 182, 67, 149, 52, 22, 134, 233, 99, 104, 223, 189, 200, 17, 201, 190, 9, 23, 56, 189, 164, 140, 46,
        48, 5, 169, 82, 235, 45, 23, 81, 43, 181, 211, 176, 105, 238, 54, 96, 168, 150, 71, 37, 105, 49, 94, 143,
        189, 117, 159, 221, 37, 36, 217, 146, 179, 198, 112, 3, 118, 201, 93, 147, 145, 0, 251, 27, 48, 84, 139, 228,
        28, 121, 17, 142, 55, 244, 228, 82, 79, 35, 96, 151, 11, 13, 216, 39, 103, 245, 71, 34, 60, 99, 192, 88,
        141, 60, 5, 164, 226, 188, 38, 114, 191, 235, 48, 218, 128, 157, 114, 212, 108, 67, 175, 124, 117, 57, 198, 128,
        193, 90, 36, 55, 118, 81, 126, 105, 224, 122, 219, 210, 95, 116, 247, 194, 58, 18, 124, 101, 189, 72, 120, 151,
        100, 101, 38, 131, 56, 193, 11, 6, 140, 230, 52, 210, 223, 200, 145, 201, 115, 13, 30, 92, 145, 228, 155, 30,
        72, 135, 30, 137, 157, 198, 116, 198, 53, 175, 204, 174, 63, 190, 24, 106, 192, 112, 45, 106, 180, 155, 207, 129,
        0, 222, 53, 112, 221, 78, 99, 19, 114, 226, 50, 53, 118, 7, 240, 169, 1, 251, 229, 160, 163, 145, 32, 107,
        232, 57, 119, 103, 64, 242, 72, 218, 40, 210, 22, 252, 118, 3, 169, 189, 167, 35, 93, 46, 55, 48, 247, 169,
        235, 121, 75, 167, 254, 26, 229, 59, 6, 12, 232, 244, 145, 94, 90, 70, 183, 183, 236, 217, 204, 18, 175, 85,
        78, 217, 221, 2, 96, 136, 54, 96, 73, 153, 117, 12, 253, 8, 164, 170, 193, 72, 24, 121, 111, 121, 202, 128,
        17, 125, 108, 159, 245, 210, 42, 181, 179, 58, 120, 222, 253, 67, 125, 63, 254, 171, 54, 20, 185, 73, 175, 109,
        136, 150, 7, 75, 38, 210, 91, 144, 1, 6, 230, 62, 229, 67, 63, 77, 72, 28, 43, 14, 240, 138, 199, 64,
        138, 28, 59, 222, 14, 192, 174, 0, 14, 6, 112, 148, 230, 63, 12, 104, 165, 93, 181, 104, 71, 63, 205, 144,
        220, 60, 131, 95, 244, 246, 50, 217, 192, 252, 167, 168, 189, 144, 9, 211, 12, 24, 211, 233, 227, 60, 41, 159,
        29, 120, 122, 16, 141, 234, 78, 100, 68, 111, 35, 45, 157, 164, 94, 0, 137, 195, 120, 3, 243, 159, 138, 150,
        235, 43, 103, 86, 92, 105, 192, 176, 159, 36, 182, 159, 158, 19, 189, 12, 230, 87, 56, 163, 146, 122, 11, 217,
        241, 121, 35, 213, 100, 138, 158, 15, 32, 254, 249, 147, 129, 249, 79, 161, 216, 103, 55, 100, 138, 133, 228, 160,
        102, 93, 140, 72, 249, 244, 55, 48, 255, 214, 53, 4, 25, 35, 91, 26, 247, 27, 48, 178, 148, 214, 38, 113,
        230, 159, 121, 1, 104, 83, 247, 228, 176, 237, 87, 143, 109, 0, 44, 139, 108, 232, 15, 0, 252, 75, 108, 67,
        84, 148, 31, 25, 184, 209, 44, 106, 105, 7, 146, 213, 146, 227, 28, 3, 6, 191, 189, 10, 171, 173, 65, 182,
        53, 48, 247, 22, 117, 6, 42, 132, 228, 54, 255, 143, 1, 163, 51, 32, 24, 135, 57, 6, 230, 222, 25, 210,
        172, 20, 79, 251, 117, 148, 237, 245, 81, 60, 182, 241, 43, 181, 242, 26, 225, 23, 6, 230, 221, 25, 122, 244,
        151, 167, 162, 74, 98, 165, 151, 192, 184, 4, 27, 112, 166, 76, 172, 134, 178, 22, 117, 18, 42, 206, 157, 6,
        38, 65, 244, 136, 86, 9, 38, 225, 233, 102, 36, 51, 212, 69, 214, 109, 177, 39, 194, 2, 146, 153, 247, 166,
        129, 201, 112, 90, 192, 226, 154, 20, 74, 47, 103, 192, 108, 3, 243, 237, 34, 39, 252, 132, 104, 225, 150, 36,
        123, 26, 251, 69, 88, 169, 249, 10, 167, 1, 232, 25, 219, 56, 153, 114, 139, 129, 121, 118, 145, 180, 66, 43,
        38, 145, 68, 234, 202, 47, 0, 48, 69, 43, 220, 200, 22, 230, 201, 122, 4, 216, 151, 178, 59, 248, 81, 128,
        159, 27, 152, 87, 23, 73, 231, 197, 54, 190, 69, 154, 12, 197, 3, 202, 214, 153, 168, 30, 195, 12, 216, 221,
        69, 106, 231, 198, 252, 147, 54, 88, 223, 80, 53, 225, 50, 117, 44, 170, 199, 16, 3, 118, 119, 17, 170, 251,
        242, 28, 74, 129, 252, 128, 247, 13, 76, 86, 153, 26, 136, 234, 241, 45, 3, 118, 119, 37, 234, 189, 42, 239,
        247, 55, 202, 190, 198, 130, 130, 161, 117, 0, 170, 199, 1, 6, 236, 238, 74, 146, 248, 242, 62, 177, 13, 158,
        26, 103, 26, 152, 56, 46, 0, 225, 168, 210, 2, 112, 106, 108, 99, 167, 202, 21, 6, 38, 143, 11, 64, 24,
        170, 178, 0, 92, 18, 219, 208, 41, 35, 209, 210, 9, 6, 38, 145, 11, 128, 127, 170, 176, 0, 220, 196, 136,
        127, 199, 145, 28, 253, 187, 13, 76, 38, 23, 0, 191, 228, 190, 0, 220, 151, 72, 51, 215, 100, 114, 199, 45,
        28, 31, 230, 2, 224, 143, 3, 50, 63, 222, 219, 53, 182, 129, 115, 67, 246, 79, 31, 55, 48, 185, 92, 0,
        252, 144, 235, 2, 240, 180, 230, 179, 144, 0, 108, 164, 45, 181, 98, 79, 50, 23, 128, 142, 147, 227, 2, 48,
        27, 192, 134, 177, 13, 155, 59, 27, 3, 152, 107, 96, 178, 185, 0, 116, 140, 3, 50, 188, 249, 123, 196, 54,
        106, 85, 144, 71, 172, 71, 13, 76, 58, 23, 128, 246, 147, 211, 2, 240, 4, 143, 246, 198, 137, 9, 60, 100,
        96, 242, 185, 0, 84, 123, 1, 120, 16, 64, 247, 216, 198, 172, 42, 235, 2, 152, 110, 192, 9, 184, 0, 84,
        115, 1, 152, 198, 104, 127, 124, 100, 175, 245, 247, 6, 156, 129, 11, 64, 181, 22, 128, 9, 172, 35, 105, 7,
        201, 182, 26, 97, 192, 41, 184, 0, 84, 99, 1, 24, 197, 12, 63, 155, 156, 158, 232, 41, 66, 46, 0, 233,
        180, 237, 30, 22, 219, 112, 164, 54, 123, 0, 88, 100, 192, 89, 184, 0, 228, 181, 0, 188, 199, 35, 189, 105,
        245, 31, 124, 214, 128, 211, 112, 1, 200, 99, 1, 120, 94, 11, 213, 144, 132, 232, 174, 117, 215, 99, 59, 15,
        23, 128, 180, 23, 128, 91, 245, 44, 10, 73, 16, 9, 212, 156, 5, 224, 19, 3, 142, 196, 5, 32, 173, 5,
        96, 133, 86, 170, 102, 176, 47, 3, 190, 10, 224, 21, 3, 78, 197, 5, 32, 141, 5, 224, 53, 0, 223, 136,
        109, 32, 226, 151, 141, 180, 36, 115, 108, 231, 226, 2, 96, 123, 1, 184, 149, 7, 122, 242, 230, 40, 131, 85,
        135, 185, 0, 196, 215, 18, 0, 167, 196, 54, 10, 41, 135, 158, 154, 195, 29, 219, 233, 184, 0, 216, 208, 12,
        0, 91, 197, 54, 8, 41, 151, 38, 93, 241, 255, 110, 192, 1, 185, 0, 196, 209, 50, 13, 244, 117, 138, 109,
        12, 18, 143, 205, 12, 108, 23, 114, 1, 40, 95, 83, 0, 108, 25, 219, 8, 196, 14, 223, 6, 240, 58, 23,
        128, 236, 23, 128, 133, 0, 6, 197, 30, 60, 177, 201, 58, 122, 168, 232, 99, 46, 0, 217, 45, 0, 203, 245,
        16, 15, 147, 122, 72, 93, 182, 3, 112, 71, 137, 206, 57, 0, 213, 99, 64, 137, 246, 149, 237, 95, 246, 229,
        35, 13, 179, 27, 128, 135, 75, 112, 208, 157, 81, 61, 250, 149, 84, 158, 155, 9, 61, 164, 195, 28, 30, 240,
        112, 209, 10, 173, 108, 84, 53, 228, 81, 252, 211, 64, 54, 149, 162, 177, 135, 197, 30, 32, 201, 139, 78, 26,
        60, 154, 227, 217, 89, 229, 9, 163, 170, 248, 110, 246, 242, 12, 128, 35, 185, 173, 71, 66, 231, 15, 28, 174,
        149, 96, 125, 56, 237, 119, 81, 93, 134, 121, 178, 225, 99, 0, 14, 229, 193, 29, 18, 35, 70, 48, 177, 3,
        143, 178, 47, 1, 88, 11, 213, 174, 231, 248, 98, 59, 109, 247, 25, 128, 73, 21, 13, 160, 18, 99, 72, 132,
        249, 170, 6, 207, 24, 44, 215, 234, 69, 85, 103, 175, 6, 203, 184, 45, 6, 48, 82, 139, 190, 16, 98, 138,
        181, 1, 12, 213, 232, 115, 45, 39, 150, 39, 134, 227, 99, 95, 172, 33, 78, 210, 95, 244, 90, 54, 155, 9,
        224, 88, 181, 49, 33, 230, 217, 17, 192, 37, 0, 22, 172, 166, 182, 156, 188, 175, 146, 127, 228, 112, 253, 117,
        111, 109, 171, 5, 106, 195, 94, 177, 47, 142, 144, 246, 210, 164, 177, 130, 171, 1, 140, 1, 176, 105, 236, 11,
        50, 204, 166, 106, 163, 171, 213, 102, 12, 234, 17, 66, 8, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33,
        132, 16, 66, 8, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8,
        33, 4, 85, 227, 255, 0, 214, 186, 226, 213, 78, 134, 227, 167, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66,
        96, 130,
    ];

    pub const BMC_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 180, 0, 0, 0, 180,
        8, 6, 0, 0, 0, 61, 205, 6, 50, 0, 0, 32, 0, 73, 68, 65, 84, 120, 156, 237, 189, 121, 144, 36,
        247, 117, 223, 249, 249, 253, 50, 179, 238, 234, 234, 99, 186, 231, 30, 96, 112, 104, 112, 19, 36, 8, 130, 32,
        41, 30, 226, 33, 194, 164, 184, 210, 82, 164, 165, 8, 217, 148, 76, 123, 55, 100, 71, 172, 215, 94, 237, 202,
        75, 203, 114, 200, 135, 188, 138, 160, 188, 182, 35, 44, 89, 97, 202, 14, 145, 182, 164, 21, 151, 52, 13, 203,
        36, 32, 241, 18, 47, 128, 4, 169, 193, 13, 12, 48, 131, 185, 143, 190, 143, 186, 43, 51, 127, 63, 255, 241,
        50, 171, 170, 187, 171, 6, 221, 51, 221, 51, 85, 57, 253, 141, 168, 169, 158, 58, 178, 50, 171, 190, 249, 242,
        253, 222, 251, 190, 247, 20, 215, 16, 246, 68, 207, 135, 93, 32, 13, 228, 129, 125, 192, 33, 224, 8, 112, 79,
        244, 247, 30, 32, 27, 61, 95, 136, 94, 171, 182, 127, 111, 119, 0, 88, 160, 9, 84, 128, 42, 80, 3, 166,
        129, 179, 192, 115, 192, 49, 224, 12, 112, 33, 122, 190, 9, 4, 107, 55, 162, 110, 189, 70, 123, 203, 53, 36,
        198, 26, 50, 123, 8, 65, 167, 128, 219, 129, 55, 35, 4, 190, 35, 122, 172, 0, 164, 162, 253, 139, 111, 176,
        67, 228, 235, 5, 219, 117, 31, 223, 90, 8, 209, 103, 128, 151, 129, 231, 129, 31, 2, 175, 70, 143, 85, 1,
        63, 222, 192, 181, 34, 245, 182, 19, 100, 13, 145, 11, 192, 110, 224, 62, 224, 237, 192, 59, 128, 91, 129, 49,
        64, 95, 171, 125, 218, 193, 150, 34, 38, 187, 1, 22, 129, 227, 192, 119, 163, 219, 179, 136, 69, 175, 196, 47,
        222, 110, 98, 111, 27, 121, 214, 16, 121, 12, 184, 13, 120, 39, 240, 147, 192, 27, 129, 137, 237, 252, 252, 29,
        92, 87, 88, 96, 30, 56, 10, 60, 14, 124, 27, 177, 220, 139, 241, 11, 182, 139, 216, 91, 78, 168, 53, 68,
        30, 69, 92, 137, 15, 2, 143, 0, 119, 35, 62, 240, 14, 110, 28, 52, 129, 23, 128, 175, 0, 127, 134, 88,
        237, 37, 0, 2, 80, 71, 182, 246, 195, 182, 148, 208, 93, 100, 206, 34, 68, 254, 16, 240, 63, 33, 68, 246,
        182, 242, 179, 118, 48, 116, 8, 16, 63, 251, 81, 224, 79, 129, 231, 81, 212, 177, 91, 107, 173, 183, 132, 208,
        107, 172, 242, 205, 192, 135, 129, 143, 1, 15, 34, 228, 222, 193, 14, 98, 52, 128, 167, 128, 63, 65, 136, 125,
        42, 126, 98, 43, 136, 125, 213, 132, 94, 99, 149, 223, 14, 252, 117, 196, 197, 152, 188, 218, 109, 239, 32, 209,
        152, 5, 30, 3, 62, 7, 124, 7, 168, 195, 213, 147, 250, 170, 8, 221, 69, 230, 221, 192, 199, 17, 50, 223,
        143, 196, 150, 119, 176, 131, 215, 67, 8, 60, 13, 252, 1, 98, 177, 167, 225, 234, 72, 125, 69, 132, 182, 47,
        19, 123, 196, 10, 137, 29, 255, 109, 224, 163, 192, 222, 43, 223, 149, 29, 220, 192, 184, 8, 124, 1, 248, 93,
        224, 37, 192, 226, 131, 186, 99, 243, 27, 218, 52, 161, 237, 241, 232, 93, 22, 141, 226, 173, 192, 175, 0, 239,
        71, 98, 204, 59, 216, 193, 149, 162, 2, 252, 57, 240, 105, 44, 79, 162, 48, 88, 80, 183, 109, 110, 35, 155,
        119, 13, 36, 140, 238, 161, 120, 31, 240, 171, 192, 195, 72, 86, 111, 7, 59, 184, 26, 20, 144, 168, 216, 56,
        138, 223, 194, 242, 85, 177, 211, 155, 195, 166, 44, 116, 100, 157, 61, 224, 35, 192, 167, 144, 140, 223, 142, 191,
        188, 131, 173, 68, 128, 196, 170, 127, 19, 120, 20, 139, 191, 25, 43, 189, 97, 66, 219, 19, 128, 197, 67, 241,
        17, 224, 31, 33, 113, 102, 103, 83, 187, 186, 131, 29, 108, 12, 33, 18, 179, 254, 167, 88, 30, 69, 225, 111,
        116, 161, 168, 95, 255, 37, 237, 104, 134, 19, 185, 25, 159, 98, 135, 204, 59, 216, 94, 56, 8, 199, 62, 21,
        113, 206, 233, 163, 212, 92, 135, 215, 37, 116, 180, 33, 13, 60, 132, 248, 204, 247, 177, 67, 230, 29, 108, 63,
        28, 132, 107, 191, 138, 112, 79, 111, 132, 212, 27, 177, 208, 113, 104, 238, 87, 128, 183, 114, 163, 250, 204, 106,
        205, 77, 111, 195, 109, 237, 103, 236, 192, 133, 118, 36, 237, 14, 54, 240, 173, 92, 150, 156, 209, 25, 177, 27,
        248, 101, 224, 125, 36, 89, 88, 212, 139, 68, 145, 48, 210, 90, 48, 6, 172, 85, 248, 33, 248, 129, 34, 52,
        242, 188, 49, 138, 32, 0, 19, 42, 172, 101, 99, 80, 160, 20, 184, 142, 197, 113, 45, 74, 203, 71, 59, 14,
        120, 174, 197, 117, 44, 90, 69, 187, 212, 111, 191, 54, 250, 89, 195, 143, 52, 194, 189, 115, 192, 63, 183, 39,
        152, 190, 156, 63, 221, 151, 208, 17, 153, 179, 192, 207, 2, 255, 51, 80, 220, 194, 157, 188, 190, 88, 107, 5,
        141, 144, 180, 233, 43, 90, 190, 162, 229, 67, 173, 166, 169, 84, 20, 77, 95, 83, 174, 40, 26, 77, 69, 189,
        161, 153, 93, 208, 204, 45, 58, 84, 235, 26, 99, 160, 217, 84, 172, 84, 52, 245, 166, 252, 127, 163, 240, 92,
        75, 33, 103, 40, 228, 13, 174, 11, 142, 134, 82, 209, 176, 107, 44, 100, 124, 52, 36, 157, 178, 228, 178, 150,
        66, 214, 144, 201, 88, 70, 70, 228, 62, 237, 89, 210, 41, 75, 218, 181, 29, 171, 222, 45, 187, 79, 38, 138,
        72, 226, 238, 85, 224, 51, 246, 4, 245, 126, 164, 190, 156, 133, 214, 136, 0, 255, 23, 145, 210, 168, 225, 70,
        236, 38, 0, 161, 15, 213, 134, 102, 105, 69, 179, 184, 164, 89, 92, 114, 56, 63, 237, 114, 113, 214, 97, 126,
        209, 97, 113, 69, 115, 105, 214, 101, 122, 206, 161, 209, 84, 84, 106, 154, 86, 75, 225, 7, 80, 111, 106, 177,
        200, 38, 226, 143, 149, 141, 111, 150, 75, 114, 46, 217, 246, 73, 21, 91, 232, 84, 68, 88, 215, 133, 108, 198,
        144, 203, 90, 138, 121, 195, 129, 61, 1, 83, 19, 33, 187, 198, 66, 246, 76, 6, 28, 218, 27, 50, 49, 22,
        50, 54, 102, 24, 43, 133, 20, 178, 22, 215, 181, 29, 130, 111, 226, 228, 26, 18, 236, 3, 62, 129, 84, 199,
        124, 141, 62, 71, 216, 211, 39, 137, 172, 243, 97, 224, 55, 128, 159, 99, 152, 165, 159, 209, 242, 213, 111, 41,
        102, 230, 29, 206, 95, 116, 57, 126, 218, 227, 181, 179, 46, 175, 158, 74, 113, 234, 156, 203, 220, 162, 195, 226,
        178, 166, 90, 143, 200, 26, 145, 84, 1, 40, 185, 252, 67, 116, 249, 239, 186, 223, 14, 88, 219, 57, 81, 44,
        226, 230, 216, 232, 1, 165, 196, 146, 103, 50, 150, 241, 82, 200, 174, 49, 195, 77, 251, 2, 110, 63, 220, 226,
        150, 131, 1, 183, 28, 106, 177, 127, 79, 200, 238, 93, 33, 249, 156, 145, 95, 55, 114, 141, 18, 2, 31, 248,
        99, 224, 31, 3, 39, 123, 89, 233, 117, 63, 77, 151, 171, 241, 73, 224, 215, 25, 86, 213, 92, 100, 141, 231,
        151, 28, 142, 157, 240, 120, 246, 165, 52, 63, 122, 62, 205, 203, 39, 82, 156, 62, 239, 178, 92, 209, 248, 190,
        144, 69, 105, 208, 74, 8, 179, 157, 100, 221, 42, 196, 62, 189, 177, 178, 179, 158, 107, 41, 228, 13, 251, 247,
        4, 220, 118, 40, 224, 13, 119, 54, 185, 247, 72, 139, 187, 127, 172, 201, 193, 61, 1, 142, 71, 146, 136, 61,
        11, 252, 19, 224, 247, 97, 189, 235, 209, 143, 208, 15, 2, 191, 13, 252, 248, 118, 239, 221, 150, 35, 114, 45,
        230, 23, 29, 190, 127, 52, 195, 215, 191, 151, 229, 251, 207, 164, 57, 113, 218, 99, 185, 236, 96, 44, 56, 122,
        120, 200, 187, 17, 88, 43, 183, 208, 200, 1, 229, 178, 134, 125, 83, 33, 111, 188, 171, 201, 187, 223, 90, 231,
        221, 111, 173, 115, 248, 160, 47, 63, 118, 50, 72, 253, 45, 36, 242, 241, 212, 101, 9, 29, 145, 121, 20, 248,
        123, 209, 27, 114, 215, 98, 239, 182, 12, 74, 220, 133, 231, 95, 73, 241, 199, 143, 22, 121, 236, 91, 57, 94,
        59, 235, 209, 106, 129, 214, 114, 187, 17, 96, 162, 232, 139, 86, 150, 169, 93, 33, 111, 123, 83, 131, 159, 255,
        169, 10, 63, 241, 182, 26, 217, 140, 77, 130, 127, 93, 3, 62, 13, 252, 191, 192, 82, 55, 169, 215, 46, 10,
        21, 112, 47, 162, 213, 24, 58, 50, 91, 11, 79, 30, 205, 240, 175, 255, 99, 137, 111, 60, 153, 163, 82, 211,
        56, 90, 22, 88, 219, 137, 110, 191, 119, 67, 80, 93, 125, 25, 182, 225, 42, 161, 21, 104, 71, 118, 102, 122,
        214, 225, 209, 175, 230, 57, 126, 218, 99, 122, 206, 225, 231, 62, 92, 33, 151, 53, 195, 110, 169, 115, 8, 71,
        191, 138, 20, 7, 180, 143, 166, 253, 83, 119, 89, 231, 159, 4, 238, 186, 166, 187, 183, 21, 208, 112, 252, 53,
        143, 223, 251, 195, 18, 143, 127, 43, 79, 16, 74, 156, 247, 74, 17, 95, 198, 227, 133, 89, 188, 72, 83, 74,
        182, 169, 16, 139, 239, 58, 114, 194, 120, 158, 197, 141, 195, 104, 175, 131, 48, 132, 32, 148, 168, 73, 24, 42,
        194, 48, 94, 136, 2, 86, 34, 38, 42, 250, 172, 56, 14, 221, 142, 73, 111, 18, 142, 35, 199, 241, 252, 177,
        20, 255, 246, 115, 35, 140, 20, 66, 62, 250, 193, 170, 108, 107, 184, 73, 125, 23, 82, 25, 245, 188, 61, 193,
        98, 108, 165, 187, 109, 151, 66, 154, 190, 60, 194, 176, 201, 65, 149, 196, 131, 191, 241, 68, 150, 175, 63, 145,
        197, 15, 228, 135, 220, 40, 172, 141, 8, 101, 21, 74, 91, 60, 23, 210, 41, 75, 54, 109, 40, 228, 45, 147,
        227, 1, 227, 37, 67, 58, 109, 25, 29, 9, 41, 230, 44, 218, 129, 66, 206, 80, 42, 26, 138, 121, 67, 62,
        39, 225, 54, 173, 46, 207, 18, 107, 163, 240, 95, 67, 81, 173, 107, 202, 85, 205, 74, 89, 211, 104, 42, 130,
        16, 22, 87, 28, 42, 85, 77, 173, 46, 81, 153, 133, 37, 135, 70, 75, 81, 107, 40, 124, 95, 17, 4, 194,
        106, 165, 236, 134, 93, 168, 248, 68, 120, 245, 84, 138, 63, 250, 111, 69, 238, 191, 171, 197, 109, 135, 125, 145,
        0, 13, 47, 82, 8, 161, 31, 5, 126, 64, 116, 122, 118, 19, 58, 143, 44, 2, 239, 190, 230, 187, 118, 181,
        136, 22, 129, 63, 122, 46, 195, 194, 146, 131, 179, 9, 203, 236, 56, 150, 137, 81, 137, 243, 238, 153, 12, 184,
        121, 127, 192, 225, 131, 1, 19, 99, 33, 163, 35, 134, 82, 193, 48, 58, 18, 146, 203, 10, 137, 61, 207, 226,
        56, 157, 16, 154, 227, 88, 185, 215, 29, 235, 253, 122, 176, 86, 69, 126, 174, 44, 228, 130, 200, 66, 91, 3,
        65, 160, 162, 27, 172, 148, 53, 139, 43, 14, 213, 170, 98, 110, 201, 225, 252, 37, 151, 87, 78, 121, 92, 156,
        113, 185, 48, 237, 48, 61, 239, 80, 111, 104, 194, 80, 126, 77, 125, 25, 11, 174, 148, 92, 25, 158, 121, 41,
        205, 119, 126, 152, 225, 182, 155, 54, 45, 53, 30, 68, 220, 141, 228, 74, 94, 32, 106, 102, 227, 194, 170, 20,
        247, 79, 50, 140, 233, 109, 5, 115, 139, 154, 147, 231, 92, 66, 179, 113, 235, 172, 20, 60, 120, 111, 147, 255,
        253, 151, 150, 184, 243, 54, 159, 92, 78, 178, 113, 169, 200, 125, 208, 58, 74, 65, 247, 211, 86, 92, 241, 37,
        219, 174, 255, 187, 79, 218, 221, 68, 174, 79, 96, 148, 100, 51, 27, 138, 122, 93, 49, 187, 224, 112, 242, 156,
        203, 153, 11, 30, 199, 78, 120, 188, 240, 106, 138, 147, 231, 60, 86, 42, 186, 111, 10, 94, 71, 39, 254, 83,
        207, 102, 248, 153, 15, 84, 41, 141, 152, 97, 95, 32, 166, 17, 206, 126, 201, 158, 160, 162, 110, 237, 88, 104,
        15, 120, 3, 210, 209, 104, 40, 33, 11, 161, 205, 189, 199, 90, 88, 88, 118, 120, 246, 88, 26, 165, 224, 166,
        253, 1, 99, 165, 16, 178, 160, 210, 22, 171, 20, 6, 80, 86, 44, 242, 6, 93, 228, 43, 131, 237, 220, 181,
        111, 145, 63, 109, 140, 100, 55, 253, 150, 228, 36, 71, 138, 150, 201, 201, 144, 187, 239, 104, 17, 134, 208, 106,
        42, 230, 23, 29, 126, 240, 76, 154, 207, 125, 169, 200, 247, 159, 201, 208, 108, 169, 117, 251, 170, 20, 180, 2,
        56, 125, 222, 229, 210, 156, 75, 105, 180, 53, 236, 132, 6, 225, 236, 125, 72, 211, 72, 223, 141, 172, 115, 30,
        120, 27, 210, 158, 107, 248, 96, 97, 106, 87, 200, 145, 195, 45, 190, 251, 195, 204, 166, 222, 250, 234, 41, 143,
        79, 127, 102, 148, 66, 214, 48, 62, 106, 152, 24, 13, 153, 154, 8, 185, 229, 38, 159, 221, 19, 162, 171, 40,
        21, 12, 133, 156, 101, 98, 52, 100, 164, 104, 240, 92, 241, 95, 61, 151, 78, 186, 25, 86, 47, 224, 214, 248,
        183, 22, 192, 116, 22, 155, 49, 140, 1, 223, 143, 22, 134, 70, 124, 229, 197, 101, 205, 210, 138, 67, 173, 33,
        150, 120, 185, 172, 57, 125, 206, 227, 220, 37, 151, 32, 132, 93, 99, 33, 239, 123, 71, 157, 247, 191, 163, 198,
        174, 241, 144, 172, 103, 25, 41, 24, 14, 30, 8, 184, 235, 199, 124, 126, 237, 183, 199, 249, 214, 15, 178, 61,
        181, 37, 214, 194, 249, 75, 46, 167, 207, 185, 28, 185, 189, 181, 169, 239, 106, 64, 49, 129, 180, 207, 248, 134,
        61, 193, 82, 108, 161, 167, 162, 7, 135, 51, 213, 96, 96, 98, 52, 228, 237, 15, 52, 248, 179, 111, 231, 56,
        115, 193, 221, 176, 219, 97, 45, 180, 90, 138, 133, 150, 195, 194, 178, 195, 241, 83, 30, 168, 56, 110, 109, 35,
        245, 155, 44, 18, 71, 10, 134, 209, 17, 89, 28, 122, 142, 252, 191, 144, 179, 237, 16, 153, 214, 242, 186, 148,
        39, 138, 57, 199, 233, 72, 43, 130, 32, 114, 25, 90, 10, 223, 239, 132, 249, 154, 45, 197, 114, 69, 83, 107,
        104, 76, 8, 149, 154, 238, 164, 225, 67, 217, 183, 48, 242, 181, 109, 180, 112, 5, 203, 55, 158, 204, 114, 226,
        140, 203, 223, 254, 133, 21, 38, 198, 66, 148, 1, 79, 89, 238, 57, 210, 228, 231, 62, 92, 225, 185, 151, 83,
        204, 45, 58, 235, 34, 35, 10, 69, 185, 170, 153, 153, 119, 146, 96, 157, 65, 190, 226, 119, 32, 28, 94, 114,
        17, 183, 227, 118, 164, 153, 226, 112, 194, 138, 223, 252, 238, 183, 214, 249, 217, 71, 170, 252, 135, 207, 23, 89,
        46, 235, 43, 203, 6, 70, 175, 55, 38, 150, 134, 202, 3, 43, 21, 152, 93, 112, 34, 235, 218, 103, 163, 170,
        75, 166, 212, 79, 138, 138, 90, 239, 123, 183, 67, 104, 182, 179, 191, 106, 253, 38, 98, 109, 9, 192, 244, 188,
        203, 231, 191, 92, 228, 254, 59, 90, 124, 248, 253, 213, 246, 107, 181, 130, 7, 239, 107, 112, 112, 111, 192, 252,
        210, 250, 179, 90, 41, 75, 181, 166, 152, 158, 115, 48, 65, 148, 108, 26, 238, 240, 29, 72, 7, 219, 219, 129,
        215, 52, 226, 88, 191, 25, 233, 16, 58, 188, 48, 226, 118, 124, 242, 175, 46, 243, 137, 143, 150, 217, 191, 59,
        144, 149, 189, 217, 132, 78, 249, 50, 136, 79, 142, 216, 114, 247, 188, 117, 233, 65, 214, 106, 245, 219, 239, 87,
        189, 223, 39, 127, 179, 234, 253, 151, 131, 214, 150, 243, 151, 28, 142, 190, 148, 162, 81, 87, 157, 82, 13, 11,
        251, 166, 66, 110, 189, 201, 71, 235, 245, 7, 174, 20, 212, 26, 154, 51, 231, 101, 1, 57, 164, 215, 228, 181,
        24, 67, 56, 156, 118, 17, 255, 249, 110, 54, 88, 95, 56, 208, 48, 112, 243, 129, 128, 191, 255, 201, 69, 142,
        28, 110, 241, 197, 199, 11, 60, 247, 74, 154, 249, 69, 141, 31, 208, 142, 88, 36, 65, 195, 161, 144, 147, 181,
        213, 210, 145, 134, 163, 179, 170, 204, 100, 12, 135, 15, 6, 184, 14, 180, 214, 184, 21, 74, 65, 16, 192, 244,
        188, 195, 114, 69, 51, 58, 54, 244, 145, 14, 16, 238, 222, 3, 228, 93, 68, 103, 122, 231, 245, 221, 159, 45,
        132, 129, 93, 227, 134, 191, 246, 51, 101, 222, 250, 166, 6, 223, 121, 42, 203, 247, 126, 148, 225, 217, 99, 41,
        46, 76, 187, 172, 84, 52, 126, 160, 218, 214, 114, 88, 9, 30, 26, 152, 156, 8, 185, 227, 214, 214, 186, 84,
        182, 214, 112, 215, 109, 45, 114, 89, 75, 203, 95, 127, 112, 198, 42, 22, 150, 100, 225, 121, 147, 90, 55, 65,
        98, 88, 113, 7, 176, 223, 69, 230, 152, 76, 145, 148, 139, 15, 128, 145, 31, 245, 200, 173, 62, 71, 14, 251,
        252, 212, 123, 171, 60, 119, 44, 205, 115, 47, 167, 120, 238, 88, 138, 83, 231, 93, 206, 93, 242, 88, 46, 107,
        234, 117, 69, 43, 16, 183, 68, 43, 80, 81, 236, 185, 151, 15, 123, 189, 208, 214, 71, 219, 142, 240, 40, 147,
        182, 188, 235, 45, 117, 30, 126, 99, 67, 194, 149, 107, 178, 126, 183, 221, 228, 51, 58, 98, 88, 92, 209, 61,
        125, 241, 217, 5, 135, 233, 89, 39, 9, 254, 51, 200, 33, 77, 1, 7, 93, 100, 64, 79, 242, 218, 120, 89,
        228, 71, 86, 48, 53, 25, 242, 222, 169, 26, 239, 126, 168, 198, 236, 130, 195, 133, 25, 151, 215, 206, 120, 156,
        191, 228, 114, 246, 130, 203, 169, 11, 46, 243, 139, 14, 243, 81, 245, 74, 173, 161, 218, 117, 131, 38, 236, 104,
        43, 232, 178, 230, 138, 213, 58, 11, 216, 156, 165, 239, 38, 169, 104, 70, 162, 26, 150, 40, 8, 29, 127, 102,
        236, 91, 123, 174, 37, 157, 130, 82, 81, 132, 253, 247, 223, 213, 228, 175, 127, 180, 204, 225, 67, 235, 83, 216,
        10, 216, 189, 43, 96, 223, 238, 128, 83, 231, 214, 43, 179, 148, 178, 44, 44, 107, 46, 76, 59, 195, 158, 254,
        238, 70, 1, 56, 226, 34, 190, 199, 112, 105, 55, 54, 131, 152, 216, 72, 36, 100, 207, 238, 144, 61, 123, 66,
        222, 116, 111, 147, 208, 135, 149, 170, 212, 8, 46, 151, 53, 11, 17, 217, 23, 150, 52, 139, 43, 154, 114, 69,
        115, 105, 206, 101, 110, 65, 211, 242, 69, 123, 81, 111, 40, 140, 145, 208, 91, 163, 37, 117, 136, 65, 176, 249,
        197, 167, 82, 18, 195, 246, 60, 200, 164, 12, 233, 180, 232, 180, 51, 105, 75, 33, 103, 241, 60, 203, 216, 72,
        200, 158, 201, 80, 194, 133, 37, 195, 104, 209, 176, 103, 50, 96, 247, 100, 200, 193, 189, 1, 251, 166, 130, 222,
        34, 35, 11, 163, 35, 134, 35, 183, 180, 120, 242, 104, 102, 93, 60, 90, 41, 168, 55, 52, 243, 75, 14, 65,
        160, 36, 150, 62, 252, 150, 58, 5, 220, 19, 187, 28, 131, 114, 117, 221, 94, 116, 145, 27, 132, 224, 99, 37,
        195, 216, 152, 105, 63, 111, 3, 104, 69, 5, 179, 205, 150, 162, 92, 209, 148, 171, 18, 190, 171, 181, 9, 13,
        141, 134, 162, 92, 211, 84, 170, 154, 106, 77, 209, 104, 169, 77, 21, 201, 58, 14, 228, 50, 150, 98, 193, 48,
        82, 48, 228, 179, 82, 44, 155, 73, 91, 249, 219, 131, 124, 214, 48, 82, 52, 82, 20, 155, 178, 164, 92, 112,
        226, 226, 216, 248, 88, 250, 16, 209, 75, 193, 237, 55, 249, 184, 142, 165, 101, 86, 255, 188, 74, 65, 163, 169,
        184, 48, 237, 82, 174, 41, 198, 74, 137, 32, 180, 2, 14, 185, 136, 134, 227, 198, 32, 244, 90, 196, 57, 230,
        46, 34, 170, 40, 57, 146, 78, 75, 6, 112, 114, 34, 236, 124, 59, 221, 149, 213, 54, 146, 129, 26, 201, 242,
        93, 145, 133, 118, 36, 105, 227, 58, 29, 247, 101, 93, 59, 133, 53, 159, 137, 97, 67, 81, 9, 173, 45, 71,
        110, 241, 25, 41, 24, 230, 22, 87, 199, 163, 149, 146, 42, 247, 211, 231, 165, 158, 114, 44, 25, 145, 14, 5,
        236, 113, 145, 250, 193, 225, 39, 116, 55, 233, 174, 6, 118, 205, 253, 101, 62, 207, 113, 68, 109, 39, 14, 219,
        21, 126, 112, 247, 231, 109, 161, 149, 84, 22, 110, 62, 224, 51, 53, 17, 174, 35, 52, 200, 26, 224, 248, 105,
        143, 227, 167, 60, 110, 191, 57, 17, 202, 59, 5, 100, 53, 67, 188, 32, 180, 10, 140, 18, 23, 97, 105, 69,
        51, 59, 239, 180, 195, 114, 6, 176, 58, 202, 20, 247, 83, 203, 93, 213, 135, 179, 218, 194, 95, 233, 109, 139,
        137, 28, 67, 1, 227, 37, 41, 156, 237, 181, 121, 199, 129, 211, 23, 92, 254, 203, 227, 5, 142, 159, 244, 58,
        223, 213, 112, 35, 239, 34, 132, 30, 170, 67, 177, 64, 211, 87, 156, 60, 227, 241, 253, 167, 211, 188, 240, 106,
        138, 211, 23, 60, 170, 53, 197, 72, 193, 112, 96, 79, 200, 254, 61, 1, 123, 167, 2, 110, 57, 40, 34, 163,
        145, 66, 164, 193, 72, 69, 149, 32, 32, 17, 10, 59, 100, 7, 255, 58, 136, 138, 107, 228, 60, 83, 34, 160,
        234, 5, 73, 176, 40, 254, 219, 215, 114, 44, 173, 104, 62, 242, 190, 42, 111, 185, 175, 201, 190, 61, 1, 217,
        172, 25, 198, 230, 133, 10, 40, 40, 123, 66, 20, 146, 215, 123, 111, 54, 138, 208, 194, 133, 105, 151, 255, 255,
        43, 5, 190, 240, 88, 129, 147, 103, 221, 246, 66, 205, 70, 49, 52, 39, 138, 32, 164, 83, 82, 97, 50, 94,
        50, 236, 26, 15, 217, 63, 21, 114, 219, 205, 62, 147, 227, 33, 147, 19, 1, 163, 69, 195, 212, 132, 244, 176,
        240, 60, 9, 141, 41, 45, 50, 84, 201, 42, 218, 78, 72, 46, 190, 239, 21, 85, 216, 102, 244, 242, 74, 172,
        85, 145, 222, 4, 76, 40, 138, 189, 86, 160, 88, 41, 107, 102, 230, 28, 150, 202, 14, 127, 249, 66, 154, 63,
        248, 66, 145, 75, 115, 253, 233, 105, 173, 184, 77, 35, 121, 203, 129, 189, 1, 247, 223, 213, 228, 195, 239, 169,
        241, 182, 7, 26, 148, 138, 225, 240, 16, 67, 96, 149, 61, 49, 60, 235, 219, 208, 194, 75, 175, 166, 248, 237,
        223, 31, 227, 177, 111, 229, 168, 214, 250, 127, 221, 237, 216, 113, 132, 88, 210, 233, 69, 53, 128, 233, 180, 33,
        159, 181, 76, 78, 132, 140, 22, 13, 163, 197, 144, 210, 136, 156, 0, 7, 118, 7, 76, 238, 10, 201, 164, 45,
        197, 156, 148, 97, 197, 33, 181, 92, 214, 144, 137, 58, 27, 181, 101, 163, 58, 58, 1, 28, 123, 69, 4, 176,
        81, 178, 196, 154, 142, 180, 212, 90, 33, 105, 163, 169, 168, 214, 21, 173, 150, 34, 8, 37, 234, 82, 173, 43,
        106, 13, 137, 35, 95, 156, 113, 89, 169, 106, 22, 150, 52, 43, 21, 205, 194, 146, 195, 220, 162, 166, 209, 212,
        212, 26, 242, 190, 205, 64, 107, 152, 154, 8, 249, 216, 35, 21, 254, 214, 207, 47, 115, 104, 111, 112, 217, 74,
        152, 65, 195, 208, 16, 218, 42, 120, 229, 53, 143, 223, 248, 215, 227, 60, 254, 237, 28, 126, 176, 69, 223, 178,
        149, 109, 119, 171, 213, 60, 79, 226, 195, 49, 137, 211, 41, 33, 116, 46, 107, 41, 21, 13, 99, 37, 67, 33,
        103, 218, 165, 88, 18, 59, 150, 182, 93, 237, 136, 197, 70, 63, 62, 146, 144, 86, 235, 154, 106, 77, 211, 138,
        214, 103, 190, 47, 61, 243, 150, 202, 154, 229, 178, 166, 209, 208, 132, 70, 194, 109, 205, 150, 138, 116, 28, 82,
        108, 187, 182, 234, 92, 181, 255, 185, 114, 100, 51, 150, 143, 61, 82, 225, 31, 252, 242, 34, 7, 246, 4, 67,
        19, 214, 27, 142, 214, 184, 10, 150, 86, 52, 255, 238, 15, 75, 252, 249, 119, 183, 144, 204, 209, 182, 187, 183,
        102, 34, 130, 53, 91, 242, 228, 210, 74, 231, 185, 54, 105, 212, 106, 9, 232, 218, 234, 236, 205, 162, 77, 200,
        216, 109, 90, 253, 236, 234, 19, 164, 207, 103, 108, 5, 137, 187, 81, 171, 43, 190, 248, 120, 158, 131, 123, 3,
        254, 183, 95, 92, 34, 155, 30, 14, 70, 15, 135, 194, 78, 193, 183, 159, 202, 242, 229, 111, 230, 105, 52, 175,
        237, 245, 175, 45, 231, 84, 81, 153, 151, 94, 47, 1, 109, 19, 174, 59, 149, 189, 137, 91, 116, 136, 226, 186,
        172, 147, 165, 174, 222, 135, 107, 117, 244, 74, 65, 185, 170, 249, 252, 87, 10, 60, 253, 98, 122, 88, 152, 50,
        4, 187, 169, 160, 90, 209, 124, 229, 155, 57, 102, 23, 46, 191, 184, 145, 42, 106, 185, 153, 46, 178, 236, 96,
        53, 218, 189, 241, 204, 235, 127, 71, 103, 206, 187, 124, 249, 155, 57, 241, 197, 135, 192, 151, 30, 124, 66, 107,
        120, 237, 156, 203, 51, 47, 165, 241, 131, 222, 2, 32, 107, 229, 241, 124, 214, 50, 54, 34, 169, 228, 116, 74,
        126, 169, 184, 244, 41, 220, 192, 143, 151, 52, 196, 234, 188, 208, 116, 125, 15, 97, 212, 193, 52, 109, 201, 102,
        228, 10, 208, 143, 216, 74, 137, 94, 229, 251, 79, 103, 56, 119, 209, 29, 10, 66, 15, 133, 15, 253, 202, 201,
        20, 51, 243, 78, 155, 184, 221, 176, 22, 242, 57, 203, 195, 111, 108, 240, 208, 253, 13, 74, 5, 67, 163, 165,
        88, 94, 209, 92, 156, 117, 57, 123, 193, 97, 122, 222, 101, 118, 193, 161, 92, 149, 134, 230, 198, 136, 15, 220,
        185, 148, 15, 175, 46, 26, 58, 196, 109, 183, 222, 181, 29, 247, 37, 229, 201, 98, 118, 162, 100, 40, 21, 67,
        166, 118, 137, 176, 105, 108, 68, 22, 181, 151, 102, 93, 158, 248, 203, 12, 199, 79, 123, 132, 102, 253, 119, 96,
        44, 156, 185, 224, 114, 236, 164, 199, 45, 67, 144, 81, 28, 120, 66, 155, 16, 94, 62, 225, 81, 169, 173, 47,
        203, 183, 86, 226, 205, 239, 124, 176, 206, 63, 252, 59, 11, 220, 115, 164, 37, 173, 175, 162, 177, 17, 203, 21,
        205, 244, 188, 232, 126, 79, 158, 241, 56, 125, 193, 101, 102, 222, 225, 194, 180, 16, 188, 82, 19, 97, 81, 173,
        174, 169, 55, 21, 97, 168, 86, 185, 42, 29, 191, 117, 125, 173, 223, 118, 247, 136, 238, 190, 135, 78, 207, 234,
        110, 191, 59, 246, 231, 61, 23, 242, 57, 67, 46, 35, 109, 117, 75, 69, 195, 190, 169, 128, 93, 227, 210, 32,
        125, 247, 174, 144, 131, 251, 2, 198, 71, 37, 30, 63, 57, 22, 146, 77, 91, 148, 178, 172, 84, 53, 95, 251,
        94, 142, 127, 249, 153, 81, 94, 120, 165, 183, 232, 114, 165, 162, 121, 233, 120, 138, 15, 190, 171, 54, 240, 70,
        122, 176, 9, 173, 160, 81, 87, 156, 62, 239, 209, 236, 17, 79, 181, 22, 38, 70, 13, 31, 121, 95, 149, 55,
        220, 211, 106, 167, 147, 149, 134, 84, 202, 50, 185, 43, 100, 114, 50, 228, 158, 59, 192, 6, 117, 106, 117, 77,
        185, 166, 88, 88, 146, 6, 231, 229, 40, 36, 54, 61, 239, 48, 51, 47, 213, 44, 203, 101, 105, 195, 181, 176,
        236, 48, 191, 228, 180, 171, 180, 235, 13, 33, 124, 104, 33, 240, 165, 219, 81, 24, 135, 204, 226, 120, 116, 151,
        142, 121, 3, 82, 144, 206, 107, 84, 231, 78, 171, 142, 254, 217, 115, 229, 234, 145, 74, 89, 178, 105, 139, 227,
        66, 49, 111, 152, 28, 147, 118, 10, 133, 156, 132, 17, 71, 71, 66, 246, 77, 133, 140, 141, 24, 74, 35, 33,
        197, 130, 16, 183, 88, 176, 228, 50, 18, 55, 87, 110, 215, 135, 118, 245, 138, 30, 31, 51, 252, 212, 251, 171,
        156, 60, 235, 113, 246, 162, 203, 210, 138, 94, 213, 98, 76, 1, 141, 150, 230, 196, 25, 143, 86, 83, 137, 104,
        107, 128, 93, 183, 193, 38, 180, 150, 134, 229, 23, 103, 28, 194, 80, 173, 47, 201, 87, 210, 28, 230, 205, 247,
        53, 229, 129, 88, 49, 22, 127, 225, 225, 234, 215, 230, 243, 134, 124, 65, 52, 209, 237, 215, 25, 104, 249, 138,
        122, 83, 146, 16, 245, 150, 220, 87, 170, 154, 165, 101, 25, 69, 209, 136, 100, 164, 45, 95, 252, 208, 149, 178,
        102, 185, 44, 87, 128, 122, 179, 211, 169, 40, 8, 36, 228, 215, 242, 163, 62, 116, 161, 90, 229, 159, 74, 251,
        48, 73, 202, 196, 153, 204, 116, 74, 20, 119, 22, 58, 177, 238, 168, 93, 66, 49, 47, 110, 65, 54, 99, 41,
        230, 109, 187, 177, 121, 105, 196, 144, 205, 202, 123, 51, 209, 54, 178, 105, 35, 149, 43, 93, 197, 178, 237, 123,
        139, 204, 103, 237, 133, 80, 252, 233, 247, 60, 92, 227, 75, 127, 150, 103, 169, 188, 218, 74, 43, 5, 97, 0,
        23, 103, 132, 236, 187, 167, 194, 29, 66, 95, 49, 20, 156, 185, 224, 113, 113, 214, 197, 152, 213, 253, 157, 173,
        21, 109, 240, 193, 125, 34, 116, 127, 221, 202, 139, 203, 136, 128, 82, 158, 88, 193, 117, 121, 238, 174, 19, 36,
        238, 152, 111, 172, 44, 176, 90, 190, 232, 73, 194, 176, 51, 95, 197, 24, 8, 131, 88, 78, 26, 101, 255, 186,
        63, 87, 117, 44, 176, 214, 224, 184, 145, 116, 52, 58, 46, 165, 36, 147, 153, 242, 226, 222, 30, 113, 184, 208,
        118, 186, 66, 197, 66, 171, 181, 170, 192, 77, 72, 75, 215, 193, 192, 225, 3, 1, 7, 246, 4, 188, 240, 106,
        10, 179, 198, 151, 14, 13, 92, 152, 118, 56, 115, 201, 101, 247, 158, 112, 160, 165, 166, 131, 77, 104, 164, 109,
        213, 226, 138, 238, 201, 69, 207, 133, 125, 83, 1, 249, 171, 237, 119, 188, 1, 197, 155, 214, 16, 239, 133, 44,
        180, 216, 158, 85, 127, 63, 249, 234, 118, 146, 200, 138, 43, 51, 53, 17, 246, 44, 8, 176, 192, 226, 138, 230,
        236, 5, 151, 7, 239, 111, 110, 227, 142, 92, 61, 6, 151, 208, 10, 140, 175, 56, 117, 206, 165, 214, 107, 65,
        8, 100, 211, 150, 195, 7, 124, 153, 33, 178, 221, 181, 113, 182, 207, 223, 73, 128, 5, 87, 139, 107, 211, 107,
        177, 171, 144, 142, 78, 103, 206, 123, 3, 95, 131, 56, 184, 113, 104, 5, 245, 166, 226, 236, 69, 151, 70, 115,
        189, 255, 140, 21, 75, 57, 62, 102, 134, 34, 62, 58, 208, 136, 50, 249, 253, 74, 200, 148, 146, 146, 179, 147,
        231, 92, 26, 141, 193, 78, 176, 12, 46, 161, 145, 144, 93, 203, 87, 210, 65, 191, 7, 124, 31, 22, 151, 245,
        64, 251, 116, 67, 1, 5, 229, 154, 195, 236, 130, 67, 216, 199, 2, 135, 161, 204, 107, 244, 131, 29, 66, 111,
        11, 148, 130, 106, 93, 243, 244, 139, 105, 150, 203, 122, 117, 61, 222, 0, 127, 225, 3, 131, 174, 239, 202, 55,
        138, 39, 143, 74, 161, 68, 208, 35, 154, 52, 76, 24, 92, 31, 58, 74, 154, 140, 68, 161, 171, 176, 71, 229,
        114, 211, 151, 49, 20, 255, 249, 75, 69, 30, 121, 87, 141, 210, 136, 33, 149, 146, 240, 150, 19, 11, 125, 96,
        53, 201, 147, 236, 11, 119, 99, 173, 24, 28, 136, 251, 125, 24, 35, 22, 215, 15, 20, 149, 138, 226, 7, 207,
        164, 249, 157, 255, 84, 226, 181, 179, 253, 233, 224, 184, 210, 109, 213, 243, 118, 226, 208, 87, 6, 11, 217, 172,
        229, 206, 219, 91, 20, 242, 150, 249, 197, 30, 113, 104, 224, 236, 69, 151, 223, 252, 221, 49, 190, 248, 120, 158,
        195, 7, 3, 14, 31, 240, 217, 191, 59, 96, 98, 84, 50, 102, 113, 79, 231, 84, 202, 226, 165, 36, 89, 33,
        29, 250, 59, 29, 146, 122, 90, 244, 65, 37, 126, 47, 162, 174, 129, 141, 132, 71, 65, 24, 247, 13, 17, 237,
        116, 163, 33, 141, 209, 23, 150, 37, 177, 116, 250, 130, 203, 209, 23, 210, 252, 240, 185, 12, 151, 102, 123, 75,
        11, 32, 146, 23, 100, 45, 183, 223, 236, 147, 25, 240, 177, 112, 131, 75, 104, 0, 13, 247, 30, 105, 177, 119,
        50, 96, 126, 169, 127, 47, 156, 229, 178, 230, 137, 163, 25, 158, 248, 75, 133, 227, 72, 147, 150, 108, 36, 190,
        153, 154, 8, 217, 179, 43, 96, 172, 36, 228, 158, 24, 19, 45, 195, 232, 136, 84, 162, 20, 178, 134, 108, 198,
        82, 40, 24, 82, 105, 137, 253, 122, 174, 204, 81, 113, 29, 137, 11, 175, 26, 73, 209, 239, 114, 124, 181, 164,
        191, 220, 101, 190, 43, 148, 103, 12, 248, 97, 39, 105, 211, 138, 178, 150, 205, 166, 162, 82, 145, 20, 126, 185,
        34, 41, 253, 185, 69, 135, 179, 23, 92, 22, 87, 196, 63, 158, 95, 210, 92, 152, 118, 89, 92, 150, 215, 53,
        154, 210, 131, 122, 35, 77, 44, 119, 141, 133, 220, 121, 91, 75, 156, 212, 29, 66, 95, 33, 66, 33, 244, 219,
        30, 104, 112, 226, 140, 215, 59, 218, 129, 112, 193, 209, 16, 255, 242, 173, 150, 84, 117, 44, 173, 192, 249, 105,
        23, 108, 90, 158, 83, 224, 58, 72, 58, 56, 45, 89, 185, 124, 78, 46, 165, 251, 166, 130, 118, 118, 174, 84,
        52, 100, 50, 134, 177, 162, 97, 98, 44, 164, 152, 23, 130, 103, 82, 150, 108, 54, 26, 79, 225, 116, 18, 50,
        158, 39, 13, 208, 55, 51, 121, 171, 27, 109, 146, 70, 9, 155, 86, 43, 234, 75, 109, 193, 15, 160, 22, 205,
        32, 247, 3, 197, 114, 89, 51, 191, 232, 176, 82, 213, 52, 26, 82, 237, 94, 169, 105, 22, 150, 53, 23, 103,
        92, 202, 85, 249, 127, 189, 161, 168, 55, 164, 132, 75, 148, 134, 42, 210, 160, 116, 181, 252, 85, 241, 247, 214,
        31, 214, 74, 5, 207, 3, 247, 52, 121, 195, 29, 205, 129, 38, 51, 12, 58, 161, 45, 20, 242, 134, 159, 125,
        164, 194, 83, 207, 102, 120, 250, 197, 141, 117, 44, 107, 11, 225, 85, 39, 25, 210, 141, 106, 93, 83, 169, 129,
        93, 136, 114, 42, 93, 81, 20, 173, 99, 255, 27, 210, 41, 25, 215, 150, 203, 8, 161, 115, 25, 105, 211, 21,
        167, 175, 11, 121, 33, 123, 62, 39, 245, 137, 41, 207, 110, 120, 18, 86, 231, 24, 21, 173, 64, 90, 115, 85,
        235, 18, 73, 40, 87, 53, 205, 166, 106, 151, 103, 149, 171, 18, 93, 8, 2, 164, 158, 176, 46, 105, 120, 99,
        165, 247, 158, 177, 177, 130, 164, 139, 176, 116, 72, 235, 58, 209, 151, 121, 5, 176, 22, 110, 218, 23, 240, 211,
        31, 168, 74, 136, 116, 135, 208, 87, 9, 3, 111, 190, 183, 201, 39, 63, 190, 194, 111, 255, 251, 18, 39, 207,
        121, 168, 171, 236, 211, 189, 254, 242, 186, 254, 199, 14, 195, 46, 226, 119, 41, 221, 88, 179, 38, 138, 229, 167,
        250, 117, 46, 217, 151, 67, 172, 160, 51, 118, 125, 247, 165, 248, 196, 148, 109, 219, 118, 229, 76, 252, 217, 142,
        99, 163, 150, 3, 91, 239, 232, 135, 6, 38, 199, 66, 126, 254, 35, 21, 222, 245, 80, 125, 176, 214, 18, 125,
        48, 248, 132, 70, 46, 237, 31, 253, 96, 5, 223, 135, 223, 251, 163, 17, 94, 126, 77, 244, 6, 218, 217, 190,
        8, 93, 183, 149, 23, 108, 223, 175, 25, 159, 8, 206, 128, 48, 38, 22, 84, 237, 219, 29, 240, 11, 63, 93,
        225, 19, 31, 93, 161, 144, 31, 124, 235, 12, 12, 79, 213, 55, 10, 170, 53, 205, 215, 159, 200, 242, 249, 47,
        23, 248, 206, 15, 51, 204, 44, 56, 132, 81, 160, 63, 22, 253, 12, 115, 12, 245, 122, 161, 187, 239, 180, 82,
        80, 42, 24, 222, 120, 119, 131, 159, 125, 164, 202, 135, 223, 91, 101, 106, 98, 176, 5, 73, 221, 24, 30, 66,
        131, 232, 59, 12, 156, 58, 231, 241, 195, 231, 210, 252, 232, 185, 52, 47, 30, 79, 49, 61, 239, 50, 191, 164,
        89, 94, 209, 209, 34, 168, 227, 79, 38, 105, 12, 197, 118, 32, 86, 49, 78, 140, 134, 236, 157, 10, 185, 235,
        182, 22, 15, 222, 215, 224, 161, 55, 54, 185, 227, 214, 22, 153, 244, 96, 135, 233, 214, 98, 184, 8, 13, 145,
        10, 94, 52, 186, 75, 43, 14, 115, 11, 14, 203, 101, 153, 231, 119, 238, 162, 203, 197, 89, 151, 217, 121, 135,
        51, 23, 92, 46, 205, 74, 223, 231, 90, 163, 211, 243, 162, 61, 197, 42, 242, 125, 219, 213, 39, 131, 157, 209,
        125, 93, 116, 247, 230, 216, 232, 9, 108, 12, 236, 26, 15, 249, 240, 123, 106, 188, 239, 237, 53, 14, 238, 147,
        222, 211, 147, 99, 97, 71, 200, 63, 92, 236, 24, 66, 66, 199, 232, 78, 138, 88, 73, 38, 52, 125, 17, 227,
        55, 91, 138, 114, 89, 71, 66, 124, 105, 214, 114, 238, 162, 203, 197, 25, 177, 228, 11, 203, 14, 11, 139, 14,
        151, 230, 28, 106, 117, 121, 79, 43, 210, 54, 7, 193, 234, 168, 7, 241, 98, 44, 250, 123, 213, 253, 54, 163,
        187, 20, 171, 243, 35, 169, 174, 255, 68, 243, 199, 163, 46, 168, 241, 140, 68, 63, 144, 88, 116, 175, 26, 193,
        238, 109, 187, 46, 124, 226, 103, 202, 252, 221, 191, 177, 196, 161, 253, 190, 132, 240, 20, 171, 42, 90, 134, 13,
        67, 177, 40, 236, 137, 53, 214, 67, 41, 200, 164, 164, 211, 17, 192, 238, 9, 81, 217, 216, 168, 173, 65, 43,
        234, 253, 214, 242, 21, 126, 75, 81, 139, 6, 92, 86, 106, 18, 219, 45, 87, 133, 252, 231, 47, 73, 207, 228,
        70, 83, 30, 175, 212, 53, 97, 32, 242, 201, 74, 77, 81, 111, 72, 8, 173, 29, 153, 136, 210, 200, 166, 171,
        252, 170, 189, 139, 151, 33, 69, 55, 209, 226, 247, 57, 90, 170, 86, 116, 68, 44, 57, 38, 169, 78, 25, 201,
        203, 28, 114, 207, 145, 178, 171, 66, 94, 18, 71, 123, 38, 3, 246, 78, 133, 20, 114, 18, 63, 47, 228, 12,
        181, 186, 230, 43, 127, 145, 227, 139, 143, 231, 89, 169, 174, 159, 177, 2, 210, 207, 250, 208, 148, 207, 123, 223,
        94, 227, 230, 67, 62, 234, 74, 139, 3, 6, 12, 195, 75, 232, 181, 232, 35, 140, 143, 227, 176, 174, 99, 201,
        197, 49, 226, 46, 203, 103, 108, 167, 18, 37, 140, 154, 30, 6, 65, 148, 133, 107, 41, 252, 64, 98, 189, 181,
        134, 88, 189, 229, 138, 212, 28, 90, 43, 164, 168, 70, 68, 111, 182, 212, 170, 212, 177, 69, 212, 130, 97, 40,
        137, 141, 24, 113, 79, 105, 173, 187, 10, 79, 172, 60, 158, 141, 90, 138, 101, 51, 22, 21, 197, 195, 11, 57,
        233, 226, 95, 204, 75, 109, 160, 196, 199, 193, 245, 34, 235, 236, 90, 220, 88, 187, 162, 36, 142, 110, 172, 226,
        190, 59, 155, 84, 163, 238, 71, 198, 172, 167, 180, 53, 48, 82, 144, 196, 145, 210, 12, 188, 206, 121, 163, 72,
        14, 161, 215, 192, 2, 97, 212, 161, 83, 41, 112, 149, 101, 109, 206, 67, 33, 157, 74, 157, 120, 64, 165, 11,
        116, 183, 188, 234, 42, 157, 138, 47, 251, 107, 99, 197, 113, 149, 120, 47, 107, 108, 187, 183, 209, 253, 185, 189,
        76, 166, 138, 139, 100, 87, 63, 175, 187, 19, 37, 221, 59, 222, 11, 209, 103, 105, 109, 217, 179, 59, 228, 199,
        31, 108, 240, 229, 111, 228, 169, 53, 122, 191, 180, 144, 151, 126, 124, 195, 234, 94, 244, 66, 34, 9, 29, 24,
        197, 133, 105, 135, 103, 95, 74, 115, 246, 146, 203, 232, 72, 200, 131, 247, 53, 185, 105, 127, 128, 231, 244, 99,
        222, 101, 96, 59, 132, 210, 131, 208, 80, 122, 67, 251, 107, 201, 164, 204, 101, 23, 135, 133, 172, 33, 155, 77,
        128, 159, 209, 133, 100, 17, 90, 137, 203, 240, 237, 167, 50, 252, 222, 31, 149, 120, 226, 104, 134, 74, 77, 145,
        242, 44, 111, 185, 175, 201, 255, 249, 183, 150, 120, 248, 129, 6, 110, 143, 145, 193, 73, 131, 69, 81, 169, 107,
        130, 62, 124, 213, 10, 114, 57, 209, 167, 36, 9, 201, 34, 180, 134, 103, 95, 78, 241, 233, 207, 140, 241, 173,
        31, 100, 218, 225, 43, 63, 80, 124, 243, 251, 89, 28, 199, 242, 175, 246, 249, 28, 218, 31, 92, 119, 35, 187,
        221, 176, 6, 150, 151, 117, 207, 178, 170, 184, 65, 207, 238, 93, 50, 217, 32, 73, 46, 199, 208, 86, 172, 172,
        131, 2, 19, 192, 147, 71, 51, 28, 125, 49, 221, 238, 122, 27, 61, 133, 181, 240, 131, 103, 50, 124, 239, 104,
        38, 234, 66, 148, 112, 88, 152, 95, 118, 48, 97, 143, 5, 33, 66, 232, 241, 146, 116, 80, 218, 33, 244, 32,
        66, 137, 160, 125, 185, 162, 105, 181, 214, 187, 185, 74, 65, 173, 161, 121, 249, 68, 170, 231, 170, 127, 32, 97,
        47, 115, 123, 29, 132, 1, 172, 148, 117, 239, 208, 161, 141, 100, 180, 217, 104, 18, 65, 130, 8, 157, 28, 151,
        195, 138, 95, 152, 242, 236, 170, 134, 52, 171, 94, 98, 96, 113, 89, 10, 65, 189, 65, 156, 138, 211, 21, 85,
        65, 165, 65, 23, 64, 229, 145, 62, 94, 93, 47, 178, 45, 176, 21, 48, 21, 176, 97, 143, 179, 87, 100, 166,
        231, 167, 221, 158, 87, 35, 107, 101, 22, 99, 169, 104, 112, 123, 45, 146, 135, 24, 201, 33, 52, 18, 223, 45,
        21, 101, 218, 85, 173, 177, 222, 10, 27, 224, 252, 180, 67, 173, 174, 201, 164, 6, 40, 240, 26, 251, 71, 206,
        56, 120, 55, 131, 123, 8, 188, 219, 192, 57, 8, 206, 46, 33, 55, 208, 78, 227, 153, 42, 132, 151, 32, 56,
        5, 254, 73, 185, 15, 207, 201, 227, 209, 89, 81, 173, 139, 232, 191, 247, 199, 201, 66, 57, 151, 177, 157, 204,
        96, 66, 144, 28, 66, 91, 80, 154, 72, 104, 31, 167, 175, 237, 186, 215, 204, 47, 74, 186, 123, 124, 116, 253,
        211, 215, 5, 186, 0, 222, 237, 144, 122, 0, 210, 111, 130, 212, 61, 66, 104, 103, 10, 84, 246, 50, 111, 180,
        96, 86, 132, 216, 254, 107, 80, 249, 207, 80, 125, 20, 108, 25, 139, 52, 151, 108, 244, 56, 169, 227, 183, 22,
        242, 134, 177, 82, 56, 240, 37, 85, 155, 69, 114, 8, 13, 160, 97, 180, 36, 105, 96, 108, 111, 159, 162, 214,
        144, 172, 223, 218, 52, 245, 53, 135, 179, 23, 210, 15, 64, 230, 157, 144, 121, 11, 120, 119, 8, 137, 55, 188,
        87, 10, 116, 73, 110, 222, 17, 240, 143, 65, 237, 49, 226, 33, 125, 229, 138, 166, 218, 232, 103, 161, 97, 108,
        196, 48, 49, 222, 195, 93, 25, 114, 36, 139, 208, 192, 228, 184, 88, 30, 139, 215, 243, 249, 90, 93, 198, 159,
        93, 115, 88, 64, 57, 224, 221, 42, 36, 206, 190, 71, 8, 237, 30, 122, 29, 75, 188, 209, 237, 87, 129, 160,
        157, 1, 170, 214, 245, 101, 71, 186, 101, 51, 162, 5, 73, 26, 146, 69, 104, 5, 217, 172, 185, 236, 196, 166,
        120, 132, 218, 134, 154, 56, 111, 217, 126, 21, 32, 253, 6, 200, 253, 132, 144, 57, 117, 23, 56, 187, 97, 171,
        230, 181, 218, 32, 90, 32, 70, 29, 246, 45, 204, 204, 59, 125, 7, 44, 105, 37, 109, 121, 243, 9, 75, 123,
        67, 210, 8, 109, 37, 20, 85, 200, 155, 190, 197, 170, 141, 150, 98, 118, 222, 185, 6, 63, 164, 11, 238, 77,
        144, 121, 8, 50, 239, 129, 204, 131, 242, 127, 61, 186, 13, 159, 213, 2, 179, 12, 8, 161, 173, 133, 115, 23,
        93, 17, 76, 209, 195, 171, 80, 144, 203, 88, 50, 233, 100, 37, 85, 32, 129, 132, 206, 166, 13, 249, 172, 105,
        143, 18, 84, 171, 159, 166, 217, 84, 156, 189, 224, 138, 50, 14, 0, 45, 97, 49, 27, 74, 92, 79, 197, 175,
        220, 40, 84, 231, 94, 101, 192, 217, 3, 233, 251, 33, 243, 54, 72, 63, 4, 222, 45, 160, 199, 229, 185, 237,
        130, 245, 193, 214, 101, 255, 1, 44, 172, 84, 117, 111, 149, 157, 21, 153, 106, 172, 222, 219, 33, 244, 32, 195,
        138, 38, 186, 152, 55, 56, 58, 82, 192, 173, 249, 77, 141, 145, 9, 173, 109, 182, 235, 17, 200, 125, 72, 194,
        100, 173, 23, 193, 63, 14, 225, 140, 248, 164, 214, 71, 172, 94, 247, 175, 174, 0, 7, 84, 74, 194, 105, 206,
        56, 184, 135, 101, 97, 150, 186, 87, 110, 238, 1, 89, 172, 169, 12, 215, 36, 119, 101, 86, 32, 92, 32, 214,
        128, 6, 129, 98, 97, 73, 210, 222, 107, 41, 109, 173, 116, 236, 223, 189, 43, 32, 159, 219, 33, 244, 96, 195,
        202, 68, 172, 61, 187, 66, 50, 41, 137, 69, 119, 171, 205, 20, 34, 246, 95, 88, 214, 132, 129, 66, 123, 209,
        175, 153, 186, 19, 74, 127, 79, 172, 92, 184, 0, 225, 44, 152, 37, 48, 139, 66, 110, 179, 4, 182, 9, 56,
        160, 139, 224, 76, 74, 124, 88, 151, 64, 239, 138, 98, 197, 5, 80, 158, 220, 174, 117, 2, 214, 44, 130, 153,
        111, 159, 164, 97, 8, 43, 21, 167, 119, 82, 5, 153, 63, 51, 94, 50, 164, 6, 188, 79, 221, 149, 32, 113,
        132, 78, 121, 150, 177, 81, 131, 151, 178, 216, 30, 113, 88, 107, 97, 185, 236, 16, 132, 224, 121, 0, 161, 88,
        98, 149, 5, 149, 19, 247, 192, 187, 149, 118, 93, 215, 186, 122, 164, 168, 168, 177, 221, 44, 35, 174, 91, 186,
        142, 176, 245, 232, 132, 147, 93, 145, 153, 48, 235, 123, 124, 200, 107, 21, 158, 43, 81, 14, 18, 36, 236, 143,
        145, 44, 66, 67, 123, 193, 227, 185, 64, 143, 228, 138, 181, 80, 174, 74, 139, 172, 108, 54, 74, 35, 155, 69,
        33, 132, 202, 176, 74, 74, 175, 6, 49, 63, 222, 3, 166, 186, 138, 208, 75, 43, 50, 213, 171, 103, 209, 129,
        149, 202, 152, 177, 82, 242, 98, 208, 144, 36, 113, 82, 12, 13, 163, 35, 33, 217, 180, 233, 251, 131, 206, 204,
        59, 44, 172, 68, 93, 106, 108, 8, 166, 38, 161, 175, 97, 133, 89, 145, 99, 136, 176, 180, 162, 89, 233, 103,
        161, 145, 171, 88, 38, 78, 123, 39, 12, 201, 35, 180, 146, 54, 188, 169, 222, 121, 21, 172, 21, 255, 114, 185,
        28, 31, 122, 8, 166, 12, 182, 214, 251, 13, 67, 129, 38, 237, 185, 109, 74, 178, 161, 126, 208, 167, 113, 185,
        130, 53, 204, 75, 198, 0, 0, 19, 137, 73, 68, 65, 84, 98, 33, 100, 172, 148, 160, 124, 119, 23, 146, 71,
        104, 96, 124, 84, 198, 0, 175, 43, 34, 36, 18, 252, 251, 80, 171, 197, 13, 242, 44, 152, 25, 48, 11, 215,
        124, 63, 183, 6, 22, 130, 25, 73, 172, 68, 88, 88, 150, 134, 59, 61, 231, 119, 3, 99, 37, 195, 174, 177,
        193, 158, 55, 120, 165, 72, 30, 161, 173, 116, 1, 26, 29, 233, 93, 79, 103, 45, 52, 154, 138, 133, 21, 221,
        126, 61, 166, 34, 86, 122, 24, 97, 131, 40, 204, 88, 107, 187, 16, 213, 170, 198, 239, 227, 65, 41, 37, 42,
        187, 108, 38, 121, 17, 14, 72, 40, 161, 179, 25, 169, 102, 238, 231, 34, 6, 129, 136, 119, 58, 239, 105, 73,
        164, 96, 40, 17, 116, 116, 28, 0, 6, 166, 231, 92, 124, 191, 119, 132, 71, 71, 173, 17, 46, 39, 15, 24,
        102, 36, 143, 208, 200, 42, 190, 152, 55, 232, 56, 185, 178, 6, 173, 64, 115, 113, 198, 105, 39, 214, 176, 181,
        40, 117, 60, 132, 176, 205, 40, 9, 36, 241, 183, 48, 16, 205, 119, 43, 232, 253, 211, 106, 109, 41, 228, 165,
        203, 210, 142, 133, 30, 6, 68, 213, 24, 249, 156, 233, 244, 219, 88, 3, 63, 80, 92, 152, 113, 8, 227, 203,
        178, 25, 98, 11, 109, 27, 145, 187, 100, 218, 101, 104, 229, 138, 198, 246, 200, 170, 88, 43, 211, 119, 139, 249,
        100, 38, 85, 32, 161, 132, 78, 121, 48, 58, 98, 240, 188, 222, 22, 218, 24, 75, 181, 234, 16, 132, 113, 147,
        186, 90, 148, 58, 30, 66, 216, 230, 170, 8, 77, 163, 37, 117, 149, 166, 71, 218, 223, 2, 153, 140, 101, 239,
        84, 128, 187, 99, 161, 135, 4, 22, 220, 148, 101, 239, 84, 72, 54, 99, 215, 119, 196, 87, 146, 0, 92, 42,
        75, 36, 64, 74, 144, 162, 146, 38, 134, 48, 22, 29, 167, 232, 35, 2, 183, 124, 25, 107, 97, 205, 250, 113,
        210, 88, 69, 218, 179, 140, 149, 140, 180, 255, 74, 32, 146, 121, 88, 10, 74, 133, 80, 46, 171, 61, 150, 134,
        6, 69, 173, 46, 141, 27, 229, 233, 64, 138, 78, 135, 49, 185, 98, 22, 32, 92, 146, 191, 149, 52, 133, 175,
        214, 122, 77, 150, 1, 176, 164, 61, 113, 199, 146, 152, 84, 129, 4, 19, 186, 88, 136, 187, 2, 245, 246, 37,
        87, 42, 186, 51, 129, 182, 45, 144, 239, 209, 4, 110, 208, 97, 155, 18, 165, 137, 48, 61, 47, 51, 8, 251,
        245, 218, 203, 100, 12, 163, 35, 201, 76, 170, 64, 82, 9, 13, 140, 20, 13, 233, 140, 233, 109, 169, 172, 232,
        29, 166, 231, 226, 33, 45, 70, 210, 199, 195, 72, 104, 83, 233, 44, 104, 149, 204, 62, 175, 213, 85, 207, 227,
        86, 200, 250, 34, 147, 192, 210, 171, 24, 137, 37, 116, 46, 43, 2, 246, 94, 87, 86, 11, 52, 90, 116, 106,
        11, 45, 66, 230, 46, 75, 55, 52, 48, 101, 48, 157, 8, 77, 181, 38, 67, 57, 123, 118, 61, 213, 80, 42,
        26, 198, 71, 146, 153, 37, 132, 164, 18, 218, 192, 174, 209, 144, 241, 146, 233, 221, 116, 198, 74, 83, 199, 85,
        197, 178, 225, 130, 44, 174, 134, 10, 86, 172, 179, 242, 219, 53, 146, 243, 75, 14, 205, 150, 90, 31, 225, 136,
        42, 85, 38, 198, 34, 29, 71, 66, 189, 142, 100, 18, 218, 138, 203, 49, 94, 10, 251, 39, 87, 124, 197, 226,
        114, 87, 109, 161, 89, 130, 112, 200, 8, 109, 91, 81, 49, 66, 100, 161, 173, 84, 181, 135, 61, 250, 217, 129,
        68, 120, 114, 153, 40, 169, 146, 80, 36, 147, 208, 64, 202, 133, 76, 38, 234, 231, 188, 22, 74, 58, 235, 87,
        170, 170, 99, 169, 108, 99, 248, 146, 43, 182, 22, 233, 56, 68, 11, 29, 6, 138, 153, 121, 7, 191, 143, 212,
        217, 113, 100, 12, 116, 58, 161, 73, 21, 72, 42, 161, 173, 140, 53, 30, 27, 9, 113, 122, 20, 120, 43, 160,
        21, 192, 133, 105, 87, 122, 87, 40, 162, 170, 143, 74, 143, 141, 13, 48, 218, 26, 20, 209, 54, 215, 27, 138,
        75, 179, 14, 190, 223, 227, 165, 86, 198, 94, 140, 20, 12, 158, 187, 67, 232, 225, 130, 149, 238, 154, 249, 92,
        52, 80, 190, 199, 143, 23, 6, 138, 217, 69, 135, 122, 179, 139, 208, 195, 166, 184, 179, 13, 176, 229, 118, 82,
        165, 217, 130, 74, 85, 175, 158, 226, 213, 5, 207, 181, 140, 20, 205, 208, 20, 226, 92, 9, 146, 73, 104, 0,
        7, 118, 141, 133, 189, 59, 212, 43, 153, 141, 82, 175, 171, 206, 2, 202, 250, 81, 179, 195, 33, 90, 45, 217,
        122, 71, 7, 29, 181, 11, 174, 214, 245, 170, 225, 69, 237, 151, 34, 254, 243, 190, 221, 65, 146, 127, 245, 4,
        31, 154, 150, 89, 213, 185, 236, 250, 88, 116, 220, 0, 189, 92, 213, 84, 107, 49, 161, 107, 146, 254, 30, 166,
        88, 180, 109, 117, 106, 9, 129, 90, 93, 81, 173, 171, 190, 13, 221, 51, 41, 35, 17, 142, 132, 102, 9, 33,
        201, 132, 6, 138, 133, 72, 85, 214, 3, 22, 168, 55, 21, 181, 184, 161, 161, 109, 69, 173, 0, 134, 104, 97,
        104, 22, 59, 162, 42, 37, 39, 104, 189, 209, 39, 6, 13, 164, 211, 68, 141, 44, 175, 233, 94, 94, 83, 36,
        151, 208, 54, 234, 14, 148, 238, 35, 244, 183, 162, 123, 152, 95, 210, 29, 139, 101, 235, 180, 251, 195, 13, 3,
        204, 162, 132, 27, 35, 92, 156, 117, 69, 58, 218, 235, 181, 74, 10, 31, 74, 9, 155, 169, 178, 22, 137, 38,
        116, 33, 223, 191, 186, 217, 34, 22, 237, 210, 140, 219, 121, 192, 172, 12, 87, 177, 172, 105, 68, 237, 23, 228,
        191, 139, 81, 45, 97, 47, 40, 164, 171, 84, 18, 59, 142, 118, 35, 185, 132, 6, 242, 89, 233, 176, 169, 123,
        252, 198, 10, 201, 22, 86, 170, 221, 165, 88, 245, 85, 62, 233, 96, 99, 141, 254, 196, 74, 132, 195, 15, 215,
        203, 70, 227, 210, 171, 177, 81, 147, 184, 169, 87, 107, 145, 92, 66, 27, 24, 45, 26, 118, 79, 132, 56, 122,
        189, 46, 26, 160, 21, 40, 22, 87, 180, 116, 15, 82, 68, 197, 178, 213, 107, 189, 167, 87, 6, 27, 70, 165,
        87, 209, 9, 24, 138, 133, 238, 85, 75, 8, 50, 26, 122, 247, 68, 72, 113, 135, 208, 67, 138, 174, 14, 65,
        218, 233, 109, 162, 131, 32, 138, 219, 198, 221, 190, 194, 249, 33, 106, 103, 16, 68, 39, 159, 52, 57, 15, 141,
        76, 38, 8, 227, 147, 115, 13, 148, 18, 193, 150, 235, 36, 55, 169, 2, 73, 38, 52, 146, 234, 45, 228, 123,
        215, 22, 198, 141, 27, 151, 43, 154, 86, 16, 87, 174, 148, 135, 167, 88, 214, 214, 164, 159, 136, 13, 218, 205,
        101, 230, 22, 92, 130, 160, 71, 199, 81, 164, 150, 112, 188, 100, 36, 209, 148, 96, 36, 154, 208, 202, 129, 137,
        49, 131, 231, 246, 22, 40, 5, 129, 98, 122, 206, 145, 150, 6, 26, 192, 31, 158, 56, 180, 169, 68, 58, 14,
        89, 244, 174, 84, 52, 179, 243, 154, 32, 236, 209, 49, 201, 130, 163, 165, 18, 62, 217, 191, 120, 210, 15, 47,
        186, 204, 58, 206, 250, 72, 135, 82, 145, 133, 94, 209, 84, 234, 221, 201, 149, 165, 225, 40, 197, 178, 193, 170,
        5, 108, 163, 169, 168, 55, 251, 12, 218, 4, 60, 207, 82, 26, 73, 88, 171, 209, 30, 72, 60, 161, 247, 236,
        10, 101, 244, 66, 47, 88, 169, 146, 174, 55, 186, 74, 177, 108, 131, 161, 72, 127, 119, 107, 79, 162, 164, 74,
        223, 74, 21, 5, 133, 156, 101, 255, 158, 29, 66, 15, 55, 44, 236, 153, 12, 40, 228, 250, 84, 174, 88, 168,
        212, 186, 107, 11, 227, 108, 225, 16, 184, 29, 182, 177, 74, 199, 81, 169, 169, 190, 89, 66, 144, 164, 202, 120,
        66, 27, 52, 118, 35, 217, 132, 70, 20, 119, 61, 5, 74, 200, 111, 223, 106, 169, 174, 169, 179, 70, 244, 28,
        102, 8, 100, 164, 182, 185, 234, 196, 43, 87, 52, 141, 203, 140, 113, 75, 167, 45, 217, 126, 87, 170, 4, 33,
        217, 132, 182, 162, 93, 200, 231, 123, 55, 110, 84, 72, 13, 222, 236, 92, 36, 154, 182, 68, 173, 117, 7, 221,
        66, 91, 185, 146, 132, 243, 242, 95, 3, 151, 102, 92, 202, 85, 103, 189, 204, 14, 121, 168, 152, 151, 136, 79,
        146, 67, 118, 144, 116, 66, 35, 99, 222, 250, 54, 110, 84, 138, 106, 67, 51, 51, 239, 116, 220, 102, 83, 3,
        6, 189, 88, 214, 136, 40, 201, 150, 137, 103, 117, 47, 46, 107, 154, 45, 232, 229, 69, 75, 233, 149, 233, 123,
        165, 74, 18, 146, 77, 104, 11, 25, 207, 50, 90, 52, 232, 30, 217, 66, 133, 37, 240, 149, 52, 102, 105, 19,
        122, 8, 244, 28, 214, 116, 132, 84, 209, 144, 160, 106, 93, 117, 122, 245, 117, 191, 212, 74, 60, 126, 114, 34,
        76, 108, 11, 221, 110, 36, 158, 208, 217, 172, 97, 255, 238, 160, 119, 66, 65, 65, 16, 194, 114, 57, 74, 25,
        183, 75, 177, 6, 93, 207, 225, 203, 137, 23, 93, 73, 90, 190, 98, 185, 236, 244, 237, 218, 239, 58, 176, 119,
        50, 36, 157, 222, 33, 244, 208, 195, 113, 164, 113, 163, 211, 227, 72, 21, 66, 232, 74, 173, 59, 91, 184, 12,
        225, 128, 103, 11, 109, 16, 249, 250, 146, 22, 244, 3, 17, 246, 135, 61, 6, 109, 130, 8, 147, 138, 133, 228,
        246, 179, 235, 70, 242, 15, 81, 193, 104, 41, 196, 117, 123, 155, 166, 208, 40, 86, 42, 210, 235, 14, 77, 36,
        154, 159, 101, 160, 99, 209, 214, 143, 58, 38, 209, 206, 18, 46, 44, 59, 50, 104, 179, 7, 167, 61, 215, 38,
        118, 166, 202, 90, 220, 24, 132, 30, 49, 61, 9, 173, 20, 152, 16, 102, 23, 28, 22, 150, 187, 98, 209, 212,
        232, 56, 213, 3, 8, 91, 5, 51, 45, 127, 107, 88, 92, 209, 44, 44, 234, 190, 22, 58, 110, 95, 144, 228,
        210, 171, 24, 201, 39, 52, 82, 186, 223, 127, 42, 150, 44, 10, 171, 245, 46, 66, 135, 157, 65, 240, 3, 9,
        91, 131, 112, 174, 253, 223, 122, 35, 18, 246, 247, 173, 37, 180, 140, 221, 0, 105, 111, 184, 17, 8, 109, 37,
        253, 61, 82, 232, 29, 139, 6, 75, 189, 209, 45, 244, 247, 163, 214, 0, 131, 76, 104, 95, 170, 85, 34, 44,
        151, 163, 19, 178, 7, 148, 130, 210, 136, 97, 207, 100, 114, 251, 217, 117, 35, 249, 132, 6, 198, 71, 67, 70,
        242, 253, 92, 8, 17, 245, 148, 187, 43, 87, 76, 149, 129, 182, 208, 166, 10, 182, 179, 112, 109, 183, 99, 232,
        131, 124, 54, 114, 57, 110, 0, 36, 159, 208, 22, 210, 158, 37, 157, 233, 151, 92, 145, 244, 119, 189, 166, 58,
        217, 194, 240, 210, 128, 87, 174, 52, 58, 147, 99, 141, 88, 232, 70, 179, 119, 200, 78, 41, 41, 69, 75, 234,
        144, 160, 181, 208, 220, 0, 135, 153, 203, 90, 198, 251, 204, 45, 84, 202, 82, 173, 41, 46, 205, 57, 162, 26,
        85, 72, 148, 99, 144, 147, 43, 166, 6, 52, 64, 67, 232, 195, 165, 89, 135, 106, 93, 161, 122, 14, 26, 181,
        140, 142, 152, 27, 66, 199, 1, 88, 141, 204, 213, 77, 46, 172, 132, 173, 114, 217, 222, 171, 124, 165, 160, 222,
        82, 204, 45, 58, 50, 162, 2, 162, 22, 91, 3, 234, 114, 88, 63, 234, 56, 186, 220, 142, 65, 47, 151, 29,
        90, 173, 126, 22, 90, 145, 207, 246, 111, 137, 150, 48, 52, 53, 80, 33, 225, 135, 234, 186, 150, 221, 187, 66,
        17, 250, 175, 129, 66, 82, 199, 181, 186, 146, 233, 171, 138, 1, 79, 127, 251, 18, 225, 136, 90, 232, 182, 124,
        137, 161, 135, 61, 250, 217, 89, 36, 100, 183, 119, 119, 128, 215, 167, 225, 78, 130, 96, 129, 138, 6, 6, 217,
        89, 220, 18, 104, 23, 14, 238, 13, 240, 28, 219, 243, 204, 13, 67, 177, 114, 245, 166, 238, 76, 197, 50, 3,
        74, 104, 27, 70, 221, 157, 228, 138, 211, 104, 42, 150, 203, 186, 167, 142, 3, 164, 218, 123, 255, 238, 32, 209,
        13, 26, 187, 80, 209, 64, 212, 143, 53, 185, 80, 10, 70, 71, 66, 28, 119, 189, 215, 161, 162, 198, 141, 181,
        134, 90, 211, 90, 183, 198, 96, 126, 45, 126, 212, 45, 73, 246, 173, 229, 43, 26, 45, 209, 216, 173, 117, 57,
        20, 162, 227, 40, 246, 145, 207, 38, 12, 22, 168, 107, 224, 18, 131, 249, 203, 109, 41, 70, 10, 134, 84, 159,
        244, 183, 53, 138, 229, 21, 45, 35, 42, 218, 122, 142, 233, 193, 244, 163, 173, 31, 233, 56, 144, 210, 171, 154,
        98, 165, 44, 115, 9, 123, 33, 229, 201, 162, 48, 249, 191, 48, 22, 152, 214, 192, 25, 110, 128, 195, 45, 141,
        92, 38, 91, 136, 204, 38, 89, 136, 251, 220, 217, 70, 212, 4, 113, 0, 139, 101, 109, 148, 248, 1, 209, 113,
        148, 29, 150, 203, 253, 230, 18, 10, 161, 111, 144, 180, 183, 5, 206, 104, 224, 121, 6, 95, 209, 126, 117, 176,
        80, 204, 89, 178, 253, 198, 188, 33, 141, 27, 203, 21, 29, 157, 218, 97, 100, 5, 7, 209, 66, 87, 33, 184,
        208, 254, 111, 173, 222, 213, 65, 117, 221, 107, 37, 100, 89, 204, 223, 16, 49, 232, 22, 240, 188, 6, 142, 33,
        145, 142, 196, 66, 33, 211, 159, 118, 141, 135, 61, 13, 149, 82, 150, 90, 93, 22, 87, 237, 31, 62, 60, 59,
        152, 145, 142, 112, 14, 194, 243, 237, 169, 87, 173, 86, 20, 157, 233, 5, 5, 147, 227, 33, 19, 99, 189, 143,
        59, 97, 168, 0, 199, 52, 112, 22, 152, 33, 201, 231, 176, 133, 124, 206, 48, 90, 236, 157, 92, 208, 10, 202,
        85, 197, 249, 105, 23, 63, 94, 24, 54, 159, 134, 224, 252, 181, 221, 207, 215, 131, 109, 64, 235, 5, 8, 47,
        70, 255, 151, 226, 216, 122, 67, 247, 93, 244, 141, 20, 13, 185, 76, 226, 125, 104, 139, 112, 248, 140, 6, 206,
        3, 47, 95, 223, 253, 217, 126, 120, 78, 36, 114, 239, 147, 92, 169, 214, 53, 39, 207, 122, 98, 165, 53, 224,
        191, 12, 245, 111, 14, 86, 10, 60, 184, 4, 181, 199, 100, 159, 148, 68, 240, 22, 150, 29, 106, 141, 126, 89,
        66, 40, 197, 67, 130, 146, 143, 151, 128, 11, 113, 28, 250, 121, 6, 90, 209, 126, 245, 240, 60, 203, 120, 169,
        63, 161, 131, 80, 113, 252, 180, 203, 197, 25, 167, 19, 186, 171, 254, 49, 180, 142, 34, 237, 73, 175, 51, 108,
        13, 106, 143, 66, 227, 155, 242, 127, 37, 149, 54, 167, 207, 187, 84, 170, 186, 103, 203, 96, 173, 97, 106, 87,
        136, 219, 103, 49, 156, 32, 24, 224, 5, 160, 26, 167, 190, 127, 8, 12, 217, 212, 201, 205, 65, 105, 40, 141,
        132, 189, 231, 22, 34, 243, 12, 95, 57, 149, 226, 249, 99, 105, 140, 79, 52, 251, 237, 89, 88, 250, 151, 208,
        122, 145, 235, 74, 106, 219, 132, 218, 227, 176, 242, 187, 157, 105, 183, 26, 102, 230, 29, 142, 159, 246, 250, 166,
        189, 51, 105, 203, 93, 183, 181, 122, 102, 72, 19, 134, 69, 132, 195, 77, 141, 196, 166, 94, 5, 78, 92, 215,
        93, 218, 102, 104, 109, 185, 253, 102, 159, 76, 166, 247, 243, 142, 3, 51, 115, 14, 95, 127, 50, 203, 249, 105,
        55, 146, 109, 249, 80, 255, 10, 44, 252, 26, 52, 190, 119, 141, 219, 132, 89, 36, 218, 50, 15, 229, 207, 194,
        226, 175, 131, 255, 138, 60, 165, 164, 156, 240, 153, 151, 210, 60, 119, 44, 5, 125, 78, 210, 137, 209, 144, 59,
        110, 245, 111, 132, 164, 202, 113, 132, 195, 65, 52, 143, 129, 25, 224, 59, 192, 91, 72, 104, 196, 82, 41, 184,
        229, 96, 64, 169, 16, 82, 169, 186, 61, 95, 99, 44, 124, 243, 201, 44, 63, 254, 96, 150, 143, 127, 168, 34,
        125, 44, 108, 3, 234, 143, 65, 112, 18, 242, 31, 131, 220, 35, 224, 29, 6, 149, 67, 190, 170, 248, 235, 234,
        190, 87, 81, 218, 174, 103, 3, 50, 185, 217, 88, 171, 10, 171, 87, 108, 150, 118, 223, 141, 214, 179, 80, 253,
        19, 177, 206, 225, 12, 241, 201, 100, 21, 156, 60, 235, 241, 223, 191, 145, 227, 220, 37, 183, 111, 139, 220, 251,
        238, 104, 113, 243, 126, 63, 233, 26, 97, 11, 124, 23, 225, 48, 174, 186, 21, 236, 9, 170, 209, 131, 159, 0,
        118, 93, 199, 157, 219, 54, 40, 224, 208, 62, 159, 31, 59, 236, 139, 5, 238, 1, 71, 195, 197, 25, 135, 207,
        252, 127, 35, 236, 153, 12, 121, 215, 67, 245, 104, 140, 112, 75, 162, 11, 254, 107, 80, 249, 44, 120, 247, 128,
        123, 16, 156, 18, 168, 34, 168, 200, 73, 85, 105, 208, 35, 160, 11, 160, 242, 160, 50, 242, 24, 14, 16, 202,
        118, 108, 67, 252, 97, 83, 149, 4, 137, 137, 116, 25, 68, 39, 143, 89, 17, 183, 162, 117, 12, 252, 99, 210,
        128, 221, 182, 218, 7, 97, 129, 233, 89, 135, 63, 252, 175, 69, 30, 251, 139, 28, 198, 136, 175, 188, 22, 185,
        172, 229, 39, 30, 174, 49, 50, 146, 232, 165, 17, 192, 60, 240, 61, 160, 170, 110, 133, 248, 151, 245, 129, 103,
        129, 163, 192, 251, 175, 215, 158, 109, 39, 20, 48, 62, 102, 120, 215, 67, 117, 190, 251, 163, 76, 71, 42, 186,
        6, 90, 195, 51, 47, 166, 249, 127, 126, 103, 140, 90, 77, 241, 174, 183, 214, 41, 21, 13, 90, 25, 160, 10,
        254, 9, 240, 79, 210, 177, 194, 241, 214, 227, 123, 7, 148, 11, 164, 132, 232, 202, 37, 42, 39, 143, 132, 69,
        62, 208, 18, 159, 129, 144, 213, 46, 76, 156, 0, 137, 172, 180, 50, 171, 54, 223, 244, 21, 167, 207, 121, 124,
        238, 75, 5, 62, 247, 95, 138, 172, 84, 116, 79, 50, 91, 11, 247, 221, 209, 228, 221, 15, 213, 241, 146, 239,
        63, 31, 5, 158, 33, 42, 49, 114, 1, 34, 43, 61, 13, 60, 14, 188, 19, 72, 95, 183, 221, 219, 70, 120,
        174, 229, 125, 111, 171, 241, 133, 199, 10, 60, 251, 114, 170, 175, 111, 105, 129, 167, 158, 75, 243, 169, 79, 79,
        240, 177, 71, 42, 124, 232, 39, 106, 28, 62, 228, 83, 138, 231, 30, 170, 13, 46, 16, 187, 189, 138, 181, 80,
        93, 207, 169, 53, 143, 71, 239, 13, 13, 52, 90, 210, 38, 119, 110, 206, 225, 169, 103, 211, 124, 225, 241, 2,
        79, 252, 101, 134, 122, 159, 10, 21, 107, 161, 84, 52, 252, 213, 15, 85, 56, 176, 47, 72, 166, 255, 216, 65,
        19, 225, 236, 180, 186, 85, 30, 232, 190, 246, 86, 17, 63, 250, 5, 224, 77, 215, 122, 207, 174, 5, 52, 112,
        251, 97, 159, 143, 127, 168, 194, 201, 179, 163, 148, 171, 253, 19, 18, 74, 193, 153, 139, 46, 255, 230, 179, 37,
        190, 252, 205, 60, 15, 191, 169, 206, 67, 247, 55, 185, 229, 128, 207, 248, 152, 97, 100, 36, 196, 117, 197, 77,
        113, 29, 139, 234, 54, 216, 196, 127, 111, 204, 58, 90, 171, 8, 2, 240, 67, 81, 252, 173, 172, 104, 86, 202,
        154, 185, 69, 205, 137, 51, 41, 94, 57, 233, 241, 194, 171, 41, 94, 62, 225, 181, 247, 185, 31, 153, 93, 199,
        242, 200, 187, 171, 60, 242, 174, 90, 180, 6, 216, 236, 183, 52, 84, 120, 1, 248, 54, 93, 18, 232, 110, 66,
        91, 224, 21, 224, 49, 224, 30, 32, 117, 77, 119, 237, 26, 33, 147, 182, 252, 204, 7, 42, 60, 243, 82, 138,
        47, 62, 158, 39, 236, 53, 194, 33, 130, 142, 226, 211, 47, 30, 247, 120, 233, 132, 199, 231, 191, 108, 216, 53,
        30, 178, 111, 42, 228, 208, 62, 159, 66, 78, 230, 254, 229, 114, 6, 207, 177, 168, 104, 67, 74, 75, 24, 112,
        163, 214, 209, 24, 88, 169, 138, 150, 100, 105, 69, 115, 230, 162, 199, 220, 162, 252, 189, 82, 113, 104, 182, 0,
        20, 142, 182, 61, 93, 12, 160, 61, 223, 251, 225, 55, 53, 249, 95, 126, 126, 133, 221, 147, 65, 210, 201, 220,
        2, 190, 130, 68, 55, 218, 71, 218, 38, 116, 228, 118, 44, 33, 132, 254, 43, 192, 253, 215, 122, 15, 175, 5,
        20, 176, 127, 79, 192, 223, 249, 133, 101, 22, 151, 28, 190, 241, 100, 134, 32, 84, 125, 137, 162, 160, 29, 69,
        168, 212, 68, 98, 122, 252, 116, 10, 200, 0, 10, 173, 132, 100, 235, 180, 200, 155, 184, 214, 91, 43, 164, 54,
        70, 97, 35, 93, 168, 86, 145, 213, 215, 162, 105, 190, 28, 59, 227, 133, 225, 91, 238, 107, 240, 247, 63, 185,
        200, 253, 119, 182, 164, 245, 89, 178, 9, 253, 34, 226, 110, 44, 197, 238, 6, 172, 182, 208, 32, 95, 193, 115,
        192, 163, 192, 143, 1, 185, 107, 180, 115, 215, 20, 142, 134, 251, 239, 110, 242, 127, 253, 175, 139, 120, 222, 40,
        95, 127, 34, 75, 173, 161, 34, 226, 244, 135, 82, 66, 110, 167, 103, 184, 109, 53, 250, 205, 58, 233, 7, 173,
        37, 86, 254, 122, 219, 93, 139, 48, 20, 137, 232, 219, 31, 104, 240, 119, 127, 105, 153, 119, 62, 212, 144, 84,
        119, 178, 201, 92, 67, 56, 250, 28, 107, 142, 116, 157, 29, 177, 146, 94, 121, 16, 248, 52, 178, 64, 76, 38,
        148, 88, 182, 231, 94, 73, 243, 217, 47, 20, 249, 211, 175, 231, 56, 119, 201, 3, 236, 80, 140, 62, 139, 45,
        250, 228, 68, 200, 7, 223, 89, 229, 151, 62, 86, 230, 205, 247, 54, 228, 164, 76, 54, 153, 65, 252, 230, 255,
        3, 120, 170, 219, 58, 67, 127, 66, 103, 129, 79, 2, 191, 14, 76, 110, 247, 222, 93, 55, 68, 185, 143, 75,
        179, 14, 95, 251, 110, 142, 71, 191, 154, 231, 201, 167, 51, 204, 45, 200, 52, 41, 237, 208, 83, 35, 113, 61,
        17, 134, 96, 172, 162, 152, 55, 188, 241, 174, 38, 63, 253, 129, 42, 127, 229, 221, 53, 110, 218, 31, 105, 183,
        147, 79, 230, 89, 224, 159, 0, 191, 15, 212, 95, 151, 208, 208, 38, 245, 97, 224, 55, 128, 159, 3, 146, 45,
        111, 113, 192, 111, 41, 78, 158, 117, 249, 193, 51, 25, 254, 226, 251, 89, 142, 190, 144, 230, 204, 69, 151, 106,
        77, 97, 172, 138, 34, 11, 178, 208, 235, 23, 101, 216, 106, 88, 219, 185, 25, 43, 190, 244, 228, 120, 200, 189,
        71, 90, 188, 231, 173, 117, 222, 249, 80, 157, 59, 111, 107, 145, 205, 218, 118, 110, 38, 225, 240, 129, 63, 6,
        254, 49, 112, 114, 45, 153, 225, 50, 105, 110, 123, 2, 13, 188, 23, 248, 23, 192, 3, 219, 179, 127, 3, 4,
        5, 104, 25, 104, 63, 61, 231, 112, 250, 172, 203, 139, 199, 83, 188, 122, 42, 197, 241, 211, 30, 231, 46, 73,
        169, 83, 173, 174, 169, 55, 21, 205, 166, 194, 180, 101, 198, 170, 199, 116, 128, 181, 127, 92, 6, 182, 251, 174,
        19, 2, 204, 164, 44, 133, 156, 140, 119, 190, 229, 144, 207, 125, 71, 90, 188, 225, 206, 38, 119, 221, 238, 115,
        96, 175, 79, 62, 23, 189, 49, 241, 201, 192, 54, 126, 4, 252, 223, 192, 215, 212, 173, 189, 143, 250, 114, 132,
        6, 113, 61, 254, 38, 240, 15, 128, 125, 91, 191, 127, 3, 136, 136, 216, 24, 153, 97, 88, 173, 75, 76, 120,
        105, 89, 198, 191, 149, 43, 154, 185, 69, 135, 139, 179, 14, 229, 170, 38, 8, 20, 229, 170, 106, 255, 29, 195,
        24, 105, 166, 30, 4, 10, 63, 186, 5, 161, 180, 76, 8, 163, 18, 63, 165, 68, 214, 154, 77, 91, 114, 25,
        131, 235, 202, 2, 111, 124, 52, 164, 84, 48, 28, 216, 27, 176, 127, 183, 84, 218, 76, 78, 4, 140, 143, 25,
        138, 89, 131, 19, 47, 229, 111, 28, 34, 3, 92, 64, 140, 107, 79, 87, 35, 198, 101, 237, 71, 68, 234, 221,
        192, 63, 4, 126, 17, 40, 110, 221, 254, 13, 1, 186, 245, 69, 93, 151, 126, 63, 84, 248, 190, 34, 48, 82,
        49, 30, 134, 16, 4, 172, 171, 188, 54, 70, 250, 79, 135, 86, 22, 112, 38, 242, 127, 77, 100, 88, 149, 178,
        146, 152, 113, 133, 216, 90, 73, 164, 195, 75, 129, 227, 90, 210, 158, 37, 229, 202, 107, 186, 247, 227, 6, 112,
        45, 214, 162, 12, 252, 1, 240, 207, 129, 75, 253, 200, 12, 27, 184, 32, 218, 19, 40, 224, 78, 224, 159, 33,
        241, 233, 68, 166, 197, 55, 140, 94, 105, 234, 126, 216, 44, 241, 186, 73, 123, 53, 219, 73, 22, 154, 192, 151,
        129, 95, 3, 94, 82, 183, 94, 254, 219, 232, 45, 59, 91, 13, 139, 148, 104, 125, 26, 24, 7, 222, 190, 193,
        247, 37, 19, 107, 149, 158, 219, 181, 237, 29, 128, 104, 245, 159, 68, 184, 247, 50, 27, 248, 134, 94, 87, 42,
        27, 153, 119, 3, 124, 31, 248, 45, 68, 149, 55, 0, 53, 73, 59, 72, 56, 66, 132, 107, 191, 133, 112, 207,
        92, 206, 213, 136, 177, 33, 237, 119, 180, 161, 16, 248, 42, 240, 155, 72, 13, 226, 14, 169, 119, 176, 93, 8,
        17, 142, 253, 38, 194, 185, 112, 35, 100, 134, 77, 86, 167, 68, 139, 68, 15, 248, 8, 240, 41, 224, 62, 110,
        100, 247, 99, 7, 219, 129, 0, 209, 55, 255, 11, 36, 189, 237, 111, 148, 204, 112, 5, 229, 86, 93, 164, 126,
        31, 240, 171, 192, 195, 36, 84, 153, 183, 131, 107, 142, 22, 240, 4, 226, 102, 124, 149, 77, 146, 25, 174, 220,
        186, 250, 136, 210, 105, 25, 248, 21, 164, 202, 165, 112, 133, 219, 218, 193, 14, 64, 58, 31, 253, 57, 178, 0,
        124, 146, 43, 140, 178, 95, 81, 2, 215, 118, 234, 195, 227, 144, 222, 47, 3, 31, 5, 246, 94, 201, 246, 118,
        112, 195, 227, 34, 240, 5, 224, 119, 232, 138, 102, 108, 214, 58, 195, 85, 86, 120, 119, 17, 123, 55, 240, 113,
        164, 200, 246, 126, 164, 42, 116, 7, 59, 120, 61, 4, 192, 211, 192, 103, 129, 63, 1, 166, 225, 202, 136, 28,
        227, 170, 37, 54, 93, 164, 206, 2, 239, 0, 254, 26, 240, 65, 146, 172, 210, 219, 193, 86, 96, 22, 41, 38,
        249, 44, 210, 113, 160, 14, 87, 71, 102, 216, 162, 30, 28, 93, 164, 6, 184, 25, 248, 48, 98, 177, 31, 68,
        74, 59, 118, 176, 131, 24, 117, 224, 41, 224, 243, 192, 159, 2, 167, 226, 39, 174, 150, 204, 176, 197, 77, 101,
        214, 88, 235, 123, 16, 98, 127, 36, 250, 123, 39, 188, 119, 99, 195, 71, 138, 90, 255, 43, 240, 223, 145, 56,
        243, 150, 88, 229, 110, 108, 185, 170, 119, 141, 181, 30, 69, 98, 213, 31, 0, 30, 1, 238, 230, 70, 215, 130,
        220, 120, 104, 34, 68, 254, 10, 226, 98, 60, 15, 44, 197, 79, 110, 37, 153, 97, 27, 219, 126, 173, 33, 246,
        24, 112, 59, 240, 227, 192, 79, 2, 111, 4, 38, 182, 243, 243, 119, 112, 93, 97, 145, 142, 70, 71, 145, 240,
        238, 183, 144, 254, 115, 237, 134, 160, 91, 77, 228, 246, 118, 183, 103, 179, 29, 172, 33, 118, 1, 137, 136, 220,
        135, 136, 156, 222, 14, 220, 134, 16, 62, 78, 195, 239, 144, 124, 184, 16, 11, 134, 12, 66, 216, 19, 72, 127,
        151, 239, 34, 90, 140, 105, 186, 38, 68, 108, 23, 145, 219, 219, 223, 222, 205, 119, 176, 134, 216, 30, 144, 7,
        166, 16, 203, 253, 102, 196, 207, 190, 35, 122, 172, 128, 100, 31, 85, 215, 13, 118, 200, 126, 189, 208, 93, 142,
        30, 223, 90, 8, 81, 103, 144, 216, 241, 243, 72, 75, 219, 87, 163, 199, 170, 68, 237, 185, 96, 251, 137, 220,
        254, 156, 107, 243, 49, 130, 53, 164, 142, 225, 34, 126, 117, 30, 169, 138, 57, 4, 28, 1, 238, 5, 14, 34,
        22, 61, 23, 61, 95, 136, 94, 187, 67, 236, 107, 3, 139, 248, 192, 21, 132, 160, 117, 100, 12, 224, 25, 132,
        192, 199, 162, 191, 47, 68, 207, 55, 233, 49, 58, 236, 90, 145, 25, 224, 127, 0, 199, 42, 133, 252, 31, 70,
        203, 199, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];


}

/// Decodes one of the embedded About link PNGs into an egui texture.
/// `as_white` turns the black GitHub mark into a white one (keeping alpha)
/// so it reads cleanly on the dark glass pill.
fn load_link_icon_texture(
    ctx: &egui::Context,
    bytes: &[u8],
    name: &str,
    as_white: bool,
) -> Option<egui::TextureHandle> {
    let (w, h, mut rgba) = decode_png_rgba(bytes)?;
    if as_white {
        for px in rgba.chunks_exact_mut(4) {
            px[0] = 255;
            px[1] = 255;
            px[2] = 255;
        }
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

/// Loads the four real PNG icons embedded with `include_bytes!`.
fn load_link_icon_textures(ctx: &egui::Context) -> [Option<egui::TextureHandle>; 4] {
    [
        load_link_icon_texture(
            ctx,
            about_icons::YOUTUBE_PNG,
            "about-youtube",
            false,
        ),
        load_link_icon_texture(
            ctx,
            about_icons::GITHUB_PNG,
            "about-github",
            false,
        ),
        load_link_icon_texture(
            ctx,
            about_icons::BMC_PNG,
            "about-bmc",
            false,
        ),
        None,
    ]
}

// ---------------------------------------------------------------------------
// Settings persisted in the Windows Registry (HKCU\Software\WSA Next).
// No JSON / config files: every option is a readable REG_SZ value.
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct Persisted {
    glass_level: f32,
    glass_menu: bool,
    still_image: bool,
    live_on: bool,
    /// Backdrop theme label ("Hex", "Sci-Fi", …).
    theme: String,
    /// Selected live wallpaper clip filename (e.g. "lanterns-dusk.mp4").
    live_wallpaper: String,
    intensity: f32,
    speed: f32,
    auto_theme: bool,
    auto_interval: f32,
    auto_update: bool,
    cursor_follow: bool,
    pulse_enabled: bool,
}

impl Default for Persisted {
    fn default() -> Self {
        Self {
            glass_level: 1.0,
            glass_menu: false,
            still_image: true,
            live_on: true,
            theme: AnimStyle::Hex.label().to_string(),
            live_wallpaper: String::new(),
            intensity: 1.0,
            speed: 1.0,
            auto_theme: false,
            auto_interval: 60.0,
            auto_update: false,
            cursor_follow: true,
            pulse_enabled: true,
        }
    }
}

impl Persisted {
    fn sanitize(&mut self) {
        if !self.glass_level.is_finite() {
            self.glass_level = 1.0;
        }
        self.glass_level = self.glass_level.clamp(0.0, 2.0);
        if !self.intensity.is_finite() {
            self.intensity = 1.0;
        }
        self.intensity = self.intensity.clamp(0.0, 1.50);
        if !self.speed.is_finite() {
            self.speed = 1.0;
        }
        self.speed = self.speed.clamp(0.25, 2.50);
        if !self.auto_interval.is_finite() {
            self.auto_interval = 60.0;
        }
        self.auto_interval = self.auto_interval.clamp(15.0, 600.0);
        let theme = AnimStyle::from_label(self.theme.trim()).unwrap_or(AnimStyle::Hex);
        self.theme = theme.label().to_string();
        self.live_wallpaper = self.live_wallpaper.trim().to_string();
    }
}

mod persist {
    use super::Persisted;
    use std::ffi::c_void;

    const KEY: &str = "Software\\WSA Next";
    const REG_SZ: u32 = 1;
    const KEY_READ: u32 = 0x20019;
    const KEY_ALL_ACCESS: u32 = 0xF003F;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            hkey: *mut c_void,
            subkey: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            sam: u32,
            security: *const c_void,
            result: *mut *mut c_void,
            disposition: *mut u32,
        ) -> i32;
        fn RegOpenKeyExW(
            hkey: *mut c_void,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut *mut c_void,
        ) -> i32;
        fn RegSetValueExW(
            hkey: *mut c_void,
            name: *const u16,
            reserved: u32,
            typ: u32,
            data: *const u8,
            cb: u32,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: *mut c_void,
            name: *const u16,
            reserved: *mut u32,
            typ: *mut u32,
            data: *mut u8,
            cb: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: *mut c_void) -> i32;
    }

    fn hkcu() -> *mut c_void {
        (0x80000001u32 as i32) as isize as *mut c_void
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_str(key: *mut c_void, name: &str) -> Option<String> {
        let name = wide(name);
        unsafe {
            let mut ty = 0u32;
            let mut cb = 0u32;
            if RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                std::ptr::null_mut(),
                &mut cb,
            ) != 0
            {
                return None;
            }
            if ty != REG_SZ || cb == 0 {
                return None;
            }
            let mut buf = vec![0u16; (cb as usize + 1) / 2 + 1];
            let mut cb2 = (buf.len() * 2) as u32;
            if RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut cb2,
            ) != 0
            {
                return None;
            }
            let n = (cb2 as usize / 2).min(buf.len());
            let end = buf[..n].iter().position(|&c| c == 0).unwrap_or(n);
            String::from_utf16(&buf[..end]).ok()
        }
    }

    fn write_str(key: *mut c_void, name: &str, value: &str) -> bool {
        let name = wide(name);
        let data = wide(value);
        let cb = (data.len() * 2) as u32;
        unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                cb,
            ) == 0
        }
    }

    pub fn load() -> Persisted {
        let mut p = Persisted::default();
        let sub = wide(KEY);
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            if RegOpenKeyExW(hkcu(), sub.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return p;
            }
            let get_bool = |name: &str, d: bool| -> bool {
                match read_str(key, name) {
                    Some(v) => match v.trim().to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" | "on" => true,
                        "false" | "0" | "no" | "off" => false,
                        _ => d,
                    },
                    None => d,
                }
            };
            let get_f32 = |name: &str, d: f32| -> f32 {
                read_str(key, name)
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(d)
            };
            p.glass_level = get_f32("GlassLevel", p.glass_level);
            p.glass_menu = get_bool("GlassMenu", p.glass_menu);
            p.still_image = get_bool("StillImage", p.still_image);
            p.live_on = get_bool("LiveOn", p.live_on);
            if let Some(v) = read_str(key, "Theme") {
                p.theme = v;
            }
            if let Some(v) = read_str(key, "LiveWallpaper") {
                p.live_wallpaper = v;
            }
            p.intensity = get_f32("Intensity", p.intensity);
            p.speed = get_f32("Speed", p.speed);
            p.auto_theme = get_bool("AutoTheme", p.auto_theme);
            p.auto_interval = get_f32("AutoInterval", p.auto_interval);
            p.auto_update = get_bool("AutoUpdate", p.auto_update);
            p.cursor_follow = get_bool("CursorFollow", p.cursor_follow);
            p.pulse_enabled = get_bool("PulseEnabled", p.pulse_enabled);
            RegCloseKey(key);
        }
        p.sanitize();
        p
    }

    pub fn save(p: &Persisted) {
        let sub = wide(KEY);
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            let mut disp = 0u32;
            if RegCreateKeyExW(
                hkcu(),
                sub.as_ptr(),
                0,
                std::ptr::null_mut(),
                0,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut key,
                &mut disp,
            ) != 0
            {
                return;
            }
            let b = |v: bool| if v { "true" } else { "false" };
            write_str(key, "GlassLevel", &format!("{:.4}", p.glass_level));
            write_str(key, "GlassMenu", b(p.glass_menu));
            write_str(key, "StillImage", b(p.still_image));
            write_str(key, "LiveOn", b(p.live_on));
            write_str(key, "Theme", &p.theme);
            write_str(key, "LiveWallpaper", &p.live_wallpaper);
            write_str(key, "Intensity", &format!("{:.4}", p.intensity));
            write_str(key, "Speed", &format!("{:.4}", p.speed));
            write_str(key, "AutoTheme", b(p.auto_theme));
            write_str(key, "AutoInterval", &format!("{:.4}", p.auto_interval));
            write_str(key, "AutoUpdate", b(p.auto_update));
            write_str(key, "CursorFollow", b(p.cursor_follow));
            write_str(key, "PulseEnabled", b(p.pulse_enabled));
            RegCloseKey(key);
        }
    }

    /// Last destination root used by the file sync installer/updater.
    /// Stored in the same HKCU\Software\WSA Next hive.
    pub fn load_previous_destination() -> Option<String> {
        let sub = wide(KEY);
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            if RegOpenKeyExW(hkcu(), sub.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return None;
            }
            let value = read_str(key, "PreviousDestination");
            RegCloseKey(key);
            value
        }
    }

    pub fn save_previous_destination(path: &str) {
        let sub = wide(KEY);
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            let mut disp = 0u32;
            if RegCreateKeyExW(
                hkcu(),
                sub.as_ptr(),
                0,
                std::ptr::null_mut(),
                0,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut key,
                &mut disp,
            ) != 0
            {
                return;
            }
            write_str(key, "PreviousDestination", path);
            RegCloseKey(key);
        }
    }
}

// ---------------------------------------------------------------------------
// Taskbar icon — winit's ViewportBuilder::with_icon only sends WM_SETICON with
// ICON_SMALL on Windows, which leaves the taskbar button / Alt-Tab entry using
// no large icon. Load a proper multi-size ICO and set ICON_BIG + ICON_SMALL on
// the real HWND (and the window class) once the window exists.
// ---------------------------------------------------------------------------
mod win_icon {
    use std::ffi::c_void;
    use std::path::PathBuf;

    const IMAGE_ICON: u32 = 1;
    const LR_LOADFROMFILE: u32 = 0x0000_0010;
    const LR_DEFAULTSIZE: u32 = 0x0000_0040;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const GCLP_HICON: i32 = -14;
    const GCLP_HICONSM: i32 = -34;
    const SM_CXSMICON: i32 = 49;
    const SM_CYSMICON: i32 = 50;

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> *mut c_void;
        fn LoadImageW(
            hinst: *mut c_void,
            name: *const u16,
            typ: u32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> *mut c_void;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn SetClassLongPtrW(hwnd: *mut c_void, index: i32, value: isize) -> isize;
        fn GetSystemMetrics(index: i32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn load_icon(hinst: *mut c_void, cx: i32, cy: i32, flags: u32) -> *mut c_void {
        // Group icon resource ID 1 is what scripts\patch_exe.py writes.
        let res_id = 1usize as *const u16;
        let h = unsafe { LoadImageW(hinst, res_id, IMAGE_ICON, cx, cy, flags) };
        if !h.is_null() {
            return h;
        }
        // Fallback: assets\icon.ico beside the EXE or in the working dir.
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                roots.push(dir.join("assets").join("icon.ico"));
                roots.push(dir.join("icon.ico"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            roots.push(cwd.join("assets").join("icon.ico"));
        }
        for p in roots {
            if !p.is_file() {
                continue;
            }
            let path = wide(&p.to_string_lossy());
            let h = unsafe {
                LoadImageW(
                    std::ptr::null_mut(),
                    path.as_ptr(),
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_LOADFROMFILE | flags,
                )
            };
            if !h.is_null() {
                return h;
            }
        }
        std::ptr::null_mut()
    }

    /// Attach the large + small icons to the app window. Returns false only
    /// while the window cannot be found yet (retried next frame).
    pub fn apply() -> bool {
        let title = wide(crate::APP_NAME);
        let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if hwnd.is_null() {
            return false;
        }
        let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
        let big = load_icon(hinst, 0, 0, LR_DEFAULTSIZE);
        let sx = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let sy = unsafe { GetSystemMetrics(SM_CYSMICON) };
        let small = load_icon(hinst, sx, sy, 0);
        unsafe {
            if !big.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_BIG, big as isize);
                SetClassLongPtrW(hwnd, GCLP_HICON, big as isize);
            }
            if !small.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL, small as isize);
                SetClassLongPtrW(hwnd, GCLP_HICONSM, small as isize);
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// WSA installation check — runs before the window is created. Installed means
// the normal "WSA Next" tab with an empty placeholder; not installed means
// the first tab becomes "WSA Next Installer" and shows the intro flow.
// ---------------------------------------------------------------------------
/// WSA Virtualization Bypass for the installer's "Checking System" step.
/// Mirrors app.py's virtualization_bypass_for_wsa checks and fixes.
mod syscheck {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Row labels mirror app.py's check_sub_status inside
    /// virtualization_bypass_for_wsa.
    pub const ROWS: [&str; 6] = [
        "Checking Hyper-V features",
        "Checking for problematic Windows Updates",
        "Checking WSL feature",
        "Adding Defender exclusion",
        "Applying registry fix (VBS)",
        "Applying registry fix (FsDepends)",
    ];

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum RowPhase {
        Pending,
        Checking,
        Done,
    }

    #[derive(Clone, Copy)]
    pub struct RowState {
        pub phase: RowPhase,
        pub detail: &'static str,
    }

    impl RowState {
        const fn pending() -> Self {
            Self {
                phase: RowPhase::Pending,
                detail: "",
            }
        }
    }

    /// Live snapshot sent after every sequential bypass step so the UI shows
    /// exactly one row as Checking while later rows stay Pending.
    #[derive(Clone, Copy)]
    pub struct CheckProgress {
        pub rows: [RowState; 6],
        pub restart_needed: bool,
    }

    impl CheckProgress {
        pub fn initial() -> Self {
            Self {
                rows: [RowState::pending(); 6],
                restart_needed: false,
            }
        }
    }

    /// Messages sent from the background bypass thread.
    pub enum CheckEvent {
        Progress(CheckProgress),
        Done(CheckResult),
    }

    pub struct CheckResult {
        pub rows: [RowState; 6],
        pub restart_needed: bool,
    }

    // --- System Check (step 1) -------------------------------------------
    pub const SCAN_ROWS: [&str; 7] = [
        "Windows Version",
        "Hardware Virtualization",
        "Hyper-V",
        "Virtual Machine Platform",
        "Windows Hypervisor Platform",
        "Windows Subsystem for Linux",
        "WSA Installed",
    ];

    const FEATURES: [(&str, &str); 4] = [
        ("Microsoft-Hyper-V", "Hyper-V"),
        ("VirtualMachinePlatform", "Virtual Machine Platform"),
        ("HypervisorPlatform", "Windows Hypervisor Platform"),
        ("Microsoft-Windows-Subsystem-Linux", "Windows Subsystem for Linux"),
    ];

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum ScanStatus {
        Pending,
        Checking,
        Ready,
        PendingRestart,
        Disabled,
        Warning,
        Failed,
    }

    #[derive(Clone, Copy)]
    pub struct ScanRow {
        pub status: ScanStatus,
        pub detail: &'static str,
    }

    impl ScanRow {
        const fn pending() -> Self {
            Self {
                status: ScanStatus::Pending,
                detail: "",
            }
        }
    }

    #[derive(Clone, Copy)]
    pub struct ScanProgress {
        pub rows: [ScanRow; 7],
        pub missing_features: bool,
        pub bios_disabled: bool,
        pub restart_needed: bool,
    }

    impl ScanProgress {
        pub fn initial() -> Self {
            Self {
                rows: [ScanRow::pending(); 7],
                missing_features: false,
                bios_disabled: false,
                restart_needed: false,
            }
        }
    }

    #[derive(Clone, Copy)]
    pub struct ScanResult {
        pub rows: [ScanRow; 7],
        pub missing_features: bool,
        pub bios_disabled: bool,
        pub restart_needed: bool,
        pub missing: [bool; 4],
    }

    pub enum ScanEvent {
        Progress(ScanProgress),
        Done(ScanResult),
    }

    pub fn failed_scan_result() -> ScanResult {
        ScanProgress {
            rows: [ScanRow {
                status: ScanStatus::Warning,
                detail: "Unknown",
            }; 7],
            missing_features: false,
            bios_disabled: false,
            restart_needed: false,
        }
        .into_result([false; 4])
    }

    impl ScanProgress {
        fn into_result(self, missing: [bool; 4]) -> ScanResult {
            ScanResult {
                rows: self.rows,
                missing_features: self.missing_features,
                bios_disabled: self.bios_disabled,
                restart_needed: self.restart_needed,
                missing,
            }
        }
    }

    fn run_code(program: &str, args: &[String], timeout: Duration) -> Option<i32> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) => {
                    if started.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    fn run_capture(program: &str, args: &[String], timeout: Duration) -> Option<String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    let mut buf = Vec::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        let _ = stdout.read_to_end(&mut buf);
                    }
                    return Some(String::from_utf8_lossy(&buf).to_string());
                }
                Ok(None) => {
                    if started.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    fn ps_args(script: &str) -> Vec<String> {
        vec![
            "-NoProfile".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ]
    }

    fn ps_code(script: &str, timeout_secs: u64) -> Option<i32> {
        run_code(
            "powershell.exe",
            &ps_args(script),
            Duration::from_secs(timeout_secs),
        )
    }

    fn ps_capture(script: &str, timeout_secs: u64) -> Option<String> {
        run_capture(
            "powershell.exe",
            &ps_args(script),
            Duration::from_secs(timeout_secs),
        )
    }

    fn cancelled(cancel: &AtomicBool) -> bool {
        cancel.load(Ordering::Relaxed)
    }

    /// app.py `_feature_pending_restart`.
    fn feature_pending_restart(feature: &str) -> bool {
        let script = format!(
            "(Get-WindowsOptionalFeature -Online -FeatureName '{}').State",
            feature
        );
        match ps_capture(&script, 30) {
            Some(out) => {
                let state = out.trim().to_ascii_lowercase();
                state.contains("pendingrestart") || state.contains("pending")
            }
            None => false,
        }
    }

    /// app.py `_ensure_hyper_v`.
    fn ensure_hyper_v(cancel: &AtomicBool) -> bool {
        if cancelled(cancel) {
            return false;
        }
        let mut restart_needed = false;
        for feat in [
            "Microsoft-Hyper-V",
            "VirtualMachinePlatform",
            "HypervisorPlatform",
        ] {
            let script = format!(
                "Enable-WindowsOptionalFeature -Online -FeatureName {} -All -NoRestart -ErrorAction SilentlyContinue",
                feat
            );
            if ps_code(&script, 60) == Some(0) && feature_pending_restart(feat) {
                restart_needed = true;
            }
        }
        restart_needed
    }

    /// app.py `_uninstall_problematic_kbs`.
    fn uninstall_problematic_kbs(cancel: &AtomicBool) {
        if cancelled(cancel) {
            return;
        }
        for kb in ["KB5062553", "KB5064081", "KB5072033", "KB5094126"] {
            if cancelled(cancel) {
                return;
            }
            let check = format!("Get-HotFix -Id {} -ErrorAction SilentlyContinue", kb);
            if let Some(out) = ps_capture(&check, 30) {
                if out.contains(kb) {
                    let uninstall = format!(
                        "wusa.exe /uninstall /kb:{} /quiet /norestart",
                        kb
                    );
                    let _ = ps_code(&uninstall, 120);
                }
            }
        }
    }

    /// app.py `_ensure_wsl`.
    fn ensure_wsl(cancel: &AtomicBool) -> bool {
        if cancelled(cancel) {
            return false;
        }
        let feat = "Microsoft-Windows-Subsystem-Linux";
        let script = format!(
            "Enable-WindowsOptionalFeature -Online -FeatureName {} -All -NoRestart -ErrorAction SilentlyContinue",
            feat
        );
        ps_code(&script, 60) == Some(0) && feature_pending_restart(feat)
    }

    /// Defender exclusion folder; WSA Next's own install folder is the
    /// equivalent of app.py's WSA_DEST_DIR.
    fn wsa_dest_dir() -> String {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.to_string_lossy().to_string();
            }
        }
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
        format!("{}\\WSA Next", pf)
    }

    /// app.py `_add_defender_exclusion`.
    fn add_defender_exclusion(cancel: &AtomicBool) {
        if cancelled(cancel) {
            return;
        }
        let path = wsa_dest_dir();
        let script = format!("Add-MpPreference -ExclusionPath '{}' -ErrorAction Stop", path);
        let _ = ps_code(&script, 30);
    }

    /// app.py `_apply_registry_vbs_fix`.
    fn apply_registry_vbs_fix(cancel: &AtomicBool) {
        if cancelled(cancel) {
            return;
        }
        let args: Vec<String> = [
            "add",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
            "/v",
            "EnableVirtualizationBasedSecurity",
            "/t",
            "REG_DWORD",
            "/d",
            "0",
            "/f",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let _ = run_code("reg", &args, Duration::from_secs(15));
    }

    /// app.py `_apply_registry_fsdepends_fix`.
    fn apply_registry_fsdepends_fix(cancel: &AtomicBool) {
        if cancelled(cancel) {
            return;
        }
        let args: Vec<String> = [
            "add",
            r"HKLM\SYSTEM\CurrentControlSet\Services\FsDepends",
            "/v",
            "Start",
            "/t",
            "REG_DWORD",
            "/d",
            "0",
            "/f",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let _ = run_code("reg", &args, Duration::from_secs(15));
    }

    /// Run app.py's virtualization_bypass_for_wsa strictly one step at a time,
    /// reporting a fresh snapshot after every step.
    pub fn run<F: FnMut(CheckProgress)>(
        cancel: Arc<AtomicBool>,
        mut on_progress: F,
    ) -> CheckResult {
        let mut p = CheckProgress::initial();
        on_progress(p);

        for i in 0..ROWS.len() {
            if cancelled(&cancel) {
                break;
            }
            p.rows[i].phase = RowPhase::Checking;
            on_progress(p);
            match i {
                0 => {
                    if ensure_hyper_v(&cancel) {
                        p.restart_needed = true;
                    }
                    p.rows[i].detail = "All enabled";
                }
                1 => {
                    uninstall_problematic_kbs(&cancel);
                    p.rows[i].detail = "OK";
                }
                2 => {
                    if ensure_wsl(&cancel) {
                        p.restart_needed = true;
                    }
                    p.rows[i].detail = "OK";
                }
                3 => {
                    add_defender_exclusion(&cancel);
                    p.rows[i].detail = "Excluded";
                }
                4 => {
                    apply_registry_vbs_fix(&cancel);
                    p.rows[i].detail = "Applied";
                }
                5 => {
                    apply_registry_fsdepends_fix(&cancel);
                    p.rows[i].detail = "Applied";
                }
                _ => {}
            }
            if cancelled(&cancel) {
                break;
            }
            p.rows[i].phase = RowPhase::Done;
            on_progress(p);
        }

        CheckResult {
            rows: p.rows,
            restart_needed: p.restart_needed,
        }
    }

    // --- System Check scanner (step 1) -----------------------------------

    fn windows_version_row() -> ScanRow {
        if let Some(out) = ps_capture("[System.Environment]::OSVersion.Version.Build", 15) {
            if let Ok(build) = out.trim().parse::<u32>() {
                if build >= 22000 {
                    return ScanRow {
                        status: ScanStatus::Ready,
                        detail: "Windows 11",
                    };
                }
                return ScanRow {
                    status: ScanStatus::Ready,
                    detail: "Windows 10",
                };
            }
        }
        ScanRow {
            status: ScanStatus::Warning,
            detail: "Unknown",
        }
    }

    /// app.py `_check_bios_virtualization` (all five fallbacks).
    fn bios_virtualization_enabled() -> bool {
        if let Some(out) = ps_capture(
            "Get-CimInstance -ClassName Win32_Processor | Select-Object -First 1 -ExpandProperty VirtualizationFirmwareEnabled",
            15,
        ) {
            if out.trim().eq_ignore_ascii_case("true") {
                return true;
            }
        }
        if let Some(out) = run_capture("systeminfo", &[], Duration::from_secs(30)) {
            let lower = out.to_ascii_lowercase();
            if lower.contains("a hypervisor has been detected") {
                return true;
            }
            if let Some(pos) = lower.find("hyper-v requirements") {
                let tail = &lower[pos..];
                let seg: String = tail.chars().take(240).collect();
                if seg.contains("yes") {
                    return true;
                }
            }
        }
        if let Some(out) = ps_capture(
            "(Get-ComputerInfo -Property HyperVRequirementVirtualizationFirmwareEnabled -ErrorAction SilentlyContinue).HyperVRequirementVirtualizationFirmwareEnabled",
            15,
        ) {
            if out.trim().eq_ignore_ascii_case("true") {
                return true;
            }
        }
        if let Some(out) = ps_capture(
            "(Get-WindowsOptionalFeature -Online -FeatureName Microsoft-Hyper-V-All -ErrorAction SilentlyContinue).State",
            15,
        ) {
            if out.trim().eq_ignore_ascii_case("enabled") {
                return true;
            }
        }
        if let Some(out) = ps_capture(
            "(Get-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Configuration Manager' -ErrorAction SilentlyContinue).VmMonitorModeExtensions",
            10,
        ) {
            let t = out.trim().to_ascii_lowercase();
            if !t.is_empty() && t != "false" && t != "0" {
                return true;
            }
        }
        false
    }

    fn feature_state(feature: &str) -> Option<String> {
        let script = format!(
            "(Get-WindowsOptionalFeature -Online -FeatureName '{}').State",
            feature
        );
        ps_capture(&script, 30).map(|s| s.trim().to_ascii_lowercase())
    }

    fn evaluate_feature(feature: &str) -> (ScanRow, bool, bool) {
        match feature_state(feature) {
            Some(s) if s == "enabled" => (
                ScanRow {
                    status: ScanStatus::Ready,
                    detail: "Ready",
                },
                false,
                false,
            ),
            Some(s) if s.contains("pending") => (
                ScanRow {
                    status: ScanStatus::PendingRestart,
                    detail: "Restart pending",
                },
                false,
                true,
            ),
            _ => (
                ScanRow {
                    status: ScanStatus::Disabled,
                    detail: "Disabled",
                },
                true,
                false,
            ),
        }
    }

    fn wsa_installed_now() -> bool {
        if super::wsa_check::is_installed() {
            return true;
        }
        ps_capture(
            "Get-AppxPackage *WindowsSubsystemForAndroid* | Select-Object -ExpandProperty PackageFamilyName",
            10,
        )
        .map(|s| s.contains("WindowsSubsystemForAndroid"))
        .unwrap_or(false)
    }

    fn run_scan_impl<F: FnMut(ScanProgress)>(
        cancel: &AtomicBool,
        mut on_progress: F,
        force_restart: bool,
    ) -> ScanResult {
        let mut p = ScanProgress::initial();
        on_progress(p);
        let mut missing = [false; 4];
        for i in 0..SCAN_ROWS.len() {
            if cancelled(cancel) {
                break;
            }
            p.rows[i].status = ScanStatus::Checking;
            p.rows[i].detail = "Checking...";
            on_progress(p);
            match i {
                0 => p.rows[0] = windows_version_row(),
                1 => {
                    let enabled = bios_virtualization_enabled();
                    p.bios_disabled = !enabled;
                    p.rows[1] = if enabled {
                        ScanRow {
                            status: ScanStatus::Ready,
                            detail: "Ready",
                        }
                    } else {
                        ScanRow {
                            status: ScanStatus::Disabled,
                            detail: "Disabled",
                        }
                    };
                }
                2..=5 => {
                    let fi = i - 2;
                    let (row, miss, pending) = evaluate_feature(FEATURES[fi].0);
                    p.rows[i] = row;
                    if miss {
                        missing[fi] = true;
                        p.missing_features = true;
                    }
                    if pending {
                        p.restart_needed = true;
                    }
                }
                _ => {
                    if wsa_installed_now() {
                        p.rows[6] = ScanRow {
                            status: ScanStatus::Ready,
                            detail: "Found",
                        };
                    } else {
                        p.rows[6] = ScanRow {
                            status: ScanStatus::Warning,
                            detail: "Not Installed",
                        };
                    }
                }
            }
            if cancelled(cancel) {
                break;
            }
            on_progress(p);
        }
        if force_restart {
            p.restart_needed = true;
        }
        p.into_result(missing)
    }

    /// Scan Windows version, BIOS virtualization, required features and WSA.
    pub fn run_scan<F: FnMut(ScanProgress)>(
        cancel: Arc<AtomicBool>,
        on_progress: F,
    ) -> ScanResult {
        run_scan_impl(&cancel, on_progress, false)
    }

    fn enable_feature(name: &str, cancel: &AtomicBool) -> bool {
        if cancelled(cancel) {
            return false;
        }
        let script = format!(
            "Enable-WindowsOptionalFeature -Online -FeatureName '{}' -All -NoRestart -ErrorAction Stop",
            name
        );
        if ps_code(&script, 120) == Some(0) {
            return true;
        }
        if cancelled(cancel) {
            return false;
        }
        let fname = format!("/FeatureName:{}", name);
        let args: Vec<String> = [
            "/online",
            "/Enable-Feature",
            fname.as_str(),
            "/All",
            "/NoRestart",
            "/Quiet",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        matches!(
            run_code("dism", &args, Duration::from_secs(120)),
            Some(0) | Some(3010)
        )
    }

    /// Enable every feature the System Check flagged as disabled, then rescan.
    pub fn enable_features_and_scan<F: FnMut(ScanProgress)>(
        cancel: Arc<AtomicBool>,
        missing: [bool; 4],
        mut on_progress: F,
    ) -> ScanResult {
        let mut p = ScanProgress::initial();
        on_progress(p);
        let mut any_enabled = false;
        for fi in 0..4 {
            if !missing[fi] {
                continue;
            }
            if cancelled(&cancel) {
                break;
            }
            let row_idx = fi + 2;
            p.rows[row_idx].status = ScanStatus::Checking;
            p.rows[row_idx].detail = "Enabling...";
            on_progress(p);
            if enable_feature(FEATURES[fi].0, &cancel) {
                any_enabled = true;
                p.rows[row_idx].status = ScanStatus::PendingRestart;
                p.rows[row_idx].detail = "Enabled (restart pending)";
            } else {
                p.rows[row_idx].status = ScanStatus::Failed;
                p.rows[row_idx].detail = "Failed";
            }
            on_progress(p);
        }
        if cancelled(&cancel) {
            return p.into_result(missing);
        }
        run_scan_impl(&cancel, on_progress, any_enabled)
    }

    /// Execute the Windows shutdown/restart command used by Restart Now.
    pub fn restart_pc() {
        let args: Vec<String> = ["/r", "/t", "1"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let _ = run_code("shutdown", &args, Duration::from_secs(10));
    }
}

// ---------------------------------------------------------------------------
// One-time reopen after restart: HKCU RunOnce value pointing at this exe.
// Shared by the Restart Required dialog and the BIOS virtualization Close.
// ---------------------------------------------------------------------------
mod runonce {
    use std::ffi::c_void;

    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;
    const VALUE_NAME: &str = "WSANextResume";

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            hkey: *mut c_void,
            subkey: *const u16,
            reserved: u32,
            class: *mut u16,
            options: u32,
            sam: u32,
            security: *const c_void,
            result: *mut *mut c_void,
            disposition: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: *mut c_void,
            value: *const u16,
            reserved: u32,
            vtype: u32,
            data: *const u8,
            data_size: u32,
        ) -> i32;
        fn RegDeleteValueW(hkey: *mut c_void, value: *const u16) -> i32;
        fn RegCloseKey(hkey: *mut c_void) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hkcu() -> *mut c_void {
        (0x80000001u32 as i32) as isize as *mut c_void
    }

    fn open_runonce() -> Option<*mut c_void> {
        let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\RunOnce");
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            let mut disp = 0u32;
            if RegCreateKeyExW(
                hkcu(),
                sub.as_ptr(),
                0,
                std::ptr::null_mut(),
                0,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut key,
                &mut disp,
            ) != 0
            {
                return None;
            }
            Some(key)
        }
    }

    /// Write the quoted current executable path to HKCU RunOnce.
    pub fn register() -> bool {
        let Some(exe) = std::env::current_exe().ok() else {
            return false;
        };
        let val = format!("\"{}\"", exe.to_string_lossy());
        let data: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
        let name = wide(VALUE_NAME);
        let Some(key) = open_runonce() else {
            return false;
        };
        let r = unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                (data.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        unsafe {
            RegCloseKey(key);
        }
        r == 0
    }

    /// Clear the RunOnce value after the app resumes / at startup.
    pub fn remove() {
        let name = wide(VALUE_NAME);
        let Some(key) = open_runonce() else {
            return;
        };
        unsafe {
            RegDeleteValueW(key, name.as_ptr());
            RegCloseKey(key);
        }
    }
}

mod wsa_check {
    use std::ffi::c_void;
    use std::path::PathBuf;

    const KEY_READ: u32 = 0x20019;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: *mut c_void,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut *mut c_void,
        ) -> i32;
        fn RegEnumKeyExW(
            hkey: *mut c_void,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut c_void,
        ) -> i32;
        fn RegCloseKey(hkey: *mut c_void) -> i32;
    }

    fn hkcu() -> *mut c_void {
        (0x80000001u32 as i32) as isize as *mut c_void
    }

    fn hklm() -> *mut c_void {
        (0x80000002u32 as i32) as isize as *mut c_void
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn key_exists(root: *mut c_void, path: &str) -> bool {
        let sub = wide(path);
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            if RegOpenKeyExW(root, sub.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return false;
            }
            RegCloseKey(key);
            true
        }
    }

    fn package_prefix_installed(root: *mut c_void, path: &str, prefix: &str) -> bool {
        let sub = wide(path);
        unsafe {
            let mut key: *mut c_void = std::ptr::null_mut();
            if RegOpenKeyExW(root, sub.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return false;
            }
            let mut found = false;
            let mut buf = [0u16; 256];
            let mut idx = 0u32;
            loop {
                let mut len = buf.len() as u32;
                let r = RegEnumKeyExW(
                    key,
                    idx,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                if r != 0 {
                    break;
                }
                if let Ok(name) = String::from_utf16(&buf[..len as usize]) {
                    if name.starts_with(prefix) {
                        found = true;
                        break;
                    }
                }
                idx += 1;
            }
            RegCloseKey(key);
            found
        }
    }

    pub fn is_installed() -> bool {
        // 1) Standard Windows Subsystem for Android Appx package registered
        //    for the current user (or in the machine-wide all-user store).
        if package_prefix_installed(
            hkcu(),
            "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages",
            "MicrosoftCorporationII.WindowsSubsystemForAndroid_",
        ) || package_prefix_installed(
            hklm(),
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Appx\\AppxAllUserStore\\Applications",
            "MicrosoftCorporationII.WindowsSubsystemForAndroid_",
        ) {
            return true;
        }
        // 2) Per-user WindowsApps alias for the WSA package.
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let alias = PathBuf::from(local)
                .join("Microsoft")
                .join("WindowsApps")
                .join("MicrosoftCorporationII.WindowsSubsystemForAndroid_8wekyb3d8bbwe");
            if alias.exists() {
                return true;
            }
        }
        // 3) WSA Next installed by its own setup (uninstall entry / WSA.exe).
        if key_exists(
            hklm(),
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\WSANext",
        ) || key_exists(
            hklm(),
            "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\WSANext",
        ) {
            return true;
        }
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some(pf) = std::env::var_os(var) {
                let base = PathBuf::from(pf).join("WSA Next");
                if base.join("WSA.exe").is_file() || base.join("WSA Next.exe").is_file() {
                    return true;
                }
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// File sync: manifest.json check, missing/updatable file detection, WinHTTP
// downloads, SHA-256 verification, 7z extraction and destination migration.
// ---------------------------------------------------------------------------
mod filesync {
    use super::persist;
    use std::ffi::c_void;
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    pub const MANIFEST_URL: &str =
        "https://raw.githubusercontent.com/WSA-Next/wsa-next-file-host/main/manifest.json";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // -----------------------------------------------------------------------
    // Minimal JSON parser (manifest only; avoids adding a crate dependency).
    // -----------------------------------------------------------------------
    enum Json {
        Null,
        Bool(bool),
        Num(String),
        Str(String),
        Arr(Vec<Json>),
        Obj(Vec<(String, Json)>),
    }

    struct JsonParser<'a> {
        b: &'a [u8],
        i: usize,
    }

    impl<'a> JsonParser<'a> {
        fn new(s: &'a str) -> Self {
            Self {
                b: s.as_bytes(),
                i: 0,
            }
        }
        fn ws(&mut self) {
            while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
                self.i += 1;
            }
        }
        fn value(&mut self) -> Result<Json, String> {
            self.ws();
            let c = *self.b.get(self.i).ok_or_else(|| "unexpected end of JSON".to_string())?;
            match c {
                b'{' => self.object(),
                b'[' => self.array(),
                b'"' => self.string().map(Json::Str),
                b't' => {
                    self.literal("true")?;
                    Ok(Json::Bool(true))
                }
                b'f' => {
                    self.literal("false")?;
                    Ok(Json::Bool(false))
                }
                b'n' => {
                    self.literal("null")?;
                    Ok(Json::Null)
                }
                b'-' | b'0'..=b'9' => self.number(),
                _ => Err(format!("unexpected JSON byte {}", c)),
            }
        }
        fn literal(&mut self, lit: &str) -> Result<(), String> {
            if self.b.get(self.i..self.i + lit.len()).is_some_and(|s| s == lit.as_bytes()) {
                self.i += lit.len();
                Ok(())
            } else {
                Err(format!("expected {}", lit))
            }
        }
        fn string(&mut self) -> Result<String, String> {
            if self.b.get(self.i) != Some(&b'"') {
                return Err("expected string".into());
            }
            self.i += 1;
            let mut out = String::new();
            let mut start = self.i;
            while self.i < self.b.len() {
                let c = self.b[self.i];
                if c == b'"' {
                    if self.i > start {
                        out.push_str(&String::from_utf8_lossy(&self.b[start..self.i]));
                    }
                    self.i += 1;
                    return Ok(out);
                }
                if c == b'\\' {
                    if self.i > start {
                        out.push_str(&String::from_utf8_lossy(&self.b[start..self.i]));
                    }
                    self.i += 1;
                    let e = *self.b.get(self.i).ok_or_else(|| "bad escape".to_string())?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let mut ch = hi;
                            if (0xD800..=0xDBFF).contains(&hi) {
                                if self.b.get(self.i) == Some(&b'\\')
                                    && self.b.get(self.i + 1) == Some(&b'u')
                                {
                                    self.i += 2;
                                    let lo = self.hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&lo) {
                                        ch = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                                    }
                                }
                            }
                            if let Some(c) = char::from_u32(ch as u32) {
                                out.push(c);
                            }
                        }
                        _ => return Err("bad escape".into()),
                    }
                    start = self.i;
                } else if c < 0x20 {
                    return Err("control character in JSON string".into());
                } else {
                    self.i += 1;
                }
            }
            Err("unterminated JSON string".into())
        }
        fn hex4(&mut self) -> Result<u16, String> {
            if self.i + 4 > self.b.len() {
                return Err("short unicode escape".into());
            }
            let s = std::str::from_utf8(&self.b[self.i..self.i + 4])
                .map_err(|_| "bad unicode escape".to_string())?;
            let v = u16::from_str_radix(s, 16).map_err(|_| "bad unicode escape".to_string())?;
            self.i += 4;
            Ok(v)
        }
        fn number(&mut self) -> Result<Json, String> {
            let start = self.i;
            if self.b.get(self.i) == Some(&b'-') {
                self.i += 1;
            }
            while self.i < self.b.len()
                && matches!(
                    self.b[self.i],
                    b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
                )
            {
                self.i += 1;
            }
            let s = std::str::from_utf8(&self.b[start..self.i])
                .map_err(|_| "bad number".to_string())?
                .to_string();
            Ok(Json::Num(s))
        }
        fn array(&mut self) -> Result<Json, String> {
            self.i += 1;
            let mut out = Vec::new();
            loop {
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(out));
                }
                out.push(self.value()?);
                self.ws();
                match self.b.get(self.i) {
                    Some(b',') => self.i += 1,
                    Some(b']') => {
                        self.i += 1;
                        return Ok(Json::Arr(out));
                    }
                    _ => return Err("expected ',' or ']'".into()),
                }
            }
        }
        fn object(&mut self) -> Result<Json, String> {
            self.i += 1;
            let mut out = Vec::new();
            loop {
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(out));
                }
                let key = self.string()?;
                self.ws();
                if self.b.get(self.i) != Some(&b':') {
                    return Err("expected ':'".into());
                }
                self.i += 1;
                let val = self.value()?;
                out.push((key, val));
                self.ws();
                match self.b.get(self.i) {
                    Some(b',') => self.i += 1,
                    Some(b'}') => {
                        self.i += 1;
                        return Ok(Json::Obj(out));
                    }
                    _ => return Err("expected ',' or '}'".into()),
                }
            }
        }
    }

    fn parse_json(s: &str) -> Result<Json, String> {
        let mut p = JsonParser::new(s);
        let v = p.value()?;
        p.ws();
        if p.i != p.b.len() {
            return Err("trailing JSON data".into());
        }
        Ok(v)
    }

    fn jget<'a>(obj: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
        obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn jstr(obj: &[(String, Json)], key: &str) -> Option<String> {
        match jget(obj, key) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        }
    }
    fn ju64(obj: &[(String, Json)], key: &str) -> Option<u64> {
        match jget(obj, key) {
            Some(Json::Num(s)) => s.parse::<u64>().ok(),
            _ => None,
        }
    }

    #[derive(Clone)]
    pub struct ManifestFile {
        pub name: String,
        pub path: String,
        pub url: String,
        pub version: String,
        pub compression: String,
        pub archive_size: u64,
        pub archive_sha256: String,
        pub size: u64,
        pub sha256: String,
    }

    #[derive(Clone)]
    pub struct Manifest {
        pub version: String,
        pub destination_path: String,
        pub files: Vec<ManifestFile>,
    }

    fn parse_manifest(text: &str) -> Result<Manifest, String> {
        let root = parse_json(text)?;
        let Json::Obj(obj) = root else {
            return Err("manifest root is not an object".into());
        };
        let version = jstr(&obj, "version").unwrap_or_default();
        let destination_path =
            jstr(&obj, "destination_path").unwrap_or_else(|| "/".to_string());
        let Some(Json::Arr(arr)) = jget(&obj, "files") else {
            return Err("manifest.files is missing".into());
        };
        let mut files = Vec::with_capacity(arr.len());
        for item in arr {
            let Json::Obj(fo) = item else {
                continue;
            };
            let path = jstr(fo, "path").unwrap_or_default();
            let url = jstr(fo, "url").unwrap_or_default();
            if path.is_empty() || url.is_empty() {
                continue;
            }
            let name = jstr(fo, "name").unwrap_or_else(|| {
                path.rsplit('/').next().unwrap_or(path.as_str()).to_string()
            });
            files.push(ManifestFile {
                name,
                path,
                url,
                version: jstr(fo, "version").unwrap_or_default(),
                compression: jstr(fo, "compression").unwrap_or_else(|| "7z".to_string()),
                archive_size: ju64(fo, "archive_size").unwrap_or(0),
                archive_sha256: jstr(fo, "archive_sha256").unwrap_or_default(),
                size: ju64(fo, "size").unwrap_or(0),
                sha256: jstr(fo, "sha256").unwrap_or_default(),
            });
        }
        if files.is_empty() {
            return Err("manifest contains no files".into());
        }
        Ok(Manifest {
            version,
            destination_path,
            files,
        })
    }

    // -----------------------------------------------------------------------
    // SHA-256 (stdlib only).
    // -----------------------------------------------------------------------
    struct Sha256 {
        state: [u32; 8],
        buf: [u8; 64],
        buf_len: usize,
        total: u64,
    }

    impl Sha256 {
        fn new() -> Self {
            Self {
                state: [
                    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                    0x1f83d9ab, 0x5be0cd19,
                ],
                buf: [0u8; 64],
                buf_len: 0,
                total: 0,
            }
        }
        fn compress(&mut self, block: &[u8; 64]) {
            const K: [u32; 64] = [
                0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
                0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
                0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
                0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
                0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
                0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
                0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
                0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
                0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
                0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
                0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
            ];
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    block[i * 4],
                    block[i * 4 + 1],
                    block[i * 4 + 2],
                    block[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7)
                    ^ w[i - 15].rotate_right(18)
                    ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17)
                    ^ w[i - 2].rotate_right(19)
                    ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = h
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            self.state[0] = self.state[0].wrapping_add(a);
            self.state[1] = self.state[1].wrapping_add(b);
            self.state[2] = self.state[2].wrapping_add(c);
            self.state[3] = self.state[3].wrapping_add(d);
            self.state[4] = self.state[4].wrapping_add(e);
            self.state[5] = self.state[5].wrapping_add(f);
            self.state[6] = self.state[6].wrapping_add(g);
            self.state[7] = self.state[7].wrapping_add(h);
        }
        fn update(&mut self, mut data: &[u8]) {
            self.total = self.total.wrapping_add(data.len() as u64);
            if self.buf_len > 0 {
                let take = (64 - self.buf_len).min(data.len());
                self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
                self.buf_len += take;
                data = &data[take..];
                if self.buf_len == 64 {
                    let block = self.buf;
                    self.compress(&block);
                    self.buf_len = 0;
                }
            }
            while data.len() >= 64 {
                let mut block = [0u8; 64];
                block.copy_from_slice(&data[..64]);
                self.compress(&block);
                data = &data[64..];
            }
            if !data.is_empty() {
                self.buf[..data.len()].copy_from_slice(data);
                self.buf_len = data.len();
            }
        }
        fn finalize(mut self) -> [u8; 32] {
            let bit_len = self.total.wrapping_mul(8);
            let mut tail = [0u8; 128];
            tail[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            tail[self.buf_len] = 0x80;
            let tail_len = if self.buf_len < 56 { 64 } else { 128 };
            tail[tail_len - 8..tail_len].copy_from_slice(&bit_len.to_be_bytes());
            for b in 0..(tail_len / 64) {
                let mut block = [0u8; 64];
                block.copy_from_slice(&tail[b * 64..(b + 1) * 64]);
                self.compress(&block);
            }
            let mut out = [0u8; 32];
            for i in 0..8 {
                out[i * 4..i * 4 + 4].copy_from_slice(&self.state[i].to_be_bytes());
            }
            out
        }
    }

    fn hex(bytes: &[u8]) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(DIGITS[(b >> 4) as usize] as char);
            out.push(DIGITS[(b & 0x0f) as usize] as char);
        }
        out
    }

    fn sha256_file(path: &Path) -> Result<(u64, String), String> {
        let mut f = File::open(path).map_err(|e| format!("open {}: {}", path.display(), e))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 128 * 1024];
        let mut total = 0u64;
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("read: {}", e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64;
        }
        Ok((total, hex(&hasher.finalize())))
    }

    // -----------------------------------------------------------------------
    // WinHTTP (raw FFI; no crates).
    // -----------------------------------------------------------------------
    mod http {
        use super::*;
        use std::ptr;

        const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
        // WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER
        const WINHTTP_QUERY_STATUS_CODE_NUMBER: u32 = 19 | 0x2000_0000;

        #[link(name = "winhttp")]
        extern "system" {
            fn WinHttpOpen(
                agent: *const u16,
                access_type: u32,
                proxy: *const u16,
                bypass: *const u16,
                flags: u32,
            ) -> *mut c_void;
            fn WinHttpConnect(
                session: *mut c_void,
                host: *const u16,
                port: u16,
                reserved: u32,
            ) -> *mut c_void;
            fn WinHttpOpenRequest(
                connect: *mut c_void,
                verb: *const u16,
                object: *const u16,
                version: *const u16,
                referrer: *const u16,
                accept_types: *const *const u16,
                flags: u32,
            ) -> *mut c_void;
            fn WinHttpSendRequest(
                request: *mut c_void,
                headers: *const u16,
                headers_len: u32,
                optional: *mut c_void,
                optional_len: u32,
                total_len: u32,
                context: usize,
            ) -> i32;
            fn WinHttpReceiveResponse(request: *mut c_void, reserved: *mut c_void) -> i32;
            fn WinHttpQueryHeaders(
                request: *mut c_void,
                info_level: u32,
                name: *const u16,
                buffer: *mut c_void,
                buffer_len: *mut u32,
                index: *mut u32,
            ) -> i32;
            fn WinHttpQueryDataAvailable(request: *mut c_void, bytes: *mut u32) -> i32;
            fn WinHttpReadData(
                request: *mut c_void,
                buffer: *mut c_void,
                bytes_to_read: u32,
                bytes_read: *mut u32,
            ) -> i32;
            fn WinHttpSetTimeouts(
                session: *mut c_void,
                resolve: i32,
                connect: i32,
                send: i32,
                receive: i32,
            ) -> i32;
            fn WinHttpCloseHandle(handle: *mut c_void) -> i32;
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetLastError() -> u32;
        }

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        struct Handle(*mut c_void);
        impl Drop for Handle {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        WinHttpCloseHandle(self.0);
                    }
                }
            }
        }

        fn parse_url(url: &str) -> Result<(String, u16, String, bool), String> {
            let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
                (true, r)
            } else if let Some(r) = url.strip_prefix("http://") {
                (false, r)
            } else {
                return Err("unsupported URL scheme".into());
            };
            let (authority, path) = match rest.find('/') {
                Some(i) => (&rest[..i], &rest[i..]),
                None => (rest, "/"),
            };
            let authority = authority.rsplit('@').next().unwrap_or(authority);
            if authority.is_empty() {
                return Err("URL host is empty".into());
            }
            if authority.starts_with('[') {
                return Err("IPv6 URL host unsupported".into());
            }
            let (host, port) = if let Some(i) = authority.rfind(':') {
                let p = authority[i + 1..]
                    .parse::<u16>()
                    .map_err(|_| "bad URL port".to_string())?;
                (authority[..i].to_string(), p)
            } else {
                (authority.to_string(), if secure { 443 } else { 80 })
            };
            if host.is_empty() {
                return Err("URL host is empty".into());
            }
            Ok((host, port, path.to_string(), secure))
        }

        pub fn get_stream<F>(
            url: &str,
            cancel: &AtomicBool,
            max_bytes: Option<u64>,
            mut on_chunk: F,
        ) -> Result<u64, String>
        where
            F: FnMut(&[u8]) -> Result<(), String>,
        {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let (host, port, path, secure) = parse_url(url)?;
            let agent = wide("WSA-Next/1.2");
            let session = Handle(unsafe {
                WinHttpOpen(agent.as_ptr(), 0, ptr::null(), ptr::null(), 0)
            });
            if session.0.is_null() {
                return Err(format!("WinHttpOpen failed ({})", unsafe { GetLastError() }));
            }
            unsafe {
                WinHttpSetTimeouts(session.0, 8000, 8000, 15000, 30000);
            }
            let host_w = wide(&host);
            let connect = Handle(unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) });
            if connect.0.is_null() {
                return Err(format!("WinHttpConnect failed ({})", unsafe {
                    GetLastError()
                }));
            }
            let verb = wide("GET");
            let path_w = wide(&path);
            let request = Handle(unsafe {
                WinHttpOpenRequest(
                    connect.0,
                    verb.as_ptr(),
                    path_w.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    if secure { WINHTTP_FLAG_SECURE } else { 0 },
                )
            });
            if request.0.is_null() {
                return Err(format!("WinHttpOpenRequest failed ({})", unsafe {
                    GetLastError()
                }));
            }
            let headers = wide(
                "User-Agent: WSA-Next/1.2\r\nAccept: application/octet-stream, application/json, */*\r\n",
            );
            let sent = unsafe {
                WinHttpSendRequest(
                    request.0,
                    headers.as_ptr(),
                    (headers.len().saturating_sub(1)) as u32,
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )
            };
            if sent == 0 {
                return Err(format!("WinHttpSendRequest failed ({})", unsafe {
                    GetLastError()
                }));
            }
            if unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) } == 0 {
                return Err(format!("WinHttpReceiveResponse failed ({})", unsafe {
                    GetLastError()
                }));
            }
            let mut status = 0u32;
            let mut status_len = std::mem::size_of::<u32>() as u32;
            let qok = unsafe {
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_STATUS_CODE_NUMBER,
                    ptr::null(),
                    &mut status as *mut u32 as *mut c_void,
                    &mut status_len,
                    ptr::null_mut(),
                )
            };
            if qok == 0 {
                return Err(format!("WinHttpQueryHeaders failed ({})", unsafe {
                    GetLastError()
                }));
            }
            if !(200..300).contains(&status) {
                return Err(format!("HTTP {}", status));
            }
            let mut total = 0u64;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                let mut avail = 0u32;
                if unsafe { WinHttpQueryDataAvailable(request.0, &mut avail) } == 0 {
                    return Err(format!("WinHttpQueryDataAvailable failed ({})", unsafe {
                        GetLastError()
                    }));
                }
                if avail == 0 {
                    break;
                }
                let want = avail.min(buf.len() as u32);
                let mut got = 0u32;
                if unsafe {
                    WinHttpReadData(
                        request.0,
                        buf.as_mut_ptr() as *mut c_void,
                        want,
                        &mut got,
                    )
                } == 0
                {
                    return Err(format!("WinHttpReadData failed ({})", unsafe {
                        GetLastError()
                    }));
                }
                if got == 0 {
                    break;
                }
                total += got as u64;
                if let Some(max) = max_bytes {
                    if total > max {
                        return Err("response is unexpectedly large".into());
                    }
                }
                on_chunk(&buf[..got as usize])?;
            }
            Ok(total)
        }

        pub fn fetch_bytes(
            url: &str,
            max_bytes: Option<u64>,
            cancel: &AtomicBool,
        ) -> Result<Vec<u8>, String> {
            let mut out = Vec::new();
            get_stream(url, cancel, max_bytes, |chunk| {
                out.extend_from_slice(chunk);
                Ok(())
            })?;
            Ok(out)
        }
    }

    // -----------------------------------------------------------------------
    // Local paths, cache and 7-Zip extraction.
    // -----------------------------------------------------------------------
    fn exe_dir() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn resolve_destination(dest: &str) -> PathBuf {
        let mut out = exe_dir();
        let Some(rest) = dest.strip_prefix('/') else {
            return out;
        };
        for seg in rest.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                continue;
            }
            if seg.contains('\\') || seg.contains(':') || seg.contains('\0') {
                continue;
            }
            out.push(seg);
        }
        out
    }

    fn safe_relative(path: &str) -> Option<PathBuf> {
        let mut out = PathBuf::new();
        let mut any = false;
        for seg in path.split('/') {
            if seg.is_empty() {
                continue;
            }
            if seg == "." || seg == ".." {
                return None;
            }
            if seg.contains('\\') || seg.contains(':') || seg.contains('\0') {
                return None;
            }
            out.push(seg);
            any = true;
        }
        if any {
            Some(out)
        } else {
            None
        }
    }

    fn manifest_cache_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(exe_dir);
        base.join("WSA Next").join("cache").join("manifest.json")
    }

    fn save_manifest_cache(text: &str) {
        let path = manifest_cache_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, text.as_bytes()).is_ok() {
            let _ = fs::remove_file(&path);
            if fs::rename(&tmp, &path).is_err() {
                let _ = fs::write(&path, text.as_bytes());
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    fn load_manifest_cache() -> Option<Manifest> {
        let bytes = fs::read(manifest_cache_path()).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        parse_manifest(&text).ok()
    }

    fn find_7z_exe() -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        let exe = exe_dir();
        candidates.push(exe.join("assets").join("7z.exe"));
        candidates.push(exe.join("7z.exe"));
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("assets").join("7z.exe"));
            candidates.push(cwd.join("7z.exe"));
            if let Some(parent) = cwd.parent() {
                candidates.push(parent.join("assets").join("7z.exe"));
            }
        }
        if let Some(root) = option_env!("CARGO_MANIFEST_DIR") {
            candidates.push(Path::new(root).join("assets").join("7z.exe"));
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                candidates.push(PathBuf::from(pf).join("7-Zip").join("7z.exe"));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    fn extract_archive(seven: &Path, archive: &Path, out_dir: &Path) -> Result<(), String> {
        if out_dir.exists() {
            let _ = fs::remove_dir_all(out_dir);
        }
        fs::create_dir_all(out_dir).map_err(|e| format!("create extract dir: {}", e))?;
        let status = Command::new(seven)
            .arg("x")
            .arg(archive)
            .arg(format!("-o{}", out_dir.display()))
            .arg("-aoa")
            .arg("-y")
            .arg("-bso0")
            .arg("-bsp0")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("launch 7z: {}", e))?;
        if !status.success() {
            return Err(format!("7z failed ({})", status.code().unwrap_or(-1)));
        }
        Ok(())
    }

    fn find_extracted(dir: &Path, expected: &str) -> Option<PathBuf> {
        let direct = dir.join(expected);
        if direct.is_file() {
            return Some(direct);
        }
        let mut stack = vec![dir.to_path_buf()];
        let mut first: Option<PathBuf> = None;
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.is_file() {
                    if p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n == expected)
                    {
                        return Some(p);
                    }
                    if first.is_none() {
                        first = Some(p);
                    }
                }
            }
        }
        first
    }

    // -----------------------------------------------------------------------
    // UI-facing state and background workers.
    // -----------------------------------------------------------------------
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Phase {
        Idle,
        Checking,
        Ready,
        Syncing,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum EntryStatus {
        Installed,
        Missing,
        Update,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum ViewMode {
        Install,
        Update,
    }

    #[derive(Clone)]
    pub struct Entry {
        pub display_path: String,
        pub manifest: ManifestFile,
        pub status: EntryStatus,
        pub local_path: PathBuf,
    }

    #[derive(Clone, Default)]
    pub struct RowProgress {
        pub active: bool,
        pub label: String,
        pub fraction: f32,
        pub error: Option<String>,
    }

    #[derive(Default)]
    pub struct UiAction {
        pub start_all: bool,
        pub start_single: Option<usize>,
        pub recheck: bool,
        pub scroll_delta: f32,
        pub list_max: Option<f32>,
    }

    enum RowState {
        Active {
            label: String,
            fraction: f32,
            overall: f32,
        },
        Done {
            status: EntryStatus,
            overall: f32,
        },
        Failed {
            message: String,
        },
    }

    struct CheckResult {
        online: bool,
        manifest: Option<Manifest>,
        destination_root: PathBuf,
        entries: Vec<Entry>,
        error: Option<String>,
        copied_previous: usize,
    }

    enum Event {
        CheckDone(CheckResult),
        Row { index: usize, update: RowState },
        SyncDone { failed: usize, cancelled: bool },
    }

    struct SyncTarget {
        index: usize,
        file: ManifestFile,
        local_path: PathBuf,
    }

    pub struct State {
        pub phase: Phase,
        pub online: Option<bool>,
        pub manifest: Option<Manifest>,
        pub destination_root: Option<PathBuf>,
        pub entries: Vec<Entry>,
        pub row_progress: Vec<RowProgress>,
        pub installed_count: usize,
        pub missing_count: usize,
        pub update_count: usize,
        pub overall_progress: f32,
        pub list_scroll: f32,
        pub list_max_scroll: f32,
        pub error: Option<String>,
        pub last_error: Option<String>,
        pub copied_previous: usize,
        pub last_check: Option<Instant>,
        pub check_auto: bool,
        pending_auto_sync: bool,
        pub auto_update: bool,
        pub wsa_installed: bool,
        rx: Option<Receiver<Event>>,
        cancel_flag: Option<Arc<AtomicBool>>,
    }

    impl State {
        pub fn new() -> Self {
            Self {
                phase: Phase::Idle,
                online: None,
                manifest: None,
                destination_root: None,
                entries: Vec::new(),
                row_progress: Vec::new(),
                installed_count: 0,
                missing_count: 0,
                update_count: 0,
                overall_progress: 0.0,
                list_scroll: 0.0,
                list_max_scroll: 0.0,
                error: None,
                last_error: None,
                copied_previous: 0,
                last_check: None,
                check_auto: false,
                pending_auto_sync: false,
                auto_update: false,
                wsa_installed: false,
                rx: None,
                cancel_flag: None,
            }
        }

        fn cancel_worker(&mut self) {
            if let Some(c) = self.cancel_flag.take() {
                c.store(true, Ordering::Relaxed);
            }
            self.rx = None;
        }

        pub fn reset(&mut self) {
            self.cancel_worker();
            *self = Self::new();
        }

        fn recount(&mut self) {
            self.installed_count = self
                .entries
                .iter()
                .filter(|e| e.status == EntryStatus::Installed)
                .count();
            self.missing_count = self
                .entries
                .iter()
                .filter(|e| e.status == EntryStatus::Missing)
                .count();
            self.update_count = self
                .entries
                .iter()
                .filter(|e| e.status == EntryStatus::Update)
                .count();
        }

        pub fn start_check(&mut self, auto: bool) {
            self.cancel_worker();
            self.phase = Phase::Checking;
            self.online = None;
            self.manifest = None;
            self.destination_root = None;
            self.entries.clear();
            self.row_progress.clear();
            self.installed_count = 0;
            self.missing_count = 0;
            self.update_count = 0;
            self.overall_progress = 0.0;
            self.list_scroll = 0.0;
            self.list_max_scroll = 0.0;
            self.error = None;
            self.last_error = None;
            self.copied_previous = 0;
            self.check_auto = auto;
            self.pending_auto_sync = false;
            let cancel = Arc::new(AtomicBool::new(false));
            self.cancel_flag = Some(cancel.clone());
            let (tx, rx) = mpsc::channel();
            self.rx = Some(rx);
            thread::spawn(move || {
                let res = run_check(&cancel);
                let _ = tx.send(Event::CheckDone(res));
            });
        }

        pub fn start_sync(&mut self, only: Option<usize>, auto_updates_only: bool) -> bool {
            if self.phase != Phase::Ready || self.online == Some(false) {
                return false;
            }
            if self.manifest.is_none() || self.destination_root.is_none() {
                return false;
            }
            let mut targets: Vec<SyncTarget> = Vec::new();
            let mut indices: Vec<usize> = Vec::new();
            match only {
                Some(i) => {
                    if let Some(e) = self.entries.get(i) {
                        if e.status != EntryStatus::Installed {
                            targets.push(SyncTarget {
                                index: i,
                                file: e.manifest.clone(),
                                local_path: e.local_path.clone(),
                            });
                            indices.push(i);
                        }
                    }
                }
                None => {
                    for (i, e) in self.entries.iter().enumerate() {
                        if e.status == EntryStatus::Installed {
                            continue;
                        }
                        if auto_updates_only && e.status != EntryStatus::Update {
                            continue;
                        }
                        targets.push(SyncTarget {
                            index: i,
                            file: e.manifest.clone(),
                            local_path: e.local_path.clone(),
                        });
                        indices.push(i);
                    }
                }
            }
            if targets.is_empty() {
                return false;
            }
            self.cancel_worker();
            self.phase = Phase::Syncing;
            self.overall_progress = 0.0;
            self.last_error = None;
            if self.row_progress.len() != self.entries.len() {
                self.row_progress = vec![RowProgress::default(); self.entries.len()];
            }
            for i in &indices {
                if let Some(rp) = self.row_progress.get_mut(*i) {
                    rp.active = true;
                    rp.label = "Queued".to_string();
                    rp.fraction = 0.0;
                    rp.error = None;
                }
            }
            let cancel = Arc::new(AtomicBool::new(false));
            self.cancel_flag = Some(cancel.clone());
            let (tx, rx) = mpsc::channel();
            self.rx = Some(rx);
            thread::spawn(move || {
                let (failed, cancelled) = run_sync(targets, &cancel, &tx);
                let _ = tx.send(Event::SyncDone { failed, cancelled });
            });
            true
        }

        pub fn tick(&mut self, ctx: &egui::Context) {
            if let Some(rx) = self.rx.take() {
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(Event::CheckDone(res)) => {
                            self.phase = Phase::Ready;
                            self.online = Some(res.online);
                            self.manifest = res.manifest;
                            self.destination_root = Some(res.destination_root);
                            self.entries = res.entries;
                            self.row_progress =
                                vec![RowProgress::default(); self.entries.len()];
                            self.recount();
                            self.error = res.error;
                            self.last_error = None;
                            self.copied_previous = res.copied_previous;
                            self.overall_progress = 0.0;
                            self.list_scroll = 0.0;
                            self.list_max_scroll = 0.0;
                            self.last_check = Some(Instant::now());
                            self.pending_auto_sync =
                                self.check_auto && self.update_count > 0;
                        }
                        Ok(Event::Row { index, update }) => match update {
                            RowState::Active {
                                label,
                                fraction,
                                overall,
                            } => {
                                if let Some(rp) = self.row_progress.get_mut(index) {
                                    rp.active = true;
                                    rp.label = label;
                                    rp.fraction = fraction.clamp(0.0, 1.0);
                                    rp.error = None;
                                }
                                self.overall_progress = overall.clamp(0.0, 1.0);
                            }
                            RowState::Done { status, overall } => {
                                if let Some(e) = self.entries.get_mut(index) {
                                    e.status = status;
                                }
                                if let Some(rp) = self.row_progress.get_mut(index) {
                                    *rp = RowProgress::default();
                                }
                                self.overall_progress = overall.clamp(0.0, 1.0);
                                self.recount();
                            }
                            RowState::Failed { message } => {
                                if let Some(rp) = self.row_progress.get_mut(index) {
                                    rp.active = false;
                                    rp.label.clear();
                                    rp.fraction = 0.0;
                                    rp.error = Some(message.clone());
                                }
                                self.last_error = Some(message);
                            }
                        },
                        Ok(Event::SyncDone { failed, cancelled }) => {
                            self.phase = Phase::Ready;
                            for rp in &mut self.row_progress {
                                if rp.active {
                                    rp.active = false;
                                    rp.label.clear();
                                    rp.fraction = 0.0;
                                }
                            }
                            if cancelled {
                                self.overall_progress = 0.0;
                            } else if failed == 0 {
                                self.overall_progress = 1.0;
                            }
                            if failed > 0 {
                                self.last_error =
                                    Some(format!("{} file(s) failed", failed));
                            }
                            self.recount();
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            if matches!(self.phase, Phase::Checking | Phase::Syncing) {
                                self.phase = Phase::Ready;
                            }
                            break;
                        }
                    }
                }
                if !disconnected {
                    self.rx = Some(rx);
                }
            }
            if self.pending_auto_sync && self.auto_update {
                self.pending_auto_sync = false;
                let _ = self.start_sync(None, true);
            }
            if self.auto_update
                && self.wsa_installed
                && !matches!(self.phase, Phase::Checking | Phase::Syncing)
            {
                let due = self
                    .last_check
                    .map_or(true, |t| t.elapsed() >= Duration::from_secs(600));
                if due {
                    self.start_check(true);
                }
            }
            if matches!(self.phase, Phase::Checking | Phase::Syncing) {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
    }

    fn run_check(cancel: &AtomicBool) -> CheckResult {
        let fetched = http::fetch_bytes(MANIFEST_URL, Some(4 * 1024 * 1024), cancel);
        let mut online = false;
        let mut manifest: Option<Manifest> = None;
        let mut error: Option<String> = None;
        match fetched {
            Ok(bytes) => {
                online = true;
                let text = String::from_utf8_lossy(&bytes).to_string();
                match parse_manifest(&text) {
                    Ok(m) => {
                        save_manifest_cache(&text);
                        manifest = Some(m);
                    }
                    Err(e) => {
                        error = Some(format!("Invalid manifest: {}", e));
                        manifest = load_manifest_cache();
                    }
                }
            }
            Err(e) => {
                if e == "cancelled" {
                    return cancelled_result();
                }
                manifest = load_manifest_cache();
                if manifest.is_none() {
                    error = Some(format!("File host unreachable: {}", e));
                }
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return cancelled_result();
        }
        let Some(mf) = manifest else {
            return CheckResult {
                online,
                manifest: None,
                destination_root: exe_dir(),
                entries: Vec::new(),
                error: error.or_else(|| Some("No manifest available".to_string())),
                copied_previous: 0,
            };
        };
        let dest_root = resolve_destination(&mf.destination_path);
        let cur_str = dest_root.to_string_lossy().to_string();
        let normalize = |p: &str| -> String {
            p.trim()
                .trim_end_matches(['\\', '/'])
                .to_ascii_lowercase()
        };
        let prev = persist::load_previous_destination();
        let same = prev
            .as_ref()
            .is_some_and(|p| normalize(p) == normalize(&cur_str));
        let mut copied_previous = 0usize;
        if let Some(prev_path) = prev.as_ref().filter(|_| !same) {
            let prev_root = PathBuf::from(prev_path);
            if prev_root.is_dir() {
                for f in &mf.files {
                    if cancel.load(Ordering::Relaxed) {
                        return cancelled_result();
                    }
                    let Some(rel) = safe_relative(&f.path) else {
                        continue;
                    };
                    let dst = dest_root.join(&rel);
                    if dst.exists() {
                        continue;
                    }
                    let src = prev_root.join(&rel);
                    if !src.is_file() {
                        continue;
                    }
                    if let Some(parent) = dst.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if fs::copy(&src, &dst).is_ok() {
                        copied_previous += 1;
                    }
                }
            }
        }
        if !same || prev.is_none() {
            persist::save_previous_destination(&cur_str);
        }
        let mut entries = Vec::with_capacity(mf.files.len());
        for f in &mf.files {
            if cancel.load(Ordering::Relaxed) {
                return cancelled_result();
            }
            let Some(rel) = safe_relative(&f.path) else {
                continue;
            };
            let local_path = dest_root.join(&rel);
            let status = match fs::metadata(&local_path) {
                Ok(meta) if meta.is_file() => {
                    if meta.len() == f.size {
                        match sha256_file(&local_path) {
                            Ok((_, h)) if h.eq_ignore_ascii_case(&f.sha256) => {
                                EntryStatus::Installed
                            }
                            _ => EntryStatus::Update,
                        }
                    } else {
                        EntryStatus::Update
                    }
                }
                _ => EntryStatus::Missing,
            };
            entries.push(Entry {
                display_path: f.path.clone(),
                manifest: f.clone(),
                status,
                local_path,
            });
        }
        if cancel.load(Ordering::Relaxed) {
            return cancelled_result();
        }
        CheckResult {
            online,
            manifest: Some(mf),
            destination_root: dest_root,
            entries,
            error,
            copied_previous,
        }
    }

    fn cancelled_result() -> CheckResult {
        CheckResult {
            online: false,
            manifest: None,
            destination_root: exe_dir(),
            entries: Vec::new(),
            error: None,
            copied_previous: 0,
        }
    }

    fn emit_row(
        tx: &Sender<Event>,
        index: usize,
        label: &str,
        fraction: f32,
        overall: f32,
    ) {
        let _ = tx.send(Event::Row {
            index,
            update: RowState::Active {
                label: label.to_string(),
                fraction: fraction.clamp(0.0, 1.0),
                overall: overall.clamp(0.0, 1.0),
            },
        });
    }

    fn run_sync(
        targets: Vec<SyncTarget>,
        cancel: &AtomicBool,
        tx: &Sender<Event>,
    ) -> (usize, bool) {
        let count = targets.len() as f32;
        let mut failed = 0usize;
        let mut cancelled = false;
        let tmp_root = std::env::temp_dir().join("wsa-next-sync");
        let _ = fs::create_dir_all(&tmp_root);
        let seven = find_7z_exe();
        for (pos, target) in targets.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            let base_overall = pos as f32 / count.max(1.0);
            match sync_one(
                target,
                &tmp_root,
                seven.as_deref(),
                cancel,
                tx,
                base_overall,
                count,
            ) {
                Ok(()) => {
                    let overall = (pos as f32 + 1.0) / count.max(1.0);
                    let _ = tx.send(Event::Row {
                        index: target.index,
                        update: RowState::Done {
                            status: EntryStatus::Installed,
                            overall,
                        },
                    });
                }
                Err(e) => {
                    if e == "cancelled" {
                        cancelled = true;
                        break;
                    }
                    failed += 1;
                    let _ = tx.send(Event::Row {
                        index: target.index,
                        update: RowState::Failed { message: e },
                    });
                }
            }
        }
        let _ = fs::remove_dir_all(&tmp_root);
        (failed, cancelled)
    }

    fn sync_one(
        target: &SyncTarget,
        tmp_root: &Path,
        seven: Option<&Path>,
        cancel: &AtomicBool,
        tx: &Sender<Event>,
        base_overall: f32,
        count: f32,
    ) -> Result<(), String> {
        let mf = &target.file;
        let idx = target.index;
        let archive = tmp_root.join(format!("archive-{}.part", idx));
        let extract_dir = tmp_root.join(format!("extract-{}", idx));
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&extract_dir);
        emit_row(tx, idx, "Downloading 0%", 0.0, base_overall);
        let mut file = File::create(&archive).map_err(|e| format!("create temp: {}", e))?;
        let expected = mf.archive_size;
        let max_download = expected
            .saturating_mul(2)
            .saturating_add(4 * 1024 * 1024);
        let mut done = 0u64;
        let mut last_emit = Instant::now();
        let res = http::get_stream(&mf.url, cancel, Some(max_download), |chunk| {
            file.write_all(chunk)
                .map_err(|e| format!("write temp: {}", e))?;
            done += chunk.len() as u64;
            if last_emit.elapsed() >= Duration::from_millis(120) {
                last_emit = Instant::now();
                let frac = if expected > 0 {
                    (done as f32 / expected as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let label = format!("Downloading {}%", (frac * 100.0).round() as i32);
                let overall = base_overall + frac / count.max(1.0);
                emit_row(tx, idx, &label, frac, overall);
            }
            Ok(())
        });
        drop(file);
        res?;
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        if expected > 0 && done != expected {
            return Err(format!("Archive size mismatch ({} / {})", done, expected));
        }
        if !mf.archive_sha256.is_empty() {
            emit_row(
                tx,
                idx,
                "Verifying archive...",
                1.0,
                base_overall + 0.9 / count.max(1.0),
            );
            let (_, hash) = sha256_file(&archive)?;
            if !hash.eq_ignore_ascii_case(&mf.archive_sha256) {
                return Err("Archive SHA-256 mismatch".into());
            }
        }
        let Some(seven) = seven else {
            return Err("7z.exe not found".into());
        };
        emit_row(tx, idx, "Extracting...", 0.0, base_overall);
        extract_archive(seven, &archive, &extract_dir)?;
        let Some(extracted) = find_extracted(&extract_dir, &mf.name) else {
            return Err("Archive contained no file".into());
        };
        emit_row(tx, idx, "Verifying file...", 0.0, base_overall);
        let meta = fs::metadata(&extracted).map_err(|e| format!("extracted file: {}", e))?;
        if meta.len() != mf.size {
            return Err(format!(
                "Extracted size mismatch ({} / {})",
                meta.len(),
                mf.size
            ));
        }
        if !mf.sha256.is_empty() {
            let (_, hash) = sha256_file(&extracted)?;
            if !hash.eq_ignore_ascii_case(&mf.sha256) {
                return Err("Extracted SHA-256 mismatch".into());
            }
        }
        emit_row(
            tx,
            idx,
            "Installing...",
            0.0,
            base_overall + 0.95 / count.max(1.0),
        );
        let Some(parent) = target.local_path.parent() else {
            return Err("Invalid destination path".into());
        };
        fs::create_dir_all(parent).map_err(|e| format!("create destination: {}", e))?;
        let leaf = target
            .local_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let tmp_dst = parent.join(format!(".{}.wsa-next.tmp", leaf));
        if tmp_dst.exists() {
            let _ = fs::remove_file(&tmp_dst);
        }
        fs::copy(&extracted, &tmp_dst)
            .map_err(|e| format!("copy to destination: {}", e))?;
        if target.local_path.exists() {
            fs::remove_file(&target.local_path)
                .map_err(|e| format!("replace destination: {}", e))?;
        }
        if fs::rename(&tmp_dst, &target.local_path).is_err() {
            fs::copy(&tmp_dst, &target.local_path)
                .map_err(|e| format!("install destination: {}", e))?;
            let _ = fs::remove_file(&tmp_dst);
        }
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_dir_all(&extract_dir);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Single instance — a second launch focuses the already-open window instead
// of creating another one. Checked BEFORE elevation so a second click never
// even shows the UAC prompt while the app is already running.
// ---------------------------------------------------------------------------
mod single {
    use std::ffi::c_void;

    const MUTEX_NAME: &str = "Local\\WSA-Next-SingleInstance";
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const SW_RESTORE: i32 = 9;
    const SW_SHOW: i32 = 5;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *const c_void, owner: i32, name: *const u16) -> *mut c_void;
        fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn GetLastError() -> u32;
        fn GetCurrentThreadId() -> u32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> *mut c_void;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn BringWindowToTop(hwnd: *mut c_void) -> i32;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn AttachThreadInput(attach: u32, attach_to: u32, on: i32) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn find_window() -> *mut c_void {
        let title = wide(crate::APP_NAME);
        unsafe {
            let h = FindWindowW(std::ptr::null(), title.as_ptr());
            if h.is_null() || IsWindowVisible(h) == 0 {
                std::ptr::null_mut()
            } else {
                h
            }
        }
    }

    fn focus(hwnd: *mut c_void) {
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            let cur = GetCurrentThreadId();
            let fg = GetForegroundWindow();
            let fg_tid = if fg.is_null() {
                0
            } else {
                GetWindowThreadProcessId(fg, std::ptr::null_mut())
            };
            let tgt_tid = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
            let a_fg = fg_tid != 0 && fg_tid != cur && AttachThreadInput(cur, fg_tid, 1) != 0;
            let a_tgt = tgt_tid != 0 && tgt_tid != cur && AttachThreadInput(cur, tgt_tid, 1) != 0;
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            if a_tgt {
                AttachThreadInput(cur, tgt_tid, 0);
            }
            if a_fg {
                AttachThreadInput(cur, fg_tid, 0);
            }
        }
    }

    /// Called first in `main()`: if a running instance's window exists (or is
    /// still coming up), focus it and let `main()` exit before elevation.
    pub fn focus_existing() -> bool {
        let mut hwnd = find_window();
        if hwnd.is_null() {
            // No window yet: only wait if another instance already holds the
            // single-instance mutex (it may be finishing startup / UAC).
            let name = wide(MUTEX_NAME);
            let probe = unsafe { OpenMutexW(SYNCHRONIZE, 0, name.as_ptr()) };
            if probe.is_null() {
                return false;
            }
            unsafe {
                CloseHandle(probe);
            }
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(25));
                hwnd = find_window();
                if !hwnd.is_null() {
                    break;
                }
            }
        }
        if hwnd.is_null() {
            return false;
        }
        focus(hwnd);
        true
    }

    /// Called after elevation: the first instance keeps the per-session mutex
    /// open for its whole lifetime. Any later instance waits for the window,
    /// focuses it and returns false so `main()` exits without a second window.
    pub fn acquire_or_focus() -> bool {
        let name = wide(MUTEX_NAME);
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
        // On success the handle stays open (never closed) until process exit.
        if !exists {
            return true;
        }
        let mut hwnd = find_window();
        for _ in 0..120 {
            if !hwnd.is_null() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            hwnd = find_window();
        }
        if !hwnd.is_null() {
            focus(hwnd);
        }
        if !h.is_null() {
            unsafe {
                CloseHandle(h);
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Privilege elevation — relaunch through the UAC admin prompt when needed.
// ---------------------------------------------------------------------------
mod elevate {
    use std::ffi::c_void;

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: u32,
            info: *mut c_void,
            len: u32,
            ret_len: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> *mut c_void;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn is_elevated() -> bool {
        unsafe {
            let mut token: *mut c_void = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), 0x0008, &mut token) == 0 {
                return false;
            }
            let mut elevated: u32 = 0;
            let mut ret: u32 = 0;
            let ok = GetTokenInformation(
                token,
                20, // TokenElevation
                &mut elevated as *mut u32 as *mut c_void,
                4,
                &mut ret,
            );
            CloseHandle(token);
            ok != 0 && elevated != 0
        }
    }

    /// Normal launch / double-click / terminal start: if not elevated, ask
    /// Windows for the UAC admin prompt via ShellExecuteW "runas" and exit
    /// this unelevated instance so only the elevated copy stays open.
    pub fn ensure_admin() {
        if is_elevated() {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let params = std::env::args_os()
            .skip(1)
            .map(|a| format!("\"{}\"", a.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ");
        let op = wide("runas");
        let file = wide(&exe.to_string_lossy());
        let par = wide(&params);
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                par.as_ptr(),
                std::ptr::null(),
                1,
            )
        };
        if r as isize > 32 {
            std::process::exit(0);
        }
    }
}

/// Preview PNG stored next to a clip (`clip.png`); applied directly when
/// "Wallpaper as Picture" is enabled instead of decoding the video.
fn picture_for(video: &Path) -> Option<PathBuf> {
    let p = video.with_extension("png");
    p.is_file().then_some(p)
}

/// Loads a wallpaper clip BEFORE the window is created. Only spawns the
/// video decoder when the saved settings will actually show video (live
/// video mode, or picture mode with no preview PNG); picture mode and
/// manual backdrop themes open instantly with no decoder running.
fn preload_live_wallpaper(saved: &Persisted) -> (LiveWallpaper, Vec<PathBuf>, usize) {
    let wallpapers = scan_wallpapers();
    let wanted = if saved.live_wallpaper.is_empty() {
        "lanterns-dusk.mp4"
    } else {
        saved.live_wallpaper.as_str()
    };
    let find = |name: &str| {
        wallpapers.iter().position(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
    };
    let idx = find(wanted)
        .or_else(|| find("lanterns-dusk.mp4"))
        .unwrap_or(0);
    let mut live = LiveWallpaper::new();
    if let Some(p) = wallpapers.get(idx) {
        let wants_video = saved.live_on && !(saved.still_image && picture_for(p).is_some());
        if wants_video {
            let tw = WP_TARGET_W.clamp(320, 1600) & !1;
            let th = WP_TARGET_H.clamp(200, 1200) & !1;
            live.set_path(Some(p.clone()), (tw, th));
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(8000) {
                let ready = live
                    .slot
                    .lock()
                    .map(|g| g.seq != live.spawn_seq)
                    .unwrap_or(false);
                if ready {
                    break;
                }
                if live.handle.as_ref().is_some_and(|h| h.is_finished()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    }
    (live, wallpapers, idx)
}

fn main() -> eframe::Result<()> {
    // Single instance: if WSA Next is already open, bring its window to the
    // front and exit immediately (no UAC prompt, no second window).
    if single::focus_existing() {
        std::process::exit(0);
    }
    // Always run elevated: normal launches trigger the UAC admin prompt.
    elevate::ensure_admin();
    // After elevation: claim the single-instance mutex; if another elevated
    // copy won the race, focus its window and exit instead of opening again.
    if !single::acquire_or_focus() {
        std::process::exit(0);
    }
    // Before any settings decode or window creation: detect whether WSA is
    // installed. Installed -> "WSA Next" tab with an empty placeholder;
    // not installed -> "WSA Next Installer" tab with the intro flow.
    let wsa_installed = wsa_check::is_installed();
    // Restore all saved settings from HKCU\Software\WSA Next before decoding.
    let saved = persist::load();
    // Decode the saved wallpaper first when it is video; otherwise open fast.
    let preload = preload_live_wallpaper(&saved);
    // Window + taskbar icon comes straight from assets\icon.png, so it shows
    // under cargo builds and rust-script runs alike (no exe resource needed).
    // Transparent frameless viewport gives true 18 px macOS Tahoe corners and
    // a soft multi-layer drop shadow around the 720×480 visible card.
    let total_w = WIN_W + SHADOW_PAD_X * 2.0;
    let total_h = WIN_H + SHADOW_PAD_TOP + SHADOW_PAD_BOTTOM;
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([total_w, total_h])
        .with_min_inner_size([total_w, total_h])
        .with_max_inner_size([total_w, total_h])
        .with_resizable(false)
        .with_title(APP_NAME)
        .with_decorations(false)
        .with_transparent(true);
    if let Some((w, h, rgba)) = load_icon_rgba() {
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
        APP_NAME,
        options,
        Box::new(move |cc| {
            Ok(Box::new(HelloApp::new(
                cc,
                preload,
                saved,
                wsa_installed,
            )))
        }),
    )
}

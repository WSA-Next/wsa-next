// SPDX-License-Identifier: GPL-3.0-or-later
//! twrp.rs — TWRP Recovery For WSA v4.1.0 (Rust port of twrp.py).
//! Full port: CPIO/initrd, VHDX/ext4, APK/system-app, GUI (egui), CLI.

#![allow(dead_code, unused_imports, unused_variables, unused_mut)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write, Seek, SeekFrom};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const APP_NAME: &str = "TWRP Recovery For WSA";
pub const APP_VERSION: &str = "4.1.0";
pub const APP_DESC: &str = "WSA Installer";

pub const WSA_PKG: &str = "MicrosoftCorporationII.WindowsSubsystemForAndroid";
pub const WSA_FAMILY: &str = "MicrosoftCorporationII.WindowsSubsystemForAndroid_8wekyb3d8bbwe";

pub const LSP_IMAGE_NAME: &str = "lsp_wsa-installer.img";
pub const LSP_IMAGE_NAME_USER: &str = "lsp_wsa-installer-user.img";
pub const ADB_PORT: u16 = 58526;
pub const ADB_HOST: &str = "127.0.0.1";
pub const ADB_DEVICE: &str = "127.0.0.1:58526";
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const ADMIN_PASSWORD_SHA256: &str =
    "fa882c068ae2288ce8cd32c14b00715c64a5494f1bbeff69e18ab8446452a6e9";
pub const ADMIN_PASSWORD_ATTEMPTS: u32 = 3;

pub const IMG_PROGID: &str = "wsa-installer.img";
pub const IMG_VERB_KEY: &str = "WsaInstallerImgManager";
pub const IMG_VERB_TEXT: &str = "Open in WSA IMG Manager";
pub const IMG_DESC: &str = "WSA IMG Manager";

pub const VHDX_PROGID: &str = "wsa-installer.vhdx";
pub const VHDX_VERB_KEY: &str = "WsaInstallerVhdxManager";
pub const VHDX_VERB_TEXT: &str = "Open in WSA VHDX Manager";
pub const VHDX_DESC: &str = "WSA VHDX Manager";

pub const POSTFSDATA_ARCNAME: &str = "overlay.d/sbin/post-fs-data.sh";
pub const PLAYSTORE_SH_ARCNAME: &str = "overlay.d/sbin/wsa-playstore.sh";
pub const WEBDAVFS_ARCNAME: &str = "overlay.d/sbin/webdavfs";
pub const WEBDAVFS_SH_ARCNAME: &str = "overlay.d/sbin/webdavfs.sh";

pub const TWRP_REQUIRED_FILES: [&str; 4] =
    ["/sbin/twrp", "/sbin/busybox", "/sbin/linker64", "/info.json"];
pub const TWRP_REQUIRED_DIRS: [&str; 3] = ["/twres", "/etc", "/system/lib64"];
pub const HOOK_DIRS: [&str; 2] = ["overlay.d", "overlay.d/sbin"];
pub const HOOK_DIR_MODE: u32 = 0o040750;

pub const REFERENCE_WIDTH: i32 = 2000;
pub const REFERENCE_HEIGHT: i32 = 1124;
pub const WINDOW_WIDTH: i32 = 603;
pub const WINDOW_HEIGHT: i32 = 337;
pub const HEADER_HEIGHT: i32 = 100;
pub const WINDOW_RADIUS: i32 = 30;
pub const BORDER_WIDTH: i32 = 3;
pub const TITLE_FONT_SIZE: i32 = 32;
pub const HEADER_COLOR: (u8, u8, u8) = (32, 32, 32);
pub const MAIN_COLOR: (u8, u8, u8) = (0, 0, 0);
pub const BORDER_COLOR: (u8, u8, u8) = (47, 47, 47);
pub const TITLE_COLOR: (u8, u8, u8) = (245, 245, 245);
pub const TEXT_COLOR: (u8, u8, u8) = (245, 245, 245);
pub const PROGRESS_TRACK: (u8, u8, u8) = (206, 206, 206);
pub const PROGRESS_FILL: (u8, u8, u8) = (169, 81, 192);

#[derive(Clone, Debug)]
pub struct ImageSpec {
    pub image: String,
    pub mod_id: String,
    pub mod_name: String,
    pub temp: String,
    pub priv_xml: String,
    pub def_xml: String,
    pub label: String,
    pub description: String,
}
fn admin_spec() -> ImageSpec {
    ImageSpec {
        image: LSP_IMAGE_NAME.to_string(),
        mod_id: "wsa-installer".to_string(),
        mod_name: "WSA Installer".to_string(),
        temp: "lsp_installer".to_string(),
        priv_xml: "privapp-permissions-wsa-installer.xml".to_string(),
        def_xml: "default-permissions-wsa-installer.xml".to_string(),
        label: "admin".to_string(),
        description: "WSA Installer - admin module: system apps and boot hook for WSA. Reason: the admin installs this TWRP module into the WSA image so the preinstalled system apps (bloatware) that power native Windows-Android integration - Termux shell, WebDAV share, CLI bridge - plus the boot hook that applies scheduled changes, are always part of the system image; access is protected by the --admin password.".to_string(),
    }
}
fn user_spec() -> ImageSpec {
    ImageSpec {
        image: LSP_IMAGE_NAME_USER.to_string(),
        mod_id: "wsa-installer-user".to_string(),
        mod_name: "WSA Installer (User)".to_string(),
        temp: "lsp_installer_user".to_string(),
        priv_xml: "privapp-permissions-wsa-installer-user.xml".to_string(),
        def_xml: "default-permissions-wsa-installer-user.xml".to_string(),
        label: "user".to_string(),
        description: "WSA Installer (User) - user system apps for WSA. Reason: the same TWRP module system, but built and installed by the user for the system apps they choose to add as system apps; it lives in a separate image so those apps can be installed, updated or removed without touching the admin module and without any password.".to_string(),
    }
}
pub fn image_spec(mode: &str) -> ImageSpec { if mode == "admin" { admin_spec() } else { user_spec() } }

static DEBUG_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_debug(v: bool) { DEBUG_ON.store(v, std::sync::atomic::Ordering::Relaxed); }
pub fn is_debug() -> bool { DEBUG_ON.load(std::sync::atomic::Ordering::Relaxed) }
pub fn debug(msg: &str) { if is_debug() { println!("  [DEBUG] {msg}"); let _ = std::io::stdout().flush(); } }
pub fn log_info(msg: &str) { println!("  [INFO] {msg}"); let _ = std::io::stdout().flush(); }

#[derive(Clone, Debug)]
pub struct LspState {
    pub image_name: String,
    pub temp_name: String,
    pub mod_id: String,
    pub mod_name: String,
    pub priv_xml: String,
    pub def_xml: String,
    pub label: String,
    pub mod_desc: String,
}
impl Default for LspState {
    fn default() -> Self {
        let s = admin_spec();
        Self { image_name: s.image, temp_name: s.temp, mod_id: s.mod_id, mod_name: s.mod_name, priv_xml: s.priv_xml, def_xml: s.def_xml, label: s.label, mod_desc: s.description }
    }
}
static LSP_STATE: OnceLock<Mutex<LspState>> = OnceLock::new();
fn lsp_state() -> &'static Mutex<LspState> { LSP_STATE.get_or_init(|| Mutex::new(LspState::default())) }
pub fn select_image(mode: &str) -> ImageSpec {
    let spec = image_spec(mode);
    let mut st = lsp_state().lock().unwrap();
    st.image_name = spec.image.clone();
    st.temp_name = spec.temp.clone();
    st.mod_id = spec.mod_id.clone();
    st.mod_name = spec.mod_name.clone();
    st.priv_xml = spec.priv_xml.clone();
    st.def_xml = spec.def_xml.clone();
    st.label = spec.label.clone();
    st.mod_desc = spec.description.clone();
    spec
}
pub fn lsp_image_name() -> String { lsp_state().lock().unwrap().image_name.clone() }
pub fn lsp_mod_id() -> String { lsp_state().lock().unwrap().mod_id.clone() }
pub fn lsp_mod_name() -> String { lsp_state().lock().unwrap().mod_name.clone() }
pub fn lsp_priv_xml() -> String { lsp_state().lock().unwrap().priv_xml.clone() }
pub fn lsp_def_xml() -> String { lsp_state().lock().unwrap().def_xml.clone() }
pub fn lsp_label() -> String { lsp_state().lock().unwrap().label.clone() }
pub fn lsp_mod_desc() -> String { lsp_state().lock().unwrap().mod_desc.clone() }
pub fn lsp_temp_dir(rt: &Runtime) -> PathBuf { PathBuf::from(&rt.inject_temp).join(&lsp_state().lock().unwrap().temp_name) }

pub fn resolve_mode(mode: Option<&str>, default: &str) -> String {
    match mode { Some("admin") => "admin".to_string(), Some("user") => "user".to_string(), _ => default.to_string() }
}

pub struct Runtime {
    pub cli_name: String,
    pub debug: bool,
    pub seven_zip: String,
    pub adb_path: String,
    pub asset_twrp_7z: String,
    pub asset_fix_7z: String,
    pub aapt_pp: String,
    pub img_creater: String,
    pub img_extractor: String,
    pub asset_webdavfs: String,
    pub inject_temp: String,
    pub lsp_temp: String,
    pub fix_temp: String,
}
impl Runtime {
    pub fn new() -> Self {
        let cli_name = detect_cli_name();
        let inject_temp = Path::new(&env_temp()).join("twrp_temp").to_string_lossy().to_string();
        let lsp_temp = Path::new(&inject_temp).join("lsp_installer").to_string_lossy().to_string();
        let fix_temp = Path::new(&inject_temp).join("Initrd-fix").to_string_lossy().to_string();
        Self {
            cli_name, debug: false,
            seven_zip: resource_path("assets\\7z.exe"),
            adb_path: resource_path("assets\\adb.exe"),
            asset_twrp_7z: resource_path("assets\\twrp.7z"),
            asset_fix_7z: resource_path("assets\\fix.7z"),
            aapt_pp: resource_path("assets\\aaptpp.exe"),
            img_creater: resource_path("assets\\img-creater.exe"),
            img_extractor: resource_path("assets\\img-checker.exe"),
            asset_webdavfs: resource_path("assets\\webdavfs-x86_64"),
            inject_temp, lsp_temp, fix_temp,
        }
    }
}
fn env_temp() -> String { env::var("TEMP").or_else(|_| env::var("TMP")).unwrap_or_else(|_| env::temp_dir().to_string_lossy().to_string()) }
fn detect_cli_name() -> String {
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("twrp.exe"));
    let base = exe.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    if base.ends_with(".exe") { base[..base.len()-4].to_string() } else { "twrp".to_string() }
}
fn exe_dir() -> PathBuf { env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from(".")) }
pub fn resource_path(relative_path: &str) -> String {
    let rel = relative_path.replace('/', "\\");
    if let Ok(meipass) = env::var("_MEIPASS") {
        if !meipass.is_empty() { let p = Path::new(&meipass).join(&rel); if p.exists() { return p.to_string_lossy().to_string(); } }
    }
    let base = exe_dir();
    let p = base.join(&rel); if p.exists() { return p.to_string_lossy().to_string(); }
    let internal = base.join("_internal").join(&rel); if internal.exists() { return internal.to_string_lossy().to_string(); }
    p.to_string_lossy().to_string()
}
pub fn base_dir() -> PathBuf { exe_dir() }
pub fn logo_path() -> PathBuf { base_dir().join("assets").join("wsa_twrp_logo.png") }

pub const EXEC_NAMES: &[&str] = &["lspinit", "wsainit", "sh", "adbd", "init.real", "magisk64", "su", "start", "recovery", "magiskinit", "magisk32", "magisk", "getprop", "setprop", "init", "ksud", "busybox", "supolicy", "twrp"];

pub const DANGEROUS_PERMS: &[&str] = &["android.permission.READ_CALENDAR", "android.permission.WRITE_CALENDAR", "android.permission.CAMERA", "android.permission.READ_CONTACTS", "android.permission.WRITE_CONTACTS", "android.permission.GET_ACCOUNTS", "android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_COARSE_LOCATION", "android.permission.ACCESS_BACKGROUND_LOCATION", "android.permission.ACCESS_MEDIA_LOCATION", "android.permission.ACCESS_LOCAL_NETWORK", "android.permission.RECORD_AUDIO", "android.permission.READ_PHONE_STATE", "android.permission.READ_PHONE_NUMBERS", "android.permission.CALL_PHONE", "android.permission.ANSWER_PHONE_CALLS", "android.permission.PROCESS_OUTGOING_CALLS", "android.permission.ACCEPT_HANDOVER", "android.permission.READ_CALL_LOG", "android.permission.WRITE_CALL_LOG", "com.android.voicemail.permission.ADD_VOICEMAIL", "android.permission.USE_SIP", "android.permission.BODY_SENSORS", "android.permission.BODY_SENSORS_BACKGROUND", "android.permission.ACTIVITY_RECOGNITION", "android.permission.SEND_SMS", "android.permission.RECEIVE_SMS", "android.permission.READ_SMS", "android.permission.RECEIVE_MMS", "android.permission.RECEIVE_WAP_PUSH", "android.permission.READ_EXTERNAL_STORAGE", "android.permission.WRITE_EXTERNAL_STORAGE", "android.permission.READ_MEDIA_IMAGES", "android.permission.READ_MEDIA_VIDEO", "android.permission.READ_MEDIA_AUDIO", "android.permission.READ_MEDIA_VISUAL_USER_SELECTED", "android.permission.BLUETOOTH_SCAN", "android.permission.BLUETOOTH_ADVERTISE", "android.permission.BLUETOOTH_CONNECT", "android.permission.NEARBY_WIFI_DEVICES", "android.permission.UWB_RANGING", "android.permission.RANGING", "android.permission.POST_NOTIFICATIONS"];

pub const SPECIAL_PERMS: &[&str] = &["android.permission.FOREGROUND_SERVICE_SPECIAL_USE", "android.permission.SYSTEM_ALERT_WINDOW", "android.permission.WRITE_SETTINGS", "android.permission.REQUEST_INSTALL_PACKAGES", "android.permission.REQUEST_DELETE_PACKAGES", "android.permission.MANAGE_EXTERNAL_STORAGE", "android.permission.MANAGE_MEDIA", "android.permission.PACKAGE_USAGE_STATS", "android.permission.LOADER_USAGE_STATS", "android.permission.SCHEDULE_EXACT_ALARM", "android.permission.USE_FULL_SCREEN_INTENT", "android.permission.TURN_SCREEN_ON", "android.permission.INTERACT_ACROSS_PROFILES", "android.permission.INSTANT_APP_FOREGROUND_SERVICE", "android.permission.SMS_FINANCIAL_TRANSACTIONS", "android.permission.MANAGE_ONGOING_CALLS", "android.permission.MEDIA_ROUTING_CONTROL"];

pub const PRIVILEGED_PERMS: &[&str] = &["android.permission.ACCESS_FM_RADIO", "android.permission.BACKUP", "android.permission.BATTERY_STATS", "android.permission.BIND_CALL_REDIRECTION_SERVICE", "android.permission.BIND_CARRIER_SERVICES", "android.permission.BIND_INCALL_SERVICE", "android.permission.BIND_REMOTEVIEWS", "android.permission.BIND_SCREENING_SERVICE", "android.permission.BIND_TELECOM_CONNECTION_SERVICE", "android.permission.BIND_TV_AD_SERVICE", "android.permission.BIND_TV_INPUT", "android.permission.BIND_TV_INTERACTIVE_APP", "android.permission.BIND_VISUAL_VOICEMAIL_SERVICE", "android.permission.BIND_WALLPAPER", "android.permission.BROADCAST_PHONE_INTENT", "android.permission.CALL_PRIVILEGED", "android.permission.CHANGE_COMPONENT_ENABLED_STATE", "android.permission.CHANGE_CONFIGURATION", "android.permission.CLEAR_APP_CACHE", "android.permission.CLEAR_APP_USER_DATA", "android.permission.CONNECTIVITY_INTERNAL", "android.permission.DELETE_CACHE_FILES", "android.permission.DELETE_PACKAGES", "android.permission.DISPATCH_PROVISIONING_MESSAGE", "android.permission.DUMP", "android.permission.GET_ACCOUNTS_PRIVILEGED", "android.permission.GLOBAL_SEARCH", "android.permission.INSTALL_PACKAGES", "android.permission.INTERACT_ACROSS_USERS", "android.permission.INVOKE_CARRIER_SETUP", "android.permission.LOCAL_MAC_ADDRESS", "android.permission.MANAGE_DEVICE_ADMINS", "android.permission.MANAGE_EXTERNAL_STORAGE", "android.permission.MANAGE_FINGERPRINT", "android.permission.MANAGE_USB", "android.permission.MANAGE_USERS", "android.permission.MASTER_CLEAR", "android.permission.MODIFY_DAY_NIGHT_MODE", "android.permission.MODIFY_PHONE_STATE", "android.permission.MOUNT_UNMOUNT_FILESYSTEMS", "android.permission.NOTIFICATION_DURING_SETUP", "android.permission.OVERRIDE_WIFI_CONFIG", "android.permission.PACKAGE_USAGE_STATS", "android.permission.PERFORM_CDMA_PROVISIONING", "android.permission.PERFORM_SMS_AUTH", "android.permission.PROVIDE_PRIVATE_COMPUTE_SERVICES", "android.permission.PROVIDE_REMOTE_CREDENTIALS", "android.permission.READ_DREAM_STATE", "android.permission.READ_HOME_TIME_ZONE", "android.permission.READ_LOGS", "android.permission.READ_PRIVILEGED_PHONE_STATE", "android.permission.READ_WIFI_CREDENTIAL", "android.permission.REBOOT", "android.permission.RECEIVE_DATA_ACTIVITY_CHANGE", "android.permission.RECOVERY", "android.permission.REQUEST_NETWORK_SCORES", "android.permission.SET_TIME", "android.permission.SET_TIME_ZONE", "android.permission.SHUTDOWN", "android.permission.START_ACTIVITIES_FROM_BACKGROUND", "android.permission.STATUS_BAR", "android.permission.SUBSCRIBE_TO_KEYGUARD_LOCKED_STATE", "android.permission.SUBSTITUTE_NOTIFICATION_APP_NAME", "android.permission.UPDATE_DEVICE_STATS", "android.permission.UPDATE_LOCK", "android.permission.WRITE_APN_SETTINGS", "android.permission.WRITE_GSERVICES", "android.permission.WRITE_SECURE_SETTINGS", "com.android.voicemail.permission.READ_VOICEMAIL", "com.android.voicemail.permission.WRITE_VOICEMAIL"];

pub const NORMAL_PERMS: &[&str] = &["android.permission.INTERNET", "android.permission.ACCESS_NETWORK_STATE", "android.permission.ACCESS_WIFI_STATE", "android.permission.CHANGE_NETWORK_STATE", "android.permission.CHANGE_WIFI_STATE", "android.permission.CHANGE_WIFI_MULTICAST_STATE", "android.permission.VIBRATE", "android.permission.WAKE_LOCK", "android.permission.FOREGROUND_SERVICE", "android.permission.FOREGROUND_SERVICE_MEDIA_PLAYBACK", "android.permission.FOREGROUND_SERVICE_LOCATION", "android.permission.FOREGROUND_SERVICE_CONNECTED_DEVICE", "android.permission.FOREGROUND_SERVICE_DATA_SYNC", "android.permission.FOREGROUND_SERVICE_HEALTH", "android.permission.FOREGROUND_SERVICE_REMOTE_MESSAGING", "android.permission.FOREGROUND_SERVICE_SYSTEM_EXEMPTED", "android.permission.FOREGROUND_SERVICE_SHORT_SERVICE", "android.permission.RECEIVE_BOOT_COMPLETED", "android.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS", "android.permission.EXPAND_STATUS_BAR", "android.permission.DISABLE_KEYGUARD", "android.permission.SET_WALLPAPER", "android.permission.SET_WALLPAPER_HINTS", "android.permission.READ_SYNC_SETTINGS", "android.permission.WRITE_SYNC_SETTINGS", "android.permission.READ_SYNC_STATS", "android.permission.BLUETOOTH", "android.permission.BLUETOOTH_ADMIN", "android.permission.BLUETOOTH_PRIVILEGED", "android.permission.NFC", "android.permission.NFC_TRANSACTION_EVENT", "android.permission.NFC_HOST_CARD_EMULATION", "android.permission.ACCESS_BLUETOOTH_SHARE", "android.permission.SUBSCRIBE_TO_KEYGUARD_LOCKED", "android.permission.USE_BIOMETRIC", "android.permission.USE_FINGERPRINT", "android.permission.ACCESS_NOTIFICATION_POLICY", "android.permission.ACCESS_NOTIFICATION_SERVICE", "android.permission.GET_TASKS", "android.permission.REAL_GET_TASKS", "android.permission.READ_APP_BADGE", "android.permission.WRITE_APP_BADGE", "com.android.launcher.permission.INSTALL_SHORTCUT", "com.android.launcher.permission.UNINSTALL_SHORTCUT", "android.permission.READ_DEVICE_CONFIG", "android.permission.WRITE_DEVICE_CONFIG", "android.permission.QUICK_SETTINGS_TILE", "com.android.alarm.permission.SET_ALARM", "android.permission.FLASHLIGHT", "android.permission.READ_HISTORY_BOOKMARKS", "android.permission.WRITE_HISTORY_BOOKMARKS", "android.permission.WRITE_MEDIA_STORAGE", "android.permission.READ_MEDIA_STORAGE", "android.permission.MANAGE_DOCUMENTS", "android.permission.MANAGE_SCOPED_STORAGE", "android.permission.CAPTURE_AUDIO_OUTPUT", "android.permission.CAPTURE_VIDEO_OUTPUT", "android.permission.CAPTURE_SECURE_VIDEO_OUTPUT", "android.permission.CAPTURE_TUNNEL_BUFFERS", "android.permission.FACTORY_RESET", "android.permission.SET_POINTER_SPEED", "android.permission.SET_KEYBOARD_LAYOUT", "android.permission.READ_FRAME_BUFFER", "android.permission.WRITE_FRAME_BUFFER", "android.permission.MAGNIFY_CONTROL", "android.permission.ACCESS_SURFACE_FLINGER", "android.permission.READ_INPUT_STATE", "android.permission.REORDER_TASKS", "android.permission.KILL_BACKGROUND_PROCESSES", "android.permission.FORCE_STOP_PACKAGES", "android.permission.GET_APP_OPS_STATS", "android.permission.SET_ACTIVITY_WATCHER", "android.permission.SUSPEND_APPS", "android.permission.GET_TOP_ACTIVITY_INFO", "android.permission.SET_PROCESS_LIMIT", "android.permission.SET_ALWAYS_FINISH", "android.permission.SET_DEBUG_APP", "android.permission.MOVE_PACKAGE", "android.permission.ACCESS_ALL_EXTERNAL_STORAGE", "android.permission.MOUNT_FORMAT_FILESYSTEMS", "android.permission.STORAGE_INTERNAL", "android.permission.MANAGE_ACCOUNTS", "android.permission.AUTHENTICATE_ACCOUNTS", "android.permission.USE_CREDENTIALS", "android.permission.INTERACT_ACROSS_USERS_FULL", "android.permission.CREATE_USERS", "android.permission.UPDATE_APP_OPS_STATS", "android.permission.ACCESS_KEYGUARD_SECURE", "android.permission.BIND_APPWIDGET", "android.permission.READ_PROFILE", "android.permission.WRITE_PROFILE", "android.permission.READ_SOCIAL_STREAM", "android.permission.WRITE_SOCIAL_STREAM", "android.permission.READ_USER_DICTIONARY", "android.permission.WRITE_USER_DICTIONARY", "android.permission.INSTALL_LOCATION_PROVIDER", "android.permission.INTERNAL_SYSTEM_WINDOW", "android.permission.LOCATION_HARDWARE", "android.permission.MANAGE_APEX_SERVICES", "android.permission.MANAGE_APP_TOKENS", "android.permission.MANAGE_CONTENT_CAPTURE", "android.permission.MANAGE_CONTENT_SUGGESTIONS", "android.permission.MANAGE_NOTIFIFICATION_POLICY", "android.permission.MANAGE_NOTIFICATION_LISTENERS", "android.permission.MANAGE_OWN_CALLS", "android.permission.MANAGE_ROLE_HOLDERS", "android.permission.MANAGE_SENSORS", "android.permission.MANAGE_VOICE_INTERACTION", "android.permission.MODIFY_AUDIO_ROUTING", "android.permission.NETWORK_SETUP_WIZARD", "android.permission.NOTIFICATION_LISTEN", "android.permission.OBSERVE_GRANT_REVOKE_PERMISSIONS", "android.permission.OBSERVE_APP_BIND", "android.permission.READ_INSTALL_SESSIONS", "android.permission.READ_NETWORK_USAGE_HISTORY", "android.permission.READ_WALLPAPER_INTERNAL", "android.permission.RECEIVE_EMERGENCY_BROADCAST", "android.permission.REMOVE_TASKS", "android.permission.REQUEST_PASSWORD_COMPLEXITY", "android.permission.RESET_FINGERPRINT_LOCKOUT", "android.permission.RESTART_PACKAGES", "android.permission.SEND_RESPOND_VIA_MESSAGE", "android.permission.SERIAL_PORT", "android.permission.SET_ANIMATION_SCALE", "android.permission.SET_INPUT_METHOD", "android.permission.SET_ORIENTATION", "android.permission.SET_PREFERRED_NETWORKS", "android.permission.START_TASKS_FROM_RECENTS", "android.permission.STOP_APP_SWITCHES", "android.permission.TRANSMIT_IR", "android.permission.UNINSTALL_SHORTCUT", "android.permission.ACCESS_HIDDEN_PROFILES", "android.permission.ACCESS_LOCATION_EXTRA_COMMANDS", "android.permission.BROADCAST_STICKY", "android.permission.CALL_COMPANION_APP", "android.permission.CAPTURE_KEYBOARD", "android.permission.CREDENTIAL_MANAGER_QUERY_CANDIDATE_CREDENTIALS", "android.permission.CREDENTIAL_MANAGER_SET_ALLOWED_PROVIDERS", "android.permission.CREDENTIAL_MANAGER_SET_ORIGIN", "android.permission.DETECT_SCREEN_CAPTURE", "android.permission.DETECT_SCREEN_RECORDING", "android.permission.ENFORCE_UPDATE_OWNERSHIP", "android.permission.EXECUTE_APP_FUNCTIONS", "android.permission.FOREGROUND_SERVICE_CAMERA", "android.permission.FOREGROUND_SERVICE_MEDIA_PROCESSING", "android.permission.FOREGROUND_SERVICE_MEDIA_PROJECTION", "android.permission.FOREGROUND_SERVICE_MICROPHONE", "android.permission.FOREGROUND_SERVICE_PHONE_CALL", "android.permission.GET_PACKAGE_SIZE", "android.permission.HIGH_SAMPLING_RATE_SENSORS", "android.permission.MODIFY_AUDIO_SETTINGS", "android.permission.NFC_PREFERRED_PAYMENT_INFO", "android.permission.QUERY_ALL_PACKAGES", "android.permission.READ_ASSIST_STRUCTURE_SCREEN_CONTENT", "android.permission.READ_COLOR_ZONES", "android.permission.REQUEST_COMPANION_PROFILE_GLASSES", "android.permission.REQUEST_COMPANION_PROFILE_WATCH", "android.permission.REQUEST_COMPANION_RUN_IN_BACKGROUND", "android.permission.REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND", "android.permission.REQUEST_COMPANION_USE_DATA_IN_BACKGROUND", "android.permission.RUN_USER_INITIATED_JOBS", "android.permission.UPDATE_PACKAGES_WITHOUT_USER_ACTION", "android.permission.USE_LOCATION_BUTTON", "android.permission.USE_PINNED_WINDOWING_LAYER"];

pub const SIGNATURE_PERMS: &[&str] = &["android.permission.BIND_ACCESSIBILITY_SERVICE", "android.permission.BIND_APP_FUNCTION_SERVICE", "android.permission.BIND_AUTOFILL_SERVICE", "android.permission.BIND_CARRIER_MESSAGING_CLIENT_SERVICE", "android.permission.BIND_CHOOSER_TARGET_SERVICE", "android.permission.BIND_CONDITION_PROVIDER_SERVICE", "android.permission.BIND_CONTENT_RESTRICTION_SERVICE", "android.permission.BIND_CONTENT_SAFETY_SERVICE", "android.permission.BIND_CREDENTIAL_PROVIDER_SERVICE", "android.permission.BIND_DATA_MIGRATION_FOR_PRIVATECOMPUTE", "android.permission.BIND_DEVICE_ADMIN", "android.permission.BIND_DREAM_SERVICE", "android.permission.BIND_INPUT_METHOD", "android.permission.BIND_MIDI_DEVICE_SERVICE", "android.permission.BIND_NFC_SERVICE", "android.permission.BIND_NOTIFICATION_LISTENER_SERVICE", "android.permission.BIND_PRINT_SERVICE", "android.permission.BIND_QUICK_ACCESS_WALLET_SERVICE", "android.permission.BIND_TEXT_SERVICE", "android.permission.BIND_VOICE_INTERACTION", "android.permission.BIND_VPN_SERVICE", "android.permission.BIND_VR_LISTENER_SERVICE", "android.permission.RECEIVE_SENSITIVE_NOTIFICATIONS", "android.permission.REPOSITION_SELF_WINDOWS", "android.permission.START_VIEW_APP_FEATURES", "android.permission.START_VIEW_PERMISSION_USAGE"];

pub const GMS_PERMS: &[&str] = &["com.google.android.gms.permission.AD_ID", "com.google.android.c2dm.permission.RECEIVE", "com.google.android.providers.gsf.permission.READ_GSERVICES", "com.android.vending.permission.C2D_MESSAGE"];

pub const WSA_PLAYSTORE_SH: &str = r####"#!/system/bin/sh
# wsa-playstore.sh - promote packages registered by the Play Store agent
# into /system/priv-app as system apps. Started in the background by the
# Magisk boot hook; loops every 10 s until WSA shuts down. Pure sh (busybox
# / toybox applets only): no adb, no pm install, no jq.

REG="/data/data/com.android.vending/files/info.json"
PRIV_APP_ROOT="/system/priv-app"
PRIV_XML="/system/etc/permissions/privapp-permissions-wsa-playstore.xml"
DEF_XML="/system/etc/default-permissions/default-permissions-wsa-playstore.xml"
PIDFILE="/data/adb/.wsa-playstore.pid"
EARLY_LOG="$(dirname "$0")/post-fs-data.log"
PERSIST_LOG="/data/adb/lsp-boot.log"
USER_LOG="/storage/emulated/0/WSA Installer/post-fs-data.log"

PRIV_PERMS='
android.permission.ACCESS_FM_RADIO
android.permission.BACKUP
android.permission.BATTERY_STATS
android.permission.BIND_CALL_REDIRECTION_SERVICE
android.permission.BIND_CARRIER_SERVICES
android.permission.BIND_INCALL_SERVICE
android.permission.BIND_REMOTEVIEWS
android.permission.BIND_SCREENING_SERVICE
android.permission.BIND_TELECOM_CONNECTION_SERVICE
android.permission.BIND_TV_AD_SERVICE
android.permission.BIND_TV_INPUT
android.permission.BIND_TV_INTERACTIVE_APP
android.permission.BIND_VISUAL_VOICEMAIL_SERVICE
android.permission.BIND_WALLPAPER
android.permission.BROADCAST_PHONE_INTENT
android.permission.CALL_PRIVILEGED
android.permission.CHANGE_COMPONENT_ENABLED_STATE
android.permission.CHANGE_CONFIGURATION
android.permission.CLEAR_APP_CACHE
android.permission.CLEAR_APP_USER_DATA
android.permission.CONNECTIVITY_INTERNAL
android.permission.DELETE_CACHE_FILES
android.permission.DELETE_PACKAGES
android.permission.DISPATCH_PROVISIONING_MESSAGE
android.permission.DUMP
android.permission.GET_ACCOUNTS_PRIVILEGED
android.permission.GLOBAL_SEARCH
android.permission.INSTALL_PACKAGES
android.permission.INTERACT_ACROSS_USERS
android.permission.INVOKE_CARRIER_SETUP
android.permission.LOCAL_MAC_ADDRESS
android.permission.MANAGE_DEVICE_ADMINS
android.permission.MANAGE_EXTERNAL_STORAGE
android.permission.MANAGE_FINGERPRINT
android.permission.MANAGE_USB
android.permission.MANAGE_USERS
android.permission.MASTER_CLEAR
android.permission.MODIFY_DAY_NIGHT_MODE
android.permission.MODIFY_PHONE_STATE
android.permission.MOUNT_UNMOUNT_FILESYSTEMS
android.permission.NOTIFICATION_DURING_SETUP
android.permission.OVERRIDE_WIFI_CONFIG
android.permission.PACKAGE_USAGE_STATS
android.permission.PERFORM_CDMA_PROVISIONING
android.permission.PERFORM_SMS_AUTH
android.permission.PROVIDE_PRIVATE_COMPUTE_SERVICES
android.permission.PROVIDE_REMOTE_CREDENTIALS
android.permission.READ_DREAM_STATE
android.permission.READ_HOME_TIME_ZONE
android.permission.READ_LOGS
android.permission.READ_PRIVILEGED_PHONE_STATE
android.permission.READ_WIFI_CREDENTIAL
android.permission.REBOOT
android.permission.RECEIVE_DATA_ACTIVITY_CHANGE
android.permission.RECOVERY
android.permission.REQUEST_NETWORK_SCORES
android.permission.SET_TIME
android.permission.SET_TIME_ZONE
android.permission.SHUTDOWN
android.permission.START_ACTIVITIES_FROM_BACKGROUND
android.permission.STATUS_BAR
android.permission.SUBSCRIBE_TO_KEYGUARD_LOCKED_STATE
android.permission.SUBSTITUTE_NOTIFICATION_APP_NAME
android.permission.UPDATE_DEVICE_STATS
android.permission.UPDATE_LOCK
android.permission.WRITE_APN_SETTINGS
android.permission.WRITE_GSERVICES
android.permission.WRITE_SECURE_SETTINGS
com.android.voicemail.permission.READ_VOICEMAIL
com.android.voicemail.permission.WRITE_VOICEMAIL
'

RUNTIME_PERMS='
android.permission.READ_CALENDAR
android.permission.WRITE_CALENDAR
android.permission.CAMERA
android.permission.READ_CONTACTS
android.permission.WRITE_CONTACTS
android.permission.GET_ACCOUNTS
android.permission.ACCESS_FINE_LOCATION
android.permission.ACCESS_COARSE_LOCATION
android.permission.ACCESS_BACKGROUND_LOCATION
android.permission.ACCESS_MEDIA_LOCATION
android.permission.ACCESS_LOCAL_NETWORK
android.permission.RECORD_AUDIO
android.permission.READ_PHONE_STATE
android.permission.READ_PHONE_NUMBERS
android.permission.CALL_PHONE
android.permission.ANSWER_PHONE_CALLS
android.permission.PROCESS_OUTGOING_CALLS
android.permission.ACCEPT_HANDOVER
android.permission.READ_CALL_LOG
android.permission.WRITE_CALL_LOG
com.android.voicemail.permission.ADD_VOICEMAIL
android.permission.USE_SIP
android.permission.BODY_SENSORS
android.permission.BODY_SENSORS_BACKGROUND
android.permission.ACTIVITY_RECOGNITION
android.permission.SEND_SMS
android.permission.RECEIVE_SMS
android.permission.READ_SMS
android.permission.RECEIVE_MMS
android.permission.RECEIVE_WAP_PUSH
android.permission.READ_EXTERNAL_STORAGE
android.permission.WRITE_EXTERNAL_STORAGE
android.permission.READ_MEDIA_IMAGES
android.permission.READ_MEDIA_VIDEO
android.permission.READ_MEDIA_AUDIO
android.permission.READ_MEDIA_VISUAL_USER_SELECTED
android.permission.BLUETOOTH_SCAN
android.permission.BLUETOOTH_ADVERTISE
android.permission.BLUETOOTH_CONNECT
android.permission.NEARBY_WIFI_DEVICES
android.permission.UWB_RANGING
android.permission.RANGING
android.permission.POST_NOTIFICATIONS
android.permission.FOREGROUND_SERVICE_SPECIAL_USE
android.permission.SYSTEM_ALERT_WINDOW
android.permission.WRITE_SETTINGS
android.permission.REQUEST_INSTALL_PACKAGES
android.permission.REQUEST_DELETE_PACKAGES
android.permission.MANAGE_EXTERNAL_STORAGE
android.permission.MANAGE_MEDIA
android.permission.PACKAGE_USAGE_STATS
android.permission.LOADER_USAGE_STATS
android.permission.SCHEDULE_EXACT_ALARM
android.permission.USE_FULL_SCREEN_INTENT
android.permission.TURN_SCREEN_ON
android.permission.INTERACT_ACROSS_PROFILES
android.permission.INSTANT_APP_FOREGROUND_SERVICE
android.permission.SMS_FINANCIAL_TRANSACTIONS
android.permission.MANAGE_ONGOING_CALLS
android.permission.MEDIA_ROUTING_CONTROL
'

log() {
    _line="$(printf "[%s] [SysApp] %s" "$(date '+%Y-%m-%d %H:%M:%S')" "$1")"
    printf "%s\n" "$_line" >> "$EARLY_LOG" 2>/dev/null
    printf "%s\n" "$_line" 2>/dev/null >> "$PERSIST_LOG"
    printf "%s\n" "$_line" >> "$USER_LOG" 2>/dev/null
}

re_escape() {
    printf '%s' "$1" | sed 's/\./\\./g'
}

read_state() {
    [ -f "$REG" ] || return 0
    _re="$(re_escape "$1")"
    _pat="\"${_re}\"[[:space:]]*:[[:space:]]*(true|false|\"[^\"]*\")"
    grep -oE "$_pat" "$REG" 2>/dev/null | head -n 1 |
        sed 's/^[^:]*:[[:space:]]*//'
}

set_state() {
    _pkg="$1"
    _st="$2"
    _tmp="$REG.tmp.$$"
    _entries=""
    if [ -f "$REG" ]; then
        _entries="$(grep -oE '"[^"]+"[[:space:]]*:[[:space:]]*(true|false|"[^"]*"|null|-?[0-9.]+)' "$REG" 2>/dev/null)"
    fi
    {
        printf '{\n'
        _first=""
        _seen=""
        while IFS= read -r _e; do
            [ -n "$_e" ] || continue
            _k="$(printf '%s\n' "$_e" | sed 's/^[[:space:]]*"\([^"]*\)".*$/\1/')"
            if [ "$_k" = "$_pkg" ]; then
                if [ -n "$_seen" ]; then
                    continue
                fi
                _e="\"$_pkg\": $_st"
                _seen=1
            fi
            if [ -n "$_first" ]; then
                printf ',\n'
            fi
            printf '%s' "$_e"
            _first=1
        done <<EOF
$_entries
EOF
        if [ -z "$_seen" ]; then
            if [ -n "$_first" ]; then
                printf ',\n'
            fi
            printf '"%s": %s' "$_pkg" "$_st"
        fi
        printf '\n}\n'
    } > "$_tmp"
    if [ -f "$REG" ]; then
        if cat "$_tmp" > "$REG" 2>/dev/null; then
            rm -f "$_tmp"
            return 0
        fi
        log "SYSAPP: cannot rewrite $REG"
        rm -f "$_tmp"
        return 1
    fi
    mkdir -p "$(dirname "$REG")" 2>/dev/null
    if ! mv -f "$_tmp" "$REG" 2>/dev/null; then
        log "SYSAPP: cannot create $REG"
        rm -f "$_tmp"
        return 1
    fi
    _d="$(dirname "$REG")"
    _uid="$(stat -c %u "$_d" 2>/dev/null)"
    _gid="$(stat -c %g "$_d" 2>/dev/null)"
    if [ -n "$_uid" ]; then
        chown "$_uid:$_gid" "$REG" 2>/dev/null
    fi
    chmod 644 "$REG" 2>/dev/null
    return 0
}

registry_pkgs() {
    [ -f "$REG" ] || return 0
    grep -oE '"[^"]+"[[:space:]]*:[[:space:]]*(true|false|"[^"]*"|null|-?[0-9.]+)' "$REG" 2>/dev/null |
        sed 's/^[[:space:]]*"\([^"]*\)".*$/\1/' | sort -u
}

is_system_app() {
    pm list packages -s 2>/dev/null | grep -qx "package:$1"
}

rw_ok() {
    if touch /system/.wsa_ps_rw 2>/dev/null; then
        rm -f /system/.wsa_ps_rw
        return 0
    fi
    mount -o remount,rw /system 2>/dev/null || mount -o remount,rw / 2>/dev/null
    if touch /system/.wsa_ps_rw 2>/dev/null; then
        rm -f /system/.wsa_ps_rw
        return 0
    fi
    return 1
}

ensure_priv_xml() {
    _pkg="$1"
    grep -q "privapp-permissions package=\"$_pkg\"" "$PRIV_XML" 2>/dev/null && return 0
    mkdir -p "$(dirname "$PRIV_XML")" 2>/dev/null
    if [ ! -f "$PRIV_XML" ]; then
        printf '%s\n' '<?xml version="1.0" encoding="utf-8"?>' \
            '<permissions>' '</permissions>' > "$PRIV_XML" || return 1
    elif ! grep -q '</permissions>' "$PRIV_XML" 2>/dev/null; then
        printf '%s\n' '</permissions>' >> "$PRIV_XML"
    fi
    _blk="$PIDFILE.blk.$$"
    printf '    <privapp-permissions package="%s">\n' "$_pkg" > "$_blk" || return 1
    for _p in $PRIV_PERMS; do
        printf '        <permission name="%s"/>\n' "$_p" >> "$_blk"
    done
    printf '    </privapp-permissions>\n' >> "$_blk"
    {
        sed '$d' "$PRIV_XML"
        cat "$_blk"
        printf '</permissions>\n'
    } > "$_blk.2"
    cat "$_blk.2" > "$PRIV_XML"
    rm -f "$_blk" "$_blk.2"
    chmod 644 "$PRIV_XML" 2>/dev/null
    chcon u:object_r:system_file:s0 "$PRIV_XML" 2>/dev/null
    log "SYSAPP: appended $_pkg block to ${PRIV_XML##*/}"
    return 0
}

ensure_def_xml() {
    _pkg="$1"
    grep -q "exception package=\"$_pkg\"" "$DEF_XML" 2>/dev/null && return 0
    mkdir -p "$(dirname "$DEF_XML")" 2>/dev/null
    if [ ! -f "$DEF_XML" ]; then
        printf '%s\n' "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>" \
            '<exceptions>' '</exceptions>' > "$DEF_XML" || return 1
    elif ! grep -q '</exceptions>' "$DEF_XML" 2>/dev/null; then
        printf '%s\n' '</exceptions>' >> "$DEF_XML"
    fi
    _blk="$PIDFILE.blk.$$"
    printf '    <exception package="%s">\n' "$_pkg" > "$_blk" || return 1
    for _p in $RUNTIME_PERMS; do
        printf '        <permission name="%s" fixed="true"/>\n' "$_p" >> "$_blk"
    done
    printf '    </exception>\n' >> "$_blk"
    {
        sed '$d' "$DEF_XML"
        cat "$_blk"
        printf '</exceptions>\n'
    } > "$_blk.2"
    cat "$_blk.2" > "$DEF_XML"
    rm -f "$_blk" "$_blk.2"
    chmod 644 "$DEF_XML" 2>/dev/null
    chcon u:object_r:system_file:s0 "$DEF_XML" 2>/dev/null
    log "SYSAPP: appended $_pkg block to ${DEF_XML##*/}"
    return 0
}

promote() {
    _pkg="$1"
    _paths="$(pm path "$_pkg" 2>/dev/null | sed 's/^package://')"
    if [ -z "$_paths" ]; then
        log "SYSAPP: pm path $_pkg not found - staying as is"
        return 1
    fi
    _dst="$PRIV_APP_ROOT/$_pkg"
    _need=1
    if [ -d "$_dst" ]; then
        _need=0
        for _apk in $_paths; do
            if [ ! -f "$_dst/${_apk##*/}" ]; then
                _need=1
                break
            fi
            if ! cmp -s "$_apk" "$_dst/${_apk##*/}" 2>/dev/null; then
                _need=1
                break
            fi
        done
    fi
    if [ "$_need" -eq 1 ]; then
        mkdir -p "$_dst" || { log "SYSAPP: mkdir $_dst failed"; return 1; }
        for _apk in $_paths; do
            if ! cp -f "$_apk" "$_dst/${_apk##*/}" 2>/dev/null; then
                log "SYSAPP: copy failed $_apk - will retry"
                return 1
            fi
        done
        chmod 755 "$_dst" 2>/dev/null
        chown 0:0 "$_dst" 2>/dev/null
        chcon u:object_r:system_file:s0 "$_dst" 2>/dev/null
        for _apk in $_paths; do
            chmod 644 "$_dst/${_apk##*/}" 2>/dev/null
            chown 0:0 "$_dst/${_apk##*/}" 2>/dev/null
            chcon u:object_r:system_file:s0 "$_dst/${_apk##*/}" 2>/dev/null
        done
        log "SYSAPP: copied $_pkg to /system/priv-app"
    fi
    ensure_priv_xml "$_pkg" || return 1
    ensure_def_xml "$_pkg" || return 1
    return 0
}

handle_pkg() {
    _pkg="$1"
    _st="$(read_state "$_pkg")"
    case "$_st" in
        true)
            return 0
            ;;
        '"pending"')
            if is_system_app "$_pkg"; then
                set_state "$_pkg" true
                log "SYSAPP: $_pkg verified (pm list -s) -> true"
                return 0
            fi
            if promote "$_pkg"; then
                log "SYSAPP: $_pkg pending (reboot required)"
            else
                log "SYSAPP: $_pkg pending self-heal incomplete - will retry"
            fi
            ;;
        false)
            if is_system_app "$_pkg"; then
                set_state "$_pkg" true
                log "SYSAPP: $_pkg already a system app -> true"
                return 0
            fi
            if promote "$_pkg"; then
                set_state "$_pkg" '"pending"'
                log "SYSAPP: $_pkg promoted -> pending (reboot required)"
            fi
            ;;
        "")
            log "SYSAPP: registry missing $_pkg - skipped"
            ;;
        *)
            log "SYSAPP: $_pkg unknown state '$_st' - skipped"
            ;;
    esac
    return 0
}

# --- single instance --------------------------------------------------------
if [ -f "$PIDFILE" ]; then
    _old="$(cat "$PIDFILE" 2>/dev/null)"
    if [ -n "$_old" ] && [ "$_old" != "$$" ] && kill -0 "$_old" 2>/dev/null; then
        exit 0
    fi
fi
printf '%s\n' "$$" > "$PIDFILE" 2>/dev/null
trap 'rm -f "$PIDFILE"' EXIT
trap 'exit 0' INT TERM

mkdir -p "/storage/emulated/0/WSA Installer" 2>/dev/null
log "=== wsa-playstore helper start (pid $$) ==="

# --- main loop: wait for boot, then promote every registered package -------
while :; do
    if [ "$(getprop sys.boot_completed 2>/dev/null)" = "1" ]; then
        if rw_ok; then
            _pkgs="$(registry_pkgs)"
            for _p in $_pkgs; do
                handle_pkg "$_p"
            done
        else
            log "SYSAPP: /system not writable - will retry"
        fi
    fi
    sleep 10
done
"####;

pub const WEBDAVFS_SH: &str = r####"#!/system/bin/sh
# WSA WebDAV drive reconciler; requires a functional webdavfs binary and FUSE.
# On Windows after WSA startup: adb reverse tcp:8085 tcp:8085
TAG='[WebDAV]'; CONF='/data/adb/webdavfs.conf'; REGISTRY='http://127.0.0.1:8085/info.json'
SELFDIR=$(dirname "$0")
LOG='/data/adb/lsp-boot.log'; APPLOG='/storage/emulated/0/WSA Installer/post-fs-data.log'
EARLYLOG="$SELFDIR/post-fs-data.log"
PIDFILE='/data/adb/webdavfs-daemon.pid'; STATE='/data/adb/webdavfs-state'
BIN="$SELFDIR/webdavfs"
POLL=2; GRACE=45; USER=''; PASS=''; SSL_VERIFY=0; RETRIES=2
MOUNT_OPTS='allow_other,context=u:object_r:media_rw_data_file:s0'
MARK='/data/local/tmp/wd-reconciler.marker'
mark(){ printf '%s\n' "$*" >> "$MARK" 2>/dev/null; chmod 666 "$MARK" 2>/dev/null; }
log(){ line="$TAG $*"; echo "$line" >> "$LOG" 2>/dev/null; echo "$line" >> "$APPLOG" 2>/dev/null; echo "$line" >> "$EARLYLOG" 2>/dev/null; echo "$line"; }
prop(){ getprop "$1" 2>/dev/null; }
fetch_registry(){ if command -v curl >/dev/null 2>&1; then curl -fsS --connect-timeout 2 --max-time 5 "$REGISTRY"; elif command -v wget >/dev/null 2>&1; then wget -q -T 5 -O - "$REGISTRY"; elif command -v nc >/dev/null 2>&1; then _rh=$(printf '%s' "$REGISTRY" | sed 's|^[a-z]*://||;s|[:/].*||'); _rp=$(printf '%s' "$REGISTRY" | sed -n 's|^[a-z]*://[^:]*:\([0-9]*\).*|\1|p'); _rp=${_rp:-80}; _ru=$(printf '%s' "$REGISTRY" | sed 's|^[a-z]*://[^/]*||'); { printf 'GET %s HTTP/1.0\r\nHost: %s:%s\r\nConnection: close\r\n\r\n' "$_ru" "$_rh" "$_rp"; sleep 1; } | { command -v timeout >/dev/null 2>&1 && timeout 8 nc -w 3 "$_rh" "$_rp" || nc -w 3 "$_rh" "$_rp"; } 2>/dev/null | sed '1,/^\r$/d'; else return 127; fi; }
json_obj(){ printf '%s' "$1" | tr -d '\n' | grep -oE "\"$2\"[[:space:]]*:[[:space:]]*\{[^}]*\}" | head -n 1; }
json_bool(){ json_obj "$1" "$2" | grep -oE '"mount"[[:space:]]*:[[:space:]]*(true|false)' | head -n 1 | sed -E 's/.*:[[:space:]]*//'; }
json_label(){ json_obj "$1" "$2" | grep -oE '"sdcard"[[:space:]]*:[[:space:]]*"[^"]*"' | sed -E 's/^[^"]*"sdcard"[[:space:]]*:[[:space:]]*"([^"]*)".*/\1/' | head -n 1; }
clean_label(){ label=$(printf '%s' "$1" | tr '/\\' '__' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//'); case "$label" in ''|.|..) label="$2: Drive";; esac; printf '%s' "$label"; }
short_name(){ short=$(printf '%s' "$1" | sed 's/[\/\\:*?"<>|]/_/g' | cut -c1-30 | sed 's/^[ _]*//; s/[ _ .]*$//'); [ -n "$short" ] || short="$2"; printf '%s' "$short"; }
mounted(){ grep -F " $1 " /proc/mounts >/dev/null 2>&1; }
healthy(){ mounted "$1" && ls "$1/" >/dev/null 2>&1; }
rescan_media(){ if command -v am >/dev/null 2>&1; then am broadcast -a android.intent.action.MEDIA_MOUNTED -d file:///sdcard >/dev/null 2>&1; fi; }
rescan_storage(){ if command -v am >/dev/null 2>&1; then _pu=$(printf '%s' "$1" | sed 's/ /%20/g'); am broadcast -a android.intent.action.MEDIA_MOUNTED -d "file:///storage/$_pu" >/dev/null 2>&1; fi; }
link_commons(){ _t="$1"; _c="/storage/emulated/0/$2"; mkdir -p /storage/emulated/0 2>/dev/null; if [ -e "$_c" ] && [ ! -L "$_c" ]; then log "SKIP commons link: real dir exists at $_c"; elif ln -sfn "$_t" "$_c" 2>/dev/null; then log "Commons symlink: $_c -> $_t"; fi; }
uncommons(){ rm -f "/storage/emulated/0/$1" 2>/dev/null; }
state_get(){ [ -r "$STATE" ] && sed -n "s/^$1=//p" "$STATE" | head -n 1; }
state_set(){ key="$1"; val="$2"; [ -w "$STATE" ] || : > "$STATE"; grep -v "^$key=" "$STATE" > "$STATE.tmp" 2>/dev/null; mv "$STATE.tmp" "$STATE" 2>/dev/null; printf '%s=%s\n' "$key" "$val" >> "$STATE"; }
state_del(){ key="$1"; [ -w "$STATE" ] || return 0; grep -v "^$key=" "$STATE" > "$STATE.tmp" 2>/dev/null; mv "$STATE.tmp" "$STATE" 2>/dev/null; }
mount_drive(){ letter="$1"; label="$2"; short=$(short_name "$label" "$(printf '%s' "$letter" | tr '[:lower:]' '[:upper:]')"); target="/mnt/media_rw/$short"; storage="/storage/$short"; if healthy "$target"; then [ -L "$storage" ] || { ln -sfn "$target" "$storage" 2>/dev/null; rescan_storage "$short"; }; link_commons "$target" "$short"; return 0; fi; if mounted "$target"; then log "Stale/failed mount $target; unmounting for remount"; unmount_drive "$short"; fi; [ -x "$BIN" ] || { log "ERROR missing executable $BIN"; return 1; }; mkdir -p "$target" || { log "ERROR creating $target"; return 1; }; try=1; while [ "$try" -le "$RETRIES" ]; do log "Mount attempt $try/$RETRIES drive=$letter label=$label short=$short"; "$BIN" -d "http://127.0.0.1:8085/$letter/" "$target" -o "$MOUNT_OPTS" >> "$LOG" 2>&1; rc=$?; sleep 1; if [ "$rc" -eq 0 ] && healthy "$target"; then ln -sfn "$target" "$storage" 2>/dev/null; link_commons "$target" "$short"; log "Mounted USB '$label' at $target -> $storage (+ /storage/emulated/0/$short)"; rescan_storage "$short"; rescan_media; return 0; fi; log "Mount failed drive=$letter attempt=$try exit=$rc"; umount -l "$target" 2>/dev/null; try=$((try + 1)); sleep 1; done; log "ERROR giving up drive=$letter after $RETRIES attempts"; return 1; }
unmount_drive(){ short="$1"; target="/mnt/media_rw/$short"; storage="/storage/$short"; if mounted "$target"; then if command -v fusermount >/dev/null 2>&1; then fusermount -u "$target"; elif command -v umount >/dev/null 2>&1; then umount "$target"; else return 1; fi; log "Unmounted $target"; fi; [ -L "$storage" ] && rm -f "$storage" 2>/dev/null; uncommons "$short"; rescan_media; }
main(){
 umask 077; mkdir -p /data/adb
 mark "main start pid=$$ self=$0"
 if [ -r "$CONF" ]; then . "$CONF"; fi
 # BIN fallback chain: conf BIN (may be a wiped dev path) -> the injected
 # launcher next to this script ($SELFDIR/webdavfs, current version) ->
 # legacy /data/adb/webdavfs (old 0.2.0, last resort only).
 if [ ! -x "$BIN" ]; then
  if [ -x "$SELFDIR/webdavfs" ]; then BIN="$SELFDIR/webdavfs"
  elif [ -x /data/adb/webdavfs ]; then BIN='/data/adb/webdavfs'
  fi
 fi
 if [ ! -x "$BIN" ]; then log "ERROR no webdavfs binary found (conf BIN=$BIN)"; fi
 mark "bin=$BIN"
 if [ -f "$PIDFILE" ]; then
  old=$(cat "$PIDFILE" 2>/dev/null)
  # kill -0 succeeds for ANY reused pid - verify it is really us before exiting
  if [ -n "$old" ] && [ "$old" != "$$" ] && kill -0 "$old" 2>/dev/null; then
   oldcmd=$(tr '\0' ' ' < "/proc/$old/cmdline" 2>/dev/null)
   case "$oldcmd" in
    *webdavfs*) log "Already running pid=$old"; mark "exit: already running $old"; exit 0;;
   esac
   log "Stale pidfile pid=$old (cmdline=$oldcmd); taking over"
  fi
 fi
 echo "$$" > "$PIDFILE"; trap 'rm -f "$PIDFILE"' EXIT INT TERM
 case "$POLL" in ''|*[!0-9]*) POLL=2;; esac; case "$GRACE" in ''|*[!0-9]*) GRACE=45;; esac; case "$RETRIES" in ''|*[!0-9]*) RETRIES=2;; esac
 log "Daemon started; waiting for boot completion"
 mark "waiting for boot"
 while [ "$(prop sys.boot_completed)" != 1 ]; do sleep 2; done
 mkdir -p "$(dirname "$APPLOG")" 2>/dev/null
 log "Boot complete; entering poll loop (POLL=${POLL}s)"
 mark "poll loop"
 failures=0
 while :; do
  if data=$(fetch_registry 2>/dev/null); then
   failures=0
   for letter in c d e f g h i j k l m n o p q r s t u v w x y z; do
    enabled=$(json_bool "$data" "$letter"); rawlabel=$(json_label "$data" "$letter")
    upper=$(printf '%s' "$letter" | tr '[:lower:]' '[:upper:]'); label=$(clean_label "$rawlabel" "$upper"); short=$(short_name "$label" "$upper")
     prev=$(state_get "$letter")
     case "$enabled" in
      true)
       if [ -n "$prev" ] && [ "$prev" != "$short" ]; then unmount_drive "$prev"; state_del "$letter"; fi
       mount_drive "$letter" "$label" && state_set "$letter" "$short"
       ;;
      false)
       if [ -n "$prev" ]; then unmount_drive "$prev"; else unmount_drive "$short"; fi
       state_del "$letter"
       ;;
      *) :;;
     esac
   done
   [ -r "$STATE" ] && cp "$STATE" "$STATE.scan" 2>/dev/null
   while IFS='=' read -r gone gshort; do
    [ -n "$gone" ] || continue
    [ -n "$(json_obj "$data" "$gone")" ] && continue
    if [ -n "$gshort" ]; then unmount_drive "$gshort"; state_del "$gone"; fi
   done < "$STATE.scan" 2>/dev/null
   rm -f "$STATE.scan" 2>/dev/null
  else
   failures=$((failures + POLL)); log "Registry fetch failed; outage=${failures}s"
   if [ "$failures" -ge "$GRACE" ]; then log "Registry grace exceeded; retaining mounts to avoid detaching unrelated paths"; failures=0; fi
  fi
  sleep "$POLL"
 done
}
main "$@"
"####;

// =========================================================================
// PORT APPEND MARKER
// =========================================================================

// --- Python _debug / _log -------------------------------------------------
pub fn _debug(msg: &str) { debug(msg); }
pub fn _log(msg: &str) { log_info(msg); }

// --- support: sha256 ------------------------------------------------------
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667u32, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bitlen = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80u8);
    while msg.len() % 64 != 56 { msg.push(0u8); }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::new();
    for v in h.iter() { out.push_str(&format!("{:08x}", v)); }
    out
}

// --- support: JSON (port of the json module subset used by twrp.py) -------
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        if let Json::Obj(pairs) = self {
            for (k, v) in pairs { if k == key { return Some(v); } }
        }
        None
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Json::Str(s) = self { Some(s) } else { None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Json::Bool(b) = self { Some(*b) } else { None }
    }
    pub fn is_obj(&self) -> bool { matches!(self, Json::Obj(_)) }
    pub fn is_arr(&self) -> bool { matches!(self, Json::Arr(_)) }
    /// Python truthiness used for info.json flags (bool(raw) after isinstance check).
    pub fn truthy(&self) -> bool {
        match self {
            Json::Bool(b) => *b,
            Json::Num(n) => *n != 0.0,
            Json::Str(s) => !s.is_empty(),
            Json::Null => false,
            Json::Arr(a) => !a.is_empty(),
            Json::Obj(o) => !o.is_empty(),
        }
    }
}

pub fn json_parse(text: &str) -> Option<Json> {
    let bytes: Vec<char> = text.chars().collect();
    let mut pos = 0usize;
    let v = json_parse_value(&bytes, &mut pos)?;
    Some(v)
}

fn json_skip_ws(s: &[char], pos: &mut usize) {
    while *pos < s.len() && s[*pos].is_whitespace() { *pos += 1; }
}

fn json_parse_value(s: &[char], pos: &mut usize) -> Option<Json> {
    json_skip_ws(s, pos);
    if *pos >= s.len() { return None; }
    match s[*pos] {
        '{' => {
            *pos += 1;
            let mut pairs: Vec<(String, Json)> = Vec::new();
            json_skip_ws(s, pos);
            if *pos < s.len() && s[*pos] == '}' { *pos += 1; return Some(Json::Obj(pairs)); }
            loop {
                json_skip_ws(s, pos);
                let key = json_parse_string(s, pos)?;
                json_skip_ws(s, pos);
                if *pos >= s.len() || s[*pos] != ':' { return None; }
                *pos += 1;
                let val = json_parse_value(s, pos)?;
                pairs.push((key, val));
                json_skip_ws(s, pos);
                if *pos >= s.len() { return None; }
                if s[*pos] == ',' { *pos += 1; continue; }
                if s[*pos] == '}' { *pos += 1; return Some(Json::Obj(pairs)); }
                return None;
            }
        }
        '[' => {
            *pos += 1;
            let mut arr: Vec<Json> = Vec::new();
            json_skip_ws(s, pos);
            if *pos < s.len() && s[*pos] == ']' { *pos += 1; return Some(Json::Arr(arr)); }
            loop {
                let val = json_parse_value(s, pos)?;
                arr.push(val);
                json_skip_ws(s, pos);
                if *pos >= s.len() { return None; }
                if s[*pos] == ',' { *pos += 1; continue; }
                if s[*pos] == ']' { *pos += 1; return Some(Json::Arr(arr)); }
                return None;
            }
        }
        '"' => json_parse_string(s, pos).map(Json::Str),
        't' => {
            if s.len() >= *pos + 4 && s[*pos..*pos + 4].iter().collect::<String>() == "true" {
                *pos += 4; Some(Json::Bool(true))
            } else { None }
        }
        'f' => {
            if s.len() >= *pos + 5 && s[*pos..*pos + 5].iter().collect::<String>() == "false" {
                *pos += 5; Some(Json::Bool(false))
            } else { None }
        }
        'n' => {
            if s.len() >= *pos + 4 && s[*pos..*pos + 4].iter().collect::<String>() == "null" {
                *pos += 4; Some(Json::Null)
            } else { None }
        }
        _ => {
            let start = *pos;
            while *pos < s.len()
                && (s[*pos].is_ascii_digit() || s[*pos] == '-' || s[*pos] == '+'
                    || s[*pos] == '.' || s[*pos] == 'e' || s[*pos] == 'E')
            {
                *pos += 1;
            }
            if start == *pos { return None; }
            let text: String = s[start..*pos].iter().collect();
            text.parse::<f64>().ok().map(Json::Num)
        }
    }
}

fn json_parse_string(s: &[char], pos: &mut usize) -> Option<String> {
    if *pos >= s.len() || s[*pos] != '"' { return None; }
    *pos += 1;
    let mut out = String::new();
    loop {
        if *pos >= s.len() { return None; }
        let c = s[*pos];
        *pos += 1;
        match c {
            '"' => return Some(out),
            '\\' => {
                if *pos >= s.len() { return None; }
                let e = s[*pos];
                *pos += 1;
                match e {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        if *pos + 4 > s.len() { return None; }
                        let hex: String = s[*pos..*pos + 4].iter().collect();
                        *pos += 4;
                        let cp = u32::from_str_radix(&hex, 16).ok()?;
                        if (0xD800..=0xDBFF).contains(&cp) && *pos + 6 <= s.len()
                            && s[*pos] == '\\' && s[*pos + 1] == 'u'
                        {
                            let hex2: String = s[*pos + 2..*pos + 6].iter().collect();
                            let lo = u32::from_str_radix(&hex2, 16).ok()?;
                            if (0xDC00..=0xDFFF).contains(&lo) {
                                *pos += 6;
                                let combined = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                if let Some(ch) = char::from_u32(combined) { out.push(ch); }
                                continue;
                            }
                        }
                        if let Some(ch) = char::from_u32(cp) { out.push(ch); }
                    }
                    _ => return None,
                }
            }
            _ => out.push(c),
        }
    }
}

fn json_escape_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) > 0x7e => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// json.dump(v, indent=2) rendering (ensure_ascii=True, separators ", " / ": ").
pub fn json_dump(v: &Json, indent: usize) -> String {
    let mut out = String::new();
    json_dump_into(v, indent, 0, &mut out);
    out
}

fn json_dump_into(v: &Json, indent: usize, level: usize, out: &mut String) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
                out.push_str(&format!("{}", *n as i64));
            } else {
                out.push_str(&format!("{}", n));
            }
        }
        Json::Str(s) => json_escape_str(s, out),
        Json::Arr(items) => {
            if items.is_empty() { out.push_str("[]"); return; }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 { out.push(','); }
                out.push('\n');
                out.push_str(&" ".repeat(indent * (level + 1)));
                json_dump_into(item, indent, level + 1, out);
            }
            out.push('\n');
            out.push_str(&" ".repeat(indent * level));
            out.push(']');
        }
        Json::Obj(pairs) => {
            if pairs.is_empty() { out.push_str("{}"); return; }
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 { out.push(','); }
                out.push('\n');
                out.push_str(&" ".repeat(indent * (level + 1)));
                json_escape_str(k, out);
                out.push_str(": ");
                json_dump_into(val, indent, level + 1, out);
            }
            out.push('\n');
            out.push_str(&" ".repeat(indent * level));
            out.push('}');
        }
    }
}

// --- support: crc32 (via flate2's Crc) ------------------------------------
fn crc32(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

// --- support: zip writer (port of zipfile ZIP_DEFLATED write path) -------
/// (arcname, external_attr, data) -> zip bytes. Deflate, mtime 1980-01-01.
pub fn zip_build(entries: &[(String, u32, Vec<u8>)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut count: u32 = 0;
    for (name, ext_attr, data) in entries {
        let name_b = name.as_bytes();
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(data).ok();
        let comp = enc.finish().unwrap_or_default();
        let crc = crc32(data);
        let offset = out.len() as u32;
        // local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes());  // flags
        out.extend_from_slice(&8u16.to_le_bytes());  // method: deflate
        out.extend_from_slice(&0u16.to_le_bytes());  // mod time (1980-01-01 00:00:00)
        out.extend_from_slice(&0x21u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_b);
        out.extend_from_slice(&comp);
        // central directory record
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&8u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&ext_attr.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_b);
        count += 1;
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    let cd_size = out.len() as u32 - cd_offset;
    // end of central directory
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

// --- support: zip reader -------------------------------------------------
#[derive(Clone, Debug)]
pub struct ZipReadEntry {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    pub comp_size: u32,
    pub uncomp_size: u32,
    pub external_attr: u32,
    pub data: Vec<u8>,
}

/// Parse a zip archive (stored + deflate) into its central-directory entries.
pub fn zip_read(blob: &[u8]) -> Result<Vec<ZipReadEntry>, String> {
    // locate EOCD
    let mut eocd: Option<usize> = None;
    if blob.len() >= 22 {
        let mut i = blob.len() - 22;
        loop {
            if &blob[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] { eocd = Some(i); break; }
            if i == 0 { break; }
            i -= 1;
            if blob.len() - i > 65557 { break; }
        }
    }
    let eocd = eocd.ok_or_else(|| "not a zip archive".to_string())?;
    let rd16 = |o: usize| -> u16 { u16::from_le_bytes([blob[o], blob[o + 1]]) };
    let rd32 = |o: usize| -> u32 {
        u32::from_le_bytes([blob[o], blob[o + 1], blob[o + 2], blob[o + 3]])
    };
    let total = rd16(eocd + 10) as usize;
    let cd_off = rd32(eocd + 16) as usize;
    let mut pos = cd_off;
    let mut out: Vec<ZipReadEntry> = Vec::new();
    for _ in 0..total {
        if pos + 46 > blob.len() || &blob[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] { break; }
        let method = rd16(pos + 10);
        let crc = rd32(pos + 14);
        let comp_size = rd32(pos + 20);
        let uncomp_size = rd32(pos + 24);
        let name_len = rd16(pos + 28) as usize;
        let extra_len = rd16(pos + 30) as usize;
        let comment_len = rd16(pos + 32) as usize;
        let external_attr = rd32(pos + 38);
        let local_off = rd32(pos + 42) as usize;
        let name = String::from_utf8_lossy(&blob[pos + 46..pos + 46 + name_len]).to_string();
        // local header -> payload
        let mut data: Vec<u8> = Vec::new();
        if local_off + 30 <= blob.len() && &blob[local_off..local_off + 4] == [0x50, 0x4b, 0x03, 0x04] {
            let l_name_len = rd16(local_off + 26) as usize;
            let l_extra_len = rd16(local_off + 28) as usize;
            let start = local_off + 30 + l_name_len + l_extra_len;
            if start + comp_size as usize <= blob.len() {
                let raw = &blob[start..start + comp_size as usize];
                match method {
                    0 => data = raw.to_vec(),
                    8 => {
                        let mut dec = flate2::read::DeflateDecoder::new(raw);
                        data = Vec::new();
                        if dec.read_to_end(&mut data).is_err() { data.clear(); }
                    }
                    _ => return Err(format!("unsupported zip compression method {}", method)),
                }
            }
        }
        out.push(ZipReadEntry { name, method, crc, comp_size, uncomp_size, external_attr, data });
        pos += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

// --- support: tar writer/reader (port of tarfile "w" / read subset) ------
fn octal_field(v: u64, width: usize) -> Vec<u8> {
    let mut s = format!("{:o}", v);
    if s.len() > width - 1 { s = "7".repeat(width - 1); }
    let mut field = vec![b'0'; width - 1 - s.len()];
    field.extend_from_slice(s.as_bytes());
    field.push(0u8);
    field
}

pub struct TarEntryOut {
    pub name: String,
    pub typeflag: u8,
    pub mode: u32,
    pub linkname: String,
    pub data: Vec<u8>,
}

pub fn tar_build(entries: &[TarEntryOut]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for e in entries {
        let mut hdr = vec![0u8; 512];
        let name_b = e.name.as_bytes();
        if name_b.len() <= 100 {
            hdr[..name_b.len()].copy_from_slice(name_b);
        } else {
            let mut split: Option<usize> = None;
            for i in (1..=name_b.len().min(101)).rev() {
                let i = i - 1;
                if name_b[i] == b'/' && i <= 155 && name_b.len() - i - 1 <= 100 {
                    split = Some(i);
                    break;
                }
            }
            match split {
                Some(i) => {
                    hdr[..i].copy_from_slice(&name_b[..i]);
                    let n = &name_b[i + 1..];
                    hdr[345..345 + n.len()].copy_from_slice(n);
                }
                None => {
                    let n = &name_b[..100.min(name_b.len())];
                    hdr[..n.len()].copy_from_slice(n);
                }
            }
        }
        hdr[100..108].copy_from_slice(&octal_field(e.mode as u64, 8));
        hdr[108..116].copy_from_slice(&octal_field(0, 8)); // uid
        hdr[116..124].copy_from_slice(&octal_field(0, 8)); // gid
        hdr[124..136].copy_from_slice(&octal_field(e.data.len() as u64, 12));
        hdr[136..148].copy_from_slice(&octal_field(0, 12)); // mtime
        hdr[148..156].copy_from_slice(b"        "); // checksum placeholder
        hdr[156] = e.typeflag;
        let link = e.linkname.as_bytes();
        let ll = link.len().min(100);
        hdr[157..157 + ll].copy_from_slice(&link[..ll]);
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let owner = b"root";
        hdr[265..265 + owner.len()].copy_from_slice(owner);
        hdr[297..297 + owner.len()].copy_from_slice(owner);
        let mut sum: u32 = 0;
        for b in hdr.iter() { sum += *b as u32; }
        let chk = format!("{:06o}\0 ", sum);
        hdr[148..156].copy_from_slice(chk.as_bytes());
        out.extend_from_slice(&hdr);
        if e.typeflag == b'0' || e.typeflag == 0 {
            out.extend_from_slice(&e.data);
            let pad = (512 - (e.data.len() % 512)) % 512;
            out.extend_from_slice(&vec![0u8; pad]);
        }
    }
    out.extend_from_slice(&vec![0u8; 1024]);
    out
}

#[derive(Clone, Debug)]
pub struct TarReadEntry {
    pub name: String,
    pub typeflag: u8,
    pub mode: u32,
    pub linkname: String,
    pub data: Vec<u8>,
}

pub fn tar_read(blob: &[u8]) -> Result<Vec<TarReadEntry>, String> {
    let mut out: Vec<TarReadEntry> = Vec::new();
    let mut pos = 0usize;
    while pos + 512 <= blob.len() {
        let hdr = &blob[pos..pos + 512];
        if hdr.iter().all(|b| *b == 0) { break; }
        let cstr = |sl: &[u8]| -> String {
            let end = sl.iter().position(|b| *b == 0).unwrap_or(sl.len());
            String::from_utf8_lossy(&sl[..end]).to_string()
        };
        let name = cstr(&hdr[0..100]);
        let mode = u32::from_str_radix(cstr(&hdr[100..108]).trim(), 8).unwrap_or(0);
        let size = usize::from_str_radix(cstr(&hdr[124..136]).trim(), 8).unwrap_or(0);
        let typeflag = hdr[156];
        let linkname = cstr(&hdr[157..257]);
        let data_start = pos + 512;
        let data_end = (data_start + size).min(blob.len());
        let data = if typeflag == b'0' || typeflag == 0 {
            blob[data_start..data_end].to_vec()
        } else { Vec::new() };
        out.push(TarReadEntry { name, typeflag, mode, linkname, data });
        pos = data_start + ((size + 511) / 512) * 512;
    }
    Ok(out)
}

// --- support: flag regex substitution (TWRP_FLAG_RE / RECOVERY_FLAG_RE) ---
// Equivalent of re.compile(br'("KEY"\s*:\s*)("[^"]*"|true|false)', re.I).subn(..., count=1)
fn flag_subn(data: &[u8], key: &[u8], wanted: &[u8]) -> (Vec<u8>, usize) {
    let needle: Vec<u8> = {
        let mut v = vec![b'"'];
        v.extend_from_slice(key);
        v.push(b'"');
        v
    };
    let matches_at = |i: usize| -> bool {
        if i + needle.len() > data.len() { return false; }
        for j in 0..needle.len() {
            let a = data[i + j].to_ascii_lowercase();
            let b = needle[j].to_ascii_lowercase();
            if a != b { return false; }
        }
        true
    };
    let mut i = 0usize;
    while i < data.len() {
        if matches_at(i) {
            let mut p = i + needle.len();
            while p < data.len() && (data[p] == b' ' || data[p] == b'\t' || data[p] == b'\r' || data[p] == b'\n') { p += 1; }
            if p < data.len() && data[p] == b':' {
                p += 1;
                while p < data.len() && (data[p] == b' ' || data[p] == b'\t' || data[p] == b'\r' || data[p] == b'\n') { p += 1; }
                // alternation: quoted value first, then true/false (case-insensitive)
                let mut value_end: Option<usize> = None;
                if p < data.len() && data[p] == b'"' {
                    let mut q = p + 1;
                    while q < data.len() && data[q] != b'"' { q += 1; }
                    if q < data.len() { value_end = Some(q + 1); }
                } else {
                    for cand in [b"true".as_slice(), b"false".as_slice()] {
                        if p + cand.len() <= data.len()
                            && data[p..p + cand.len()].iter().map(|b| b.to_ascii_lowercase())
                                .eq(cand.iter().copied())
                        {
                            value_end = Some(p + cand.len());
                            break;
                        }
                    }
                }
                if let Some(end) = value_end {
                    let mut out = Vec::with_capacity(data.len());
                    out.extend_from_slice(&data[..i + needle.len()]);
                    out.extend_from_slice(wanted);
                    out.extend_from_slice(&data[end..]);
                    return (out, 1);
                }
            }
        }
        i += 1;
    }
    (data.to_vec(), 0)
}

/// re.split(r"[,\s]+", text) -> non-empty tokens
fn split_comma_ws(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\u{0b}' || c == '\u{0c}')
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

// --- support: subprocess (port of subprocess.run subset) ------------------
pub struct CmdOut {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn run_cmd_args(args: &[String], capture: bool, timeout: Option<u64>) -> Result<CmdOut, String> {
    use std::process::Command;
    if args.is_empty() { return Err("empty command".to_string()); }
    let mut cmd = Command::new(&args[0]);
    if args.len() > 1 { cmd.args(&args[1..]); }
    cmd.creation_flags(CREATE_NO_WINDOW);
    if capture {
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut out_buf: Vec<u8> = Vec::new();
    let mut err_buf: Vec<u8> = Vec::new();
    let out_handle = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = s.read_to_end(&mut b);
            b
        })
    });
    let err_handle = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = s.read_to_end(&mut b);
            b
        })
    });
    let deadline = timeout.map(|t| std::time::Instant::now() + Duration::from_secs(t));
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) => {
                if let Some(d) = deadline {
                    if std::time::Instant::now() >= d {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!("command timed out after {}s", timeout.unwrap_or(0)));
                    }
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Some(h) = out_handle { out_buf = h.join().unwrap_or_default(); }
    if let Some(h) = err_handle { err_buf = h.join().unwrap_or_default(); }
    Ok(CmdOut {
        code,
        stdout: String::from_utf8_lossy(&out_buf).to_string(),
        stderr: String::from_utf8_lossy(&err_buf).to_string(),
    })
}

/// subprocess.run(capture_output=True, text=True, timeout=..., creationflags=CREATE_NO_WINDOW)
fn run_capture(args: &[String], timeout: Option<u64>) -> Result<CmdOut, String> {
    run_cmd_args(args, true, timeout)
}

/// subprocess.run(stdout=DEVNULL, stderr=DEVNULL, creationflags=CREATE_NO_WINDOW)
fn run_quiet(args: &[String]) -> Result<CmdOut, String> {
    run_cmd_args(args, false, None)
}

// --- support: getpass.getpass equivalent ----------------------------------
#[link(name = "kernel32")]
extern "system" {
    fn GetStdHandle(n_std_handle: u32) -> isize;
    fn GetConsoleMode(h_console_handle: isize, lp_mode: *mut u32) -> i32;
    fn SetConsoleMode(h_console_handle: isize, dw_mode: u32) -> i32;
    fn ReadConsoleW(
        h_console_input: isize,
        lp_buffer: *mut u16,
        n_number_of_chars_to_read: u32,
        lp_number_of_chars_read: *mut u32,
        lp_reserved: *mut core::ffi::c_void,
    ) -> i32;
}

/// getpass.getpass("Enter the password: ") — echo disabled on the console.
fn read_password(prompt: &str) -> Result<String, String> {
    print!("{}", prompt);
    let _ = io::stdout().flush();
    unsafe {
        let handle = GetStdHandle(0xFFFFFFF6u32); // STD_INPUT_HANDLE = -10
        if handle == 0 || handle == -1 {
            // no console: plain line read
            let mut line = String::new();
            io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
            return Ok(line.trim_end_matches(['\r', '\n']).to_string());
        }
        let mut mode: u32 = 0;
        if GetConsoleMode(handle, &mut mode) == 0 {
            let mut line = String::new();
            io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
            return Ok(line.trim_end_matches(['\r', '\n']).to_string());
        }
        let echo_off = mode & !0x0004u32; // !ECHO_INPUT
        SetConsoleMode(handle, echo_off);
        let mut buf = [0u16; 512];
        let mut read: u32 = 0;
        let ok = ReadConsoleW(handle, buf.as_mut_ptr(), 512, &mut read, std::ptr::null_mut());
        SetConsoleMode(handle, mode);
        if ok == 0 {
            return Err("read failed".to_string());
        }
        let s: String = buf[..read as usize]
            .iter()
            .map(|c| char::from_u32(*c as u32).unwrap_or('\0'))
            .collect();
        Ok(s.trim_end_matches(['\r', '\n']).to_string())
    }
}

// --- support: winreg (advapi32 FFI port of the winreg calls used here) ---
pub mod winreg {
    use std::ptr;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            h_key: isize,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *const u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *mut core::ffi::c_void,
            phk_result: *mut isize,
            lpdw_disposition: *mut u32,
        ) -> i32;
        fn RegOpenKeyExW(
            h_key: isize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut isize,
        ) -> i32;
        fn RegSetValueExW(
            h_key: isize,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> i32;
        fn RegQueryValueExW(
            h_key: isize,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegDeleteValueW(h_key: isize, lp_value_name: *const u16) -> i32;
        fn RegDeleteKeyW(h_key: isize, lp_sub_key: *const u16) -> i32;
        fn RegCloseKey(h_key: isize) -> i32;
    }

    pub const HKEY_LOCAL_MACHINE: isize = 0xFFFFFFFF8000_0002u32 as isize;
    pub const HKEY_CURRENT_USER: isize = 0xFFFFFFFF8000_0001u32 as isize;
    pub const KEY_WRITE: u32 = 0x20006;
    pub const KEY_SET_VALUE: u32 = 0x0002;
    pub const KEY_ALL_ACCESS: u32 = 0xF003F;
    pub const REG_NONE: u32 = 0;
    pub const REG_SZ: u32 = 1;

    fn wstr(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0u16)).collect()
    }

    /// winreg.OpenKey(hive, path, 0, access) -> Ok(handle)
    pub fn open_key(hive: isize, path: &str, access: u32) -> Result<isize, String> {
        let sub = wstr(path);
        let mut out: isize = 0;
        let rc = unsafe { RegOpenKeyExW(hive, sub.as_ptr(), 0, access, &mut out) };
        if rc == 0 { Ok(out) } else { Err(format!("registry open failed ({})", rc)) }
    }

    /// winreg.CreateKey(hive, path) -> Ok(handle) (creates intermediate keys)
    pub fn create_key(hive: isize, path: &str) -> Result<isize, String> {
        let sub = wstr(path);
        let mut out: isize = 0;
        let rc = unsafe {
            RegCreateKeyExW(
                hive,
                sub.as_ptr(),
                0,
                ptr::null(),
                0,
                KEY_ALL_ACCESS,
                ptr::null_mut(),
                &mut out,
                ptr::null_mut(),
            )
        };
        if rc == 0 { Ok(out) } else { Err(format!("registry create failed ({})", rc)) }
    }

    pub fn set_value(handle: isize, name: &str, kind: u32, value: &[u8]) -> Result<(), String> {
        let vn = wstr(name);
        let rc = unsafe {
            RegSetValueExW(
                handle,
                vn.as_ptr(),
                0,
                kind,
                if value.is_empty() { ptr::null() } else { value.as_ptr() },
                value.len() as u32,
            )
        };
        if rc == 0 { Ok(()) } else { Err(format!("registry set failed ({})", rc)) }
    }

    pub fn set_value_sz(handle: isize, name: &str, value: &str) -> Result<(), String> {
        let mut bytes: Vec<u8> = Vec::new();
        for u in value.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        bytes.extend_from_slice(&0u16.to_le_bytes());
        set_value(handle, name, REG_SZ, &bytes)
    }

    pub fn delete_value(handle: isize, name: &str) -> Result<(), String> {
        let vn = wstr(name);
        let rc = unsafe { RegDeleteValueW(handle, vn.as_ptr()) };
        if rc == 0 { Ok(()) } else { Err(format!("registry delete value failed ({})", rc)) }
    }

    pub fn delete_key(hive: isize, path: &str) -> Result<(), String> {
        let sub = wstr(path);
        let rc = unsafe { RegDeleteKeyW(hive, sub.as_ptr()) };
        if rc == 0 { Ok(()) } else { Err(format!("registry delete key failed ({})", rc)) }
    }

    /// winreg.QueryValueEx(k, "") for a REG_SZ value.
    pub fn query_value_sz(handle: isize, name: &str) -> Result<String, String> {
        let vn = wstr(name);
        let mut typ: u32 = 0;
        let mut size: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(handle, vn.as_ptr(), ptr::null_mut(), &mut typ, ptr::null_mut(), &mut size)
        };
        if rc != 0 { return Err(format!("registry query failed ({})", rc)); }
        let mut buf = vec![0u8; size as usize];
        let rc = unsafe {
            RegQueryValueExW(handle, vn.as_ptr(), ptr::null_mut(), &mut typ, buf.as_mut_ptr(), &mut size)
        };
        if rc != 0 { return Err(format!("registry query failed ({})", rc)); }
        if typ != REG_SZ { return Err("not a REG_SZ value".to_string()); }
        let units: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
        Ok(String::from_utf16_lossy(&units[..end]))
    }

    pub fn close(handle: isize) {
        unsafe { RegCloseKey(handle); }
    }
}

#[link(name = "shell32")]
extern "system" {
    fn SHChangeNotify(w_event_id: u32, u_flags: u32, dw_item1: isize, dw_item2: isize);
}

fn sh_change_notify() {
    unsafe {
        SHChangeNotify(0x0800_0000, 0x1000, 0, 0);
    }
}

// --- .img "Open with" / Explorer context menu (Python 228-415) -----------
fn _img_icon_path() -> String {
    let dir = base_dir();
    for name in ["icon.ico", "twrp.ico"] {
        let p = dir.join("assets").join(name);
        if p.is_file() { return p.to_string_lossy().to_string(); }
    }
    env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Registry command line that opens a file with one of the GUI managers.
fn _gui_open_command(flag: &str, command: Option<&str>) -> String {
    if let Some(c) = command { return c.to_string(); }
    // The Rust build always runs as an executable (the Python "frozen" path).
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("Twrp.exe"));
    let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let twrp = exe_dir.join("Twrp.exe");
    if twrp.is_file() {
        return format!("\"{}\" {} --path \"%1\"", twrp.to_string_lossy(), flag);
    }
    format!("\"{}\" {} --path \"%1\"", exe.to_string_lossy(), flag)
}

/// Registry command line that opens an .img with the IMG Manager GUI.
pub fn img_open_command(command: Option<&str>) -> String {
    _gui_open_command("--gui", command)
}

/// Registry command line that opens a .vhdx with the VHDX Manager GUI.
pub fn vhdx_open_command(command: Option<&str>) -> String {
    _gui_open_command("--vhdx-gui", command)
}

/// Write the additive "Open with" + right-click verb keys for one extension.
/// Returns 0 on success, 1 on registry failure.
fn _register_handler(
    ext: &str,
    progid: &str,
    verb_key: &str,
    verb_text: &str,
    desc: &str,
    cmd: &str,
    icon: &str,
) -> i32 {
    let cls = "Software\\Classes";
    let mut hive = winreg::HKEY_LOCAL_MACHINE;
    let mut root_name = "HKLM";
    match winreg::open_key(hive, &format!("{}\\{}", cls, ext), winreg::KEY_WRITE) {
        Ok(h) => winreg::close(h),
        Err(_) => {
            hive = winreg::HKEY_CURRENT_USER;
            root_name = "HKCU";
        }
    }

    struct WriteSpec {
        path: String,
        name: String,
        kind: u32,
        str_value: Option<String>,
        bin_value: Option<Vec<u8>>,
    }
    let mut writes: Vec<WriteSpec> = Vec::new();
    // 1) makes the ProgID eligible for the "Open with" list
    writes.push(WriteSpec {
        path: format!("{}\\{}\\OpenWithProgids", cls, ext),
        name: progid.to_string(),
        kind: winreg::REG_NONE,
        str_value: None,
        bin_value: Some(Vec::new()),
    });
    // 2) the named ProgID entry
    writes.push(WriteSpec {
        path: format!("{}\\{}", cls, progid),
        name: String::new(),
        kind: winreg::REG_SZ,
        str_value: Some(desc.to_string()),
        bin_value: None,
    });
    writes.push(WriteSpec {
        path: format!("{}\\{}\\DefaultIcon", cls, progid),
        name: String::new(),
        kind: winreg::REG_SZ,
        str_value: Some(icon.to_string()),
        bin_value: None,
    });
    writes.push(WriteSpec {
        path: format!("{}\\{}\\shell\\open\\command", cls, progid),
        name: String::new(),
        kind: winreg::REG_SZ,
        str_value: Some(cmd.to_string()),
        bin_value: None,
    });
    // 3) classic right-click verb directly on the extension
    for (name, value) in [
        (String::new(), verb_text.to_string()),
        ("MUIVerb".to_string(), verb_text.to_string()),
        ("Icon".to_string(), icon.to_string()),
    ] {
        writes.push(WriteSpec {
            path: format!("{}\\{}\\shell\\{}", cls, ext, verb_key),
            name,
            kind: winreg::REG_SZ,
            str_value: Some(value),
            bin_value: None,
        });
    }
    writes.push(WriteSpec {
        path: format!("{}\\{}\\shell\\{}\\command", cls, ext, verb_key),
        name: String::new(),
        kind: winreg::REG_SZ,
        str_value: Some(cmd.to_string()),
        bin_value: None,
    });
    // 4) exe-based Open-with entry (frozen build only — always true here)
    writes.push(WriteSpec {
        path: format!("{}\\Applications\\Twrp.exe", cls),
        name: String::new(),
        kind: winreg::REG_SZ,
        str_value: Some(APP_DESC.to_string()),
        bin_value: None,
    });
    writes.push(WriteSpec {
        path: format!("{}\\Applications\\Twrp.exe\\shell\\open\\command", cls),
        name: String::new(),
        kind: winreg::REG_SZ,
        str_value: Some(cmd.to_string()),
        bin_value: None,
    });
    writes.push(WriteSpec {
        path: format!("{}\\Applications\\Twrp.exe\\SupportedTypes", cls),
        name: ext.to_string(),
        kind: winreg::REG_NONE,
        str_value: None,
        bin_value: Some(Vec::new()),
    });

    for w in &writes {
        match winreg::create_key(hive, &w.path) {
            Ok(h) => {
                let res = if let Some(s) = &w.str_value {
                    winreg::set_value_sz(h, &w.name, s)
                } else {
                    winreg::set_value(h, &w.name, w.kind, w.bin_value.as_deref().unwrap_or(&[]))
                };
                winreg::close(h);
                if let Err(ex) = res {
                    emit(&format!("  [error] registry write failed: {}", ex));
                    return 1;
                }
            }
            Err(ex) => {
                emit(&format!("  [error] registry write failed: {}", ex));
                return 1;
            }
        }
    }

    emit(&format!(
        "  [registered] {} ({} Open with) [{}]",
        desc, ext, root_name
    ));
    emit(&format!("  command: {}", cmd));
    sh_change_notify();
    0
}

/// Remove exactly the keys _register_handler() wrote for one extension.
fn _unregister_handler(ext: &str, progid: &str, verb_key: &str, desc: &str) -> i32 {
    let cls = "Software\\Classes";
    let mut removed = 0usize;
    for hive in [winreg::HKEY_LOCAL_MACHINE, winreg::HKEY_CURRENT_USER] {
        if let Ok(h) = winreg::open_key(
            hive,
            &format!("{}\\{}\\OpenWithProgids", cls, ext),
            winreg::KEY_SET_VALUE,
        ) {
            if winreg::delete_value(h, progid).is_ok() { removed += 1; }
            winreg::close(h);
        }
        for p in [
            format!("{}\\{}\\shell\\{}\\command", cls, ext, verb_key),
            format!("{}\\{}\\shell\\{}", cls, ext, verb_key),
            format!("{}\\{}\\shell\\open\\command", cls, progid),
            format!("{}\\{}\\shell\\open", cls, progid),
            format!("{}\\{}\\shell", cls, progid),
            format!("{}\\{}\\DefaultIcon", cls, progid),
            format!("{}\\{}", cls, progid),
        ] {
            if winreg::delete_key(hive, &p).is_ok() { removed += 1; }
        }
        if let Ok(h) = winreg::open_key(
            hive,
            &format!("{}\\Applications\\Twrp.exe\\SupportedTypes", cls),
            winreg::KEY_SET_VALUE,
        ) {
            if winreg::delete_value(h, ext).is_ok() { removed += 1; }
            winreg::close(h);
        }
        for p in [
            format!("{}\\Applications\\Twrp.exe\\shell\\open\\command", cls),
            format!("{}\\Applications\\Twrp.exe\\shell\\open", cls),
            format!("{}\\Applications\\Twrp.exe\\shell", cls),
        ] {
            if winreg::delete_key(hive, &p).is_ok() { removed += 1; }
        }
        // only remove the Applications\Twrp.exe key if we own it
        if let Ok(h) =
            winreg::open_key(hive, &format!("{}\\Applications\\Twrp.exe", cls), winreg::KEY_WRITE)
        {
            let v = winreg::query_value_sz(h, "");
            winreg::close(h);
            if let Ok(v) = v {
                if v == IMG_DESC || v == VHDX_DESC || v == APP_DESC {
                    if winreg::delete_key(
                        hive,
                        &format!("{}\\Applications\\Twrp.exe\\SupportedTypes", cls),
                    )
                    .is_ok()
                    {
                        removed += 1;
                    }
                    if winreg::delete_key(hive, &format!("{}\\Applications\\Twrp.exe", cls)).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
    }

    emit(&format!(
        "  [unregistered] {} ({} Open with) - {} entrie(s) removed",
        desc, ext, removed
    ));
    sh_change_notify();
    0
}

/// Add ".img -> Open with -> WSA IMG Manager" plus a classic right-click verb.
pub fn register_img_handler(command: Option<&str>) -> i32 {
    _register_handler(
        ".img",
        IMG_PROGID,
        IMG_VERB_KEY,
        IMG_VERB_TEXT,
        IMG_DESC,
        &img_open_command(command),
        &_img_icon_path(),
    )
}

/// Remove exactly the keys register_img_handler() wrote (idempotent).
pub fn unregister_img_handler() -> i32 {
    _unregister_handler(".img", IMG_PROGID, IMG_VERB_KEY, IMG_DESC)
}

/// Add ".vhdx -> Open with -> WSA VHDX Manager" plus a right-click verb.
pub fn register_vhdx_handler(command: Option<&str>) -> i32 {
    _register_handler(
        ".vhdx",
        VHDX_PROGID,
        VHDX_VERB_KEY,
        VHDX_VERB_TEXT,
        VHDX_DESC,
        &vhdx_open_command(command),
        &_img_icon_path(),
    )
}

/// Remove exactly the keys register_vhdx_handler() wrote (idempotent).
pub fn unregister_vhdx_handler() -> i32 {
    _unregister_handler(".vhdx", VHDX_PROGID, VHDX_VERB_KEY, VHDX_DESC)
}

/// Register BOTH .img and .vhdx Open-with handlers (the --register flag).
pub fn register_handlers(command: Option<&str>) -> i32 {
    let rc = register_img_handler(command);
    rc | register_vhdx_handler(command)
}

/// Remove BOTH .img and .vhdx Open-with handlers (the --unregister flag).
pub fn unregister_handlers() -> i32 {
    let rc = unregister_img_handler();
    rc | unregister_vhdx_handler()
}

// --- --admin password gate (Python _require_admin_password) ---------------
/// True only when the entered password hashes to ADMIN_PASSWORD_SHA256.
pub fn _require_admin_password() -> bool {
    let expected = ADMIN_PASSWORD_SHA256;
    let env_pw = env::var("WSA_ADMIN_PASSWORD").unwrap_or_default();
    if !env_pw.is_empty() {
        if sha256_hex(env_pw.as_bytes()) == expected {
            println!("  Password accepted (WSA_ADMIN_PASSWORD).");
            let _ = io::stdout().flush();
            return true;
        }
        println!("  WSA_ADMIN_PASSWORD does not match - falling back to prompt.");
        let _ = io::stdout().flush();
    }
    for attempt in 1..=ADMIN_PASSWORD_ATTEMPTS {
        let entered = match read_password("Enter the password: ") {
            Ok(s) => s,
            Err(_) => {
                println!("\n  Password required for --admin. Aborted.");
                let _ = io::stdout().flush();
                return false;
            }
        };
        if sha256_hex(entered.as_bytes()) == expected {
            println!("  Password accepted. Admin module access granted.");
            let _ = io::stdout().flush();
            return true;
        }
        println!("  Wrong password ({}/{}).", attempt, ADMIN_PASSWORD_ATTEMPTS);
        let _ = io::stdout().flush();
    }
    println!("  Too many failed attempts - admin install cancelled.");
    let _ = io::stdout().flush();
    false
}

// --- hook modes / archive builders (Python 423-790) ----------------------
pub fn hook_mode(name: &str) -> Option<u32> {
    match name {
        "lspinit" => Some(0o100750),
        "magiskinit" => Some(0o100750),
        "wsainit" => Some(0o100777),
        POSTFSDATA_ARCNAME => Some(0o100644),
        PLAYSTORE_SH_ARCNAME => Some(0o100755),
        WEBDAVFS_ARCNAME => Some(0o100755),
        WEBDAVFS_SH_ARCNAME => Some(0o100755),
        _ => None,
    }
}

pub fn guess_mode(arcname: &str, data: &[u8]) -> u32 {
    let base = arcname.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_lowercase();
    if let Some(m) = hook_mode(arcname) { return m; }
    if base.ends_with(".sh") { return 0o100755; }
    if EXEC_NAMES.contains(&base.as_str()) { return 0o100755; }
    if data.len() >= 4 && data[..4] == [0x7f, b'E', b'L', b'F'] {
        if !base.contains(".so") { return 0o100755; }
    }
    0o100644
}

/// True when `data` decodes cleanly as UTF-8, i.e. the editor can take it.
pub fn _looks_like_text(data: &[u8]) -> bool {
    if data.is_empty() { return true; }
    if data.contains(&0u8) { return false; }
    std::str::from_utf8(data).is_ok()
}

/// (arcname, is_dir, full_path) under src_dir, directories first and
/// depth-ascending so archives built from it keep a valid entry order.
pub fn _walk_dir(src_dir: &str) -> Vec<(String, bool, String)> {
    let mut rows: Vec<(String, bool, String)> = Vec::new();
    let base = Path::new(src_dir);
    // os.walk top-down order
    fn walk(base: &Path, dirpath: &Path, rows: &mut Vec<(String, bool, String)>) {
        let rel = dirpath
            .strip_prefix(base)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let rel = if rel == "." { String::new() } else { rel };
        let mut dir_names: Vec<String> = Vec::new();
        let mut file_names: Vec<String> = Vec::new();
        if let Ok(rd) = fs::read_dir(dirpath) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let ft = e.file_type().ok();
                let is_dir_entry = ft.map(|t| t.is_dir()).unwrap_or(false);
                if is_dir_entry { dir_names.push(name); } else { file_names.push(name); }
            }
        }
        for name in dir_names {
            let full = dirpath.join(&name);
            let linked = fs::symlink_metadata(&full)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            let arc = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
            rows.push((arc, !linked, full.to_string_lossy().to_string()));
        }
        for name in file_names {
            let full = dirpath.join(&name);
            let arc = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
            rows.push((arc, false, full.to_string_lossy().to_string()));
        }
        // descend (followlinks=False: skip symlinked dirs)
        if let Ok(rd) = fs::read_dir(dirpath) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let full = dirpath.join(&name);
                let md = match fs::symlink_metadata(&full) { Ok(m) => m, Err(_) => continue };
                if md.file_type().is_symlink() { continue; }
                if md.is_dir() {
                    walk(base, &full, rows);
                }
            }
        }
    }
    walk(base, base, &mut rows);
    rows.sort_by(|a, b| {
        let ka = (if a.1 { 0u32 } else { 1u32 }, a.0.matches('/').count(), a.0.to_lowercase());
        let kb = (if b.1 { 0u32 } else { 1u32 }, b.0.matches('/').count(), b.0.to_lowercase());
        ka.cmp(&kb)
    });
    rows
}

/// Symlink target, whether the OS gave us a real link or a plain file.
pub fn _read_link_target(full: &str) -> String {
    if let Ok(t) = fs::read_link(full) {
        return t.to_string_lossy().to_string();
    }
    if let Ok(bytes) = fs::read(full) {
        return String::from_utf8_lossy(&bytes).to_string();
    }
    String::new()
}

/// Link target when this row must be written as a symlink, else None.
pub fn _symlink_target(full: &str, arcname: &str, orig_modes: &HashMap<String, u32>) -> Option<String> {
    let mode = orig_modes.get(arcname).copied();
    let mut is_link = mode.map(|m| (m & 0o170000) == 0o120000).unwrap_or(false);
    if fs::symlink_metadata(full).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        is_link = true;
    }
    if is_link { Some(_read_link_target(full)) } else { None }
}

/// Permission bits: keep the original when we have one, else guess.
pub fn _file_perms(arcname: &str, data: &[u8], orig_modes: &HashMap<String, u32>) -> u32 {
    if let Some(mode) = orig_modes.get(arcname) {
        if mode & 0o7777 != 0 { return mode & 0o7777; }
    }
    guess_mode(arcname, data) & 0o7777
}

/// Rebuild a cpio archive from an edited tree, entirely in memory.
pub fn build_cpio_from_dir(src_dir: &str, orig_modes: &HashMap<String, u32>) -> Vec<u8> {
    let mut parts: Vec<u8> = Vec::new();
    for (arcname, is_dir, full) in _walk_dir(src_dir) {
        let mode = orig_modes.get(&arcname).copied();
        if is_dir {
            let perms = match mode {
                Some(m) if (m & 0o170000) == 0o040000 => m & 0o7777,
                _ => 0o0755,
            };
            parts.extend_from_slice(&CpioUtils::build_entry(&arcname, b"", 0o040000 | perms, 0, 0, 1, 0));
            continue;
        }
        if let Some(target) = _symlink_target(&full, &arcname, orig_modes) {
            parts.extend_from_slice(&CpioUtils::build_entry(
                &arcname,
                target.as_bytes(),
                0o120777,
                0,
                0,
                1,
                0,
            ));
            continue;
        }
        let data = fs::read(&full).unwrap_or_default();
        parts.extend_from_slice(&CpioUtils::build_entry(
            &arcname,
            &data,
            0o100000 | _file_perms(&arcname, &data, orig_modes),
            0,
            0,
            1,
            0,
        ));
    }
    parts.extend_from_slice(&CpioUtils::trailer_entry());
    parts
}

/// Rebuild a zip archive from an edited tree.
pub fn build_zip_from_dir(src_dir: &str, orig_modes: &HashMap<String, u32>) -> Vec<u8> {
    let mut entries: Vec<(String, u32, Vec<u8>)> = Vec::new();
    for (arcname, is_dir, full) in _walk_dir(src_dir) {
        let mode = orig_modes.get(&arcname).copied();
        if is_dir {
            let ext_attr = match mode {
                Some(m) if (m & 0o170000) == 0o040000 => (0o040000 | (m & 0o7777)) << 16,
                _ => (0o040755u32 << 16) | 0x10,
            };
            entries.push((format!("{}/", arcname), ext_attr, Vec::new()));
            continue;
        }
        if let Some(target) = _symlink_target(&full, &arcname, orig_modes) {
            entries.push((arcname, 0o120777u32 << 16, target.into_bytes()));
            continue;
        }
        let data = fs::read(&full).unwrap_or_default();
        let perms = _file_perms(&arcname, &data, orig_modes);
        entries.push((arcname, (0o100000 | perms) << 16, data));
    }
    zip_build(&entries)
}

/// Rebuild an uncompressed tar archive from an edited tree.
pub fn build_tar_from_dir(src_dir: &str, orig_modes: &HashMap<String, u32>) -> Vec<u8> {
    let mut entries: Vec<TarEntryOut> = Vec::new();
    for (arcname, is_dir, full) in _walk_dir(src_dir) {
        let mode = orig_modes.get(&arcname).copied();
        if is_dir {
            let perms = match mode {
                Some(m) if (m & 0o170000) == 0o040000 => m & 0o7777,
                _ => 0o0755,
            };
            entries.push(TarEntryOut {
                name: arcname,
                typeflag: b'5',
                mode: perms,
                linkname: String::new(),
                data: Vec::new(),
            });
            continue;
        }
        if let Some(target) = _symlink_target(&full, &arcname, orig_modes) {
            entries.push(TarEntryOut {
                name: arcname,
                typeflag: b'2',
                mode: 0o0777,
                linkname: target,
                data: Vec::new(),
            });
            continue;
        }
        let data = fs::read(&full).unwrap_or_default();
        let perms = _file_perms(&arcname, &data, orig_modes);
        entries.push(TarEntryOut {
            name: arcname,
            typeflag: b'0',
            mode: perms,
            linkname: String::new(),
            data,
        });
    }
    tar_build(&entries)
}

/// Canonical boot script for the injected Magisk hook.
/// Single source of truth: hook injection (patch_postfsdata) and the
/// uninstall flow write exactly these bytes.
pub fn build_boot_script() -> Vec<u8> {
    let handler = r####"# --- TWRP uninstall handler (background) ---
(
    bmark "handler start"
    while [ "$(getprop sys.boot_completed)" != "1" ]; do sleep 1; done
    sleep 5
    EARLY_LOG="$(dirname "$0")/post-fs-data.log"
    PERSIST_LOG="/data/adb/lsp-boot.log"
    USER_LOG="/storage/emulated/0/WSA Installer/post-fs-data.log"
    printf "[%s] [Root] Android boot complete, copying log to user path\n" "$(date '+%Y-%m-%d %H:%M:%S')" >> "$EARLY_LOG" 2>/dev/null
    printf "[%s] [Root] Android boot complete, copying log to user path\n" "$(date '+%Y-%m-%d %H:%M:%S')" 2>/dev/null >> "$PERSIST_LOG"
    mkdir -p "/storage/emulated/0/WSA Installer" 2>/dev/null
    cp -f "$PERSIST_LOG" "$USER_LOG" 2>/dev/null
    bmark "handler log copied"
    log_uninstall() {
        _line="$(printf "[%s] [User] %s" "$(date '+%Y-%m-%d %H:%M:%S')" "$1")"
        printf "%s\n" "$_line" >> "$EARLY_LOG" 2>/dev/null
        printf "%s\n" "$_line" 2>/dev/null >> "$PERSIST_LOG"
        printf "%s\n" "$_line" >> "$USER_LOG" 2>/dev/null
    }
    UNINSTALL_FILE="$(dirname "$0")/uninstall.txt"
    if [ -f "$UNINSTALL_FILE" ]; then
        log_uninstall "=== TWRP Uninstall start ==="
        while IFS= read -r PKG; do
            [ -z "$PKG" ] && continue
            log_uninstall "UNINSTALL: $PKG"
            if pm uninstall "$PKG" 2>/dev/null; then
                log_uninstall "  UNINSTALLED: $PKG"
            else
                log_uninstall "  FAILED: $PKG"
            fi
        done < "$UNINSTALL_FILE"
        rm -f "$UNINSTALL_FILE"
        log_uninstall "=== TWRP Uninstall complete ==="
    fi
) &
# --- end TWRP uninstall handler ---
"####;
    let launcher = r####"# --- wsa-playstore system-app helper (background) ---
WSA_PS="$(dirname "$0")/wsa-playstore.sh"
if [ -f "$WSA_PS" ]; then
    chmod 755 "$WSA_PS"
    ( "$WSA_PS" ) &
fi
# --- end wsa-playstore helper ---
# --- webdavfs drive mounts (background) ---
WD="$(dirname "$0")/webdavfs.sh"
if [ -f "$WD" ]; then
    chmod 755 "$WD"
    setsid sh "$WD" < /dev/null > /dev/null 2>&1 &
    bmark "webdavfs launcher fired"
fi
# --- end webdavfs helper ---
"####;
    let head = r####"#!/bin/sh
LOGFILE="$(dirname "$0")/post-fs-data.log"
PERSIST_LOG="/data/adb/lsp-boot.log"
BOOTMARK="/data/local/tmp/wd-boot.marker"
bmark() { mkdir -p /data/local/tmp 2>/dev/null; printf '%s\n' "$*" >> "$BOOTMARK" 2>/dev/null; chmod 666 "$BOOTMARK" 2>/dev/null; }
log() {
    _line="$(printf "[%s] [Root] %s" "$(date '+%Y-%m-%d %H:%M:%S')" "$1")"
    printf "%s\n" "$_line" >> "$LOGFILE"
    printf "%s\n" "$_line" 2>/dev/null >> "$PERSIST_LOG"
}
bmark "boot script start pid=$$"
"####;
    let tail = r####"bmark "handler+launcher spawned"
if [ ! -d /data/adb ]; then
    mkdir -m 700 /data/adb
    chcon u:object_r:adb_data_file:s0 /data/adb
    log "Created /data/adb"
fi
log "=== post-fs-data.sh start ==="
MAGISKTMP=/sbin
[ -d /sbin ] || MAGISKTMP=/debug_ramdisk
log "MAGISKTMP=$MAGISKTMP"
MAGISKBIN=/data/adb/magisk
if [ ! -d $MAGISKBIN ]; then
    mkdir -p -m 755 $MAGISKBIN
    chcon u:object_r:system_file:s0 $MAGISKBIN
    log "Created $MAGISKBIN"
fi
ABI=$(getprop ro.product.cpu.abi)
log "ABI=$ABI"
for file in busybox magiskpolicy magiskboot magiskinit; do
    [ -x "$MAGISKBIN/$file" ] || {
        unzip -d $MAGISKBIN -oj $MAGISKTMP/stub.apk "lib/$ABI/lib$file.so"
        mv $MAGISKBIN/lib$file.so $MAGISKBIN/$file
        chmod 755 "$MAGISKBIN/$file"
        log "Extracted $file"
    }
done
for file in util_functions.sh boot_patch.sh; do
    [ -x "$MAGISKBIN/$file" ] || {
        unzip -d $MAGISKBIN -oj $MAGISKTMP/stub.apk "assets/$file"
        chmod 755 "$MAGISKBIN/$file"
        log "Extracted $file"
    }
done
for file in "$MAGISKTMP"/*; do
    if echo "$file" | grep -Eq "lsp_.+\.img"; then
        foldername=$(basename "$file" .img)
        mkdir -p "$MAGISKTMP/$foldername"
        mount -t auto -o ro,loop "$file" "$MAGISKTMP/$foldername"
        log "Mounted $file -> $MAGISKTMP/$foldername"
        "$MAGISKTMP/$foldername/post-fs-data.sh" &
    fi
done
wait
log "All post-fs-data.sh scripts completed"
for file in "$MAGISKTMP"/*; do
    if echo "$file" | grep -Eq "lsp_.+\.img"; then
        foldername=$(basename "$file" .img)
        umount "$MAGISKTMP/$foldername"
        log "Unmounted $MAGISKTMP/$foldername"
        rm -rf "${MAGISKTMP:?}/${foldername:?}"
        rm -f "$file"
    fi
done
log "Cleanup complete"
log "=== post-fs-data.sh end ==="
bmark "boot script end"
"####;
    let mut script = String::new();
    script.push_str(head);
    script.push_str(handler);
    script.push_str(launcher);
    script.push_str(tail);
    script.into_bytes()
}

/// Upgrade any on-disk variant of the hook script to the canonical script.
pub fn patch_postfsdata(_base: &[u8]) -> Vec<u8> {
    build_boot_script()
}

// =========================================================================
// CpioUtils (Python 1532-2005)
// =========================================================================
pub struct CpioUtils;

#[derive(Clone, Copy, Debug)]
pub struct CpioHeader {
    pub namesize: usize,
    pub filesize: usize,
    pub mode: u32,
}

impl CpioUtils {
    pub const MAGIC: &'static [u8] = b"070701";
    pub const HEADER_SIZE: usize = 110;
    pub const TRAILER_NAME: &'static [u8] = b"TRAILER!!!\x00";
    pub const FLAG_TRUE: [&'static [u8]; 2] =
        [b"\"recovery_flag\": \"true\" ", b"\"recovery_flag\": \"True\" "];
    pub const FLAG_FALSE: [&'static [u8]; 2] =
        [b"\"recovery_flag\": \"false\"", b"\"recovery_flag\": \"False\""];

    pub fn build_entry(
        name: &str,
        data: &[u8],
        mode: u32,
        uid: u32,
        gid: u32,
        nlink: u32,
        mtime: u32,
    ) -> Vec<u8> {
        let mut name_b = name.as_bytes().to_vec();
        if !name_b.ends_with(&[0u8]) { name_b.push(0u8); }
        let namesize = name_b.len();
        let filesize = data.len();
        let mut header: Vec<u8> = Vec::with_capacity(110);
        header.extend_from_slice(CpioUtils::MAGIC);
        for v in [0u32, mode, uid, gid, nlink, mtime, filesize as u32] {
            header.extend_from_slice(format!("{:08x}", v).as_bytes());
        }
        for _ in 0..4 { header.extend_from_slice(b"00000000"); }
        header.extend_from_slice(format!("{:08x}", namesize).as_bytes());
        header.extend_from_slice(b"00000000");
        let pad1 = (4 - ((header.len() + namesize) % 4)) % 4;
        let pad2 = (4 - (filesize % 4)) % 4;
        let mut out = header;
        out.extend_from_slice(&name_b);
        out.extend_from_slice(&vec![0u8; pad1]);
        out.extend_from_slice(data);
        out.extend_from_slice(&vec![0u8; pad2]);
        out
    }

    pub fn trailer_entry() -> Vec<u8> {
        CpioUtils::build_entry("TRAILER!!!", b"", 0, 0, 0, 0, 0)
    }

    pub fn parse_header(header: &[u8]) -> Option<CpioHeader> {
        if header.len() < 110 || &header[..6] != CpioUtils::MAGIC { return None; }
        let hex_field = |sl: &[u8]| -> usize {
            std::str::from_utf8(sl).ok().and_then(|s| usize::from_str_radix(s, 16).ok()).unwrap_or(0)
        };
        let namesize = hex_field(&header[94..102]);
        let filesize = hex_field(&header[54..62]);
        let mode = hex_field(&header[14..22]) as u32;
        Some(CpioHeader { namesize, filesize, mode })
    }

    /// [(name, data_start, filesize, header_pos)] for every entry.
    pub fn scan_entries(archive_path: &str) -> Vec<(String, usize, usize, usize)> {
        _debug(&format!("scan_entries({})", file_name_of(archive_path)));
        let mut entries: Vec<(String, usize, usize, usize)> = Vec::new();
        let f = match fs::File::open(archive_path) { Ok(f) => f, Err(_) => return entries };
        let mut f = io::BufReader::new(f);
        loop {
            let mut pos = f.stream_position().unwrap_or(0) as usize;
            let mut header = [0u8; 110];
            if f.read_exact(&mut header).is_err() { break; }
            let fields = match CpioUtils::parse_header(&header) { Some(x) => x, None => break };
            let mut raw_name = vec![0u8; fields.namesize];
            if f.read_exact(&mut raw_name).is_err() { break; }
            let trimmed: Vec<u8> = raw_name.iter().cloned().take_while(|b| *b != 0).collect();
            if trimmed == b"TRAILER!!!" { break; }
            let name = String::from_utf8_lossy(&trimmed).to_string();
            let mut data_start = f.stream_position().unwrap_or(0) as usize;
            let pad = (4 - (data_start % 4)) % 4;
            data_start += pad;
            let _ = pos;
            pos = data_start;
            entries.push((name, data_start, fields.filesize, {
                // header position: data_start - pad - namesize - 110
                data_start - pad - fields.namesize - 110
            }));
            let _ = pos;
            let skip = data_start + fields.filesize;
            let _ = f.seek(SeekFrom::Start(skip as u64));
            let pad2 = (4 - (fields.filesize % 4)) % 4;
            if pad2 > 0 {
                let mut discard = vec![0u8; pad2];
                if f.read_exact(&mut discard).is_err() { break; }
            }
        }
        _debug(&format!("scan_entries: found {} entries", entries.len()));
        for (name, _ds, sz, _hp) in &entries {
            _debug(&format!("  {} ({:?} bytes)", name, sz));
        }
        entries
    }

    pub fn read_file(archive_path: &str, entry_name: &str) -> Option<Vec<u8>> {
        _debug(&format!("read_file({}, {})", file_name_of(archive_path), entry_name));
        let f = fs::File::open(archive_path).ok()?;
        let mut f = io::BufReader::new(f);
        loop {
            let pos = f.stream_position().ok()? as usize;
            let mut header = [0u8; 110];
            if f.read_exact(&mut header).is_err() { return None; }
            let fields = CpioUtils::parse_header(&header)?;
            let mut raw_name = vec![0u8; fields.namesize];
            if f.read_exact(&mut raw_name).is_err() { return None; }
            let trimmed: Vec<u8> = raw_name.iter().cloned().take_while(|b| *b != 0).collect();
            if trimmed == b"TRAILER!!!" { return None; }
            let name = String::from_utf8_lossy(&trimmed).to_string();
            let mut data_start = f.stream_position().ok()? as usize;
            let pad = (4 - (data_start % 4)) % 4;
            data_start += pad;
            if name == entry_name {
                let _ = f.seek(SeekFrom::Start(data_start as u64));
                let mut data = vec![0u8; fields.filesize];
                f.read_exact(&mut data).ok()?;
                _debug(&format!("read_file: found {} ({} bytes)", entry_name, data.len()));
                return Some(data);
            }
            let _ = pos;
            let _ = f.seek(SeekFrom::Start((data_start + fields.filesize) as u64));
            let pad2 = (4 - (fields.filesize % 4)) % 4;
            if pad2 > 0 {
                let mut discard = vec![0u8; pad2];
                if f.read_exact(&mut discard).is_err() { return None; }
            }
        }
    }

    pub fn has_file(archive_path: &str, entry_name: &str) -> bool {
        _debug(&format!("has_file({}, {})", file_name_of(archive_path), entry_name));
        let f = match fs::File::open(archive_path) { Ok(f) => f, Err(_) => return false };
        let mut f = io::BufReader::new(f);
        loop {
            let mut header = [0u8; 110];
            if f.read_exact(&mut header).is_err() { return false; }
            let fields = match CpioUtils::parse_header(&header) { Some(x) => x, None => return false };
            let mut raw_name = vec![0u8; fields.namesize];
            if f.read_exact(&mut raw_name).is_err() { return false; }
            let trimmed: Vec<u8> = raw_name.iter().cloned().take_while(|b| *b != 0).collect();
            if trimmed == b"TRAILER!!!" { return false; }
            let name = String::from_utf8_lossy(&trimmed).to_string();
            if name == entry_name {
                _debug("has_file: True");
                return true;
            }
            let mut data_start = f.stream_position().unwrap_or(0) as usize;
            let pad = (4 - (data_start % 4)) % 4;
            data_start += pad;
            let _ = f.seek(SeekFrom::Start((data_start + fields.filesize) as u64));
            let pad2 = (4 - (fields.filesize % 4)) % 4;
            if pad2 > 0 {
                let mut discard = vec![0u8; pad2];
                if f.read_exact(&mut discard).is_err() { return false; }
            }
        }
    }

    /// Permission-denied retry: stop WSA and retry once (Python _write_with_retry).
    fn write_with_retry<F: FnMut() -> io::Result<()>>(mut write_fn: F) -> io::Result<()> {
        match write_fn() {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if WSADetector::is_running() {
                    _log("Permission denied, stopping WSA...");
                    KillWSA::kill_all();
                    std::thread::sleep(Duration::from_secs(3));
                }
                write_fn()
            }
            Err(e) => Err(e),
        }
    }

    pub fn replace_bytes(archive_path: &str, old_bytes: &[u8], new_bytes: &[u8]) -> Result<usize, String> {
        _debug(&format!(
            "replace_bytes({} -> {})",
            debug_slice(old_bytes),
            debug_slice(new_bytes)
        ));
        if old_bytes.len() != new_bytes.len() {
            return Err(format!(
                "replacement must be same byte count: {} != {}",
                old_bytes.len(),
                new_bytes.len()
            ));
        }
        let data = fs::read(archive_path).map_err(|e| e.to_string())?;
        let count = count_occurrences(&data, old_bytes);
        _debug(&format!("replace_bytes: found {} occurrences", count));
        if count == 0 { return Ok(0); }
        let new_data = replace_first(&data, old_bytes, new_bytes);
        CpioUtils::write_with_retry(|| fs::write(archive_path, &new_data))?;
        Ok(count)
    }

    pub fn find_trailer_offset(archive_path: &str) -> usize {
        let data = fs::read(archive_path).unwrap_or_default();
        let trailer_name: &[u8] = b"TRAILER!!!\x00";
        let header_prefix = CpioUtils::MAGIC;
        let mut offset = 0usize;
        while offset < data.len() {
            if data[offset..offset + 6] == *header_prefix {
                let fields = match CpioUtils::parse_header(&data[offset..(offset + 110).min(data.len())]) {
                    Some(f) => f,
                    None => break,
                };
                let name_end = (offset + 110 + fields.namesize).min(data.len());
                let name_data = &data[offset + 110..name_end];
                if name_data.iter().cloned().take_while(|b| *b != 0).eq(trailer_name.iter().cloned().take_while(|b| *b != 0)) {
                    return offset;
                }
                let pad1 = (4 - ((110 + fields.namesize) % 4)) % 4;
                let data_start = offset + 110 + fields.namesize + pad1;
                let pad2 = (4 - (fields.filesize % 4)) % 4;
                offset = data_start + fields.filesize + pad2;
            } else {
                offset += 1;
            }
        }
        data.len()
    }

    pub fn add_file(archive_path: &str, arcname: &str, file_data: &[u8], mode: u32) {
        _debug(&format!("add_file({}, {} bytes)", arcname, file_data.len()));
        let trailer_offset = CpioUtils::find_trailer_offset(archive_path);
        let before_trailer = fs::read(archive_path).unwrap_or_default()[..trailer_offset].to_vec();
        let new_entry = CpioUtils::build_entry(arcname, file_data, mode, 0, 0, 1, 0);
        let trailer = CpioUtils::trailer_entry();
        let _ = CpioUtils::write_with_retry(|| {
            let mut out = Vec::with_capacity(before_trailer.len() + new_entry.len() + trailer.len());
            out.extend_from_slice(&before_trailer);
            out.extend_from_slice(&new_entry);
            out.extend_from_slice(&trailer);
            fs::write(archive_path, &out)
        });
    }

    pub fn add_symlink(archive_path: &str, link_name: &str, target: &str) {
        _debug(&format!("add_symlink({} -> {})", link_name, target));
        let trailer_offset = CpioUtils::find_trailer_offset(archive_path);
        let before_trailer = fs::read(archive_path).unwrap_or_default()[..trailer_offset].to_vec();
        let new_entry = CpioUtils::build_entry(link_name, target.as_bytes(), 0o120777, 0, 0, 1, 0);
        let trailer = CpioUtils::trailer_entry();
        let _ = CpioUtils::write_with_retry(|| {
            let mut out = Vec::new();
            out.extend_from_slice(&before_trailer);
            out.extend_from_slice(&new_entry);
            out.extend_from_slice(&trailer);
            fs::write(archive_path, &out)
        });
    }

    pub fn add_files(archive_path: &str, entries: &[(String, Vec<u8>, u32)]) {
        _debug(&format!("add_files: {} entries", entries.len()));
        for (arcname, data, _mode) in entries {
            _debug(&format!("  {} ({} bytes)", arcname, data.len()));
        }
        let trailer_offset = CpioUtils::find_trailer_offset(archive_path);
        let before_trailer = fs::read(archive_path).unwrap_or_default()[..trailer_offset].to_vec();
        let mut parts: Vec<Vec<u8>> = vec![before_trailer];
        for (arcname, file_data, mode) in entries {
            parts.push(CpioUtils::build_entry(arcname, file_data, *mode, 0, 0, 1, 0));
        }
        parts.push(CpioUtils::trailer_entry());
        let _ = CpioUtils::write_with_retry(|| {
            let mut out: Vec<u8> = Vec::new();
            for part in &parts { out.extend_from_slice(part); }
            fs::write(archive_path, &out)
        });
    }

    pub fn delete_file(archive_path: &str, entry_name: &str) {
        _debug(&format!("delete_file({})", entry_name));
        let entries = CpioUtils::scan_entries(archive_path);
        let data = fs::read(archive_path).unwrap_or_default();
        let mut parts: Vec<Vec<u8>> = Vec::new();
        for (name, data_start, filesize, header_pos) in &entries {
            if name == entry_name { continue; }
            let fields = match CpioUtils::parse_header(&data[*header_pos..(*header_pos + 110).min(data.len())]) {
                Some(f) => f,
                None => continue,
            };
            let _pad1 = (4 - ((110 + fields.namesize) % 4)) % 4;
            let entry_start = *header_pos;
            let mut entry_end = data_start + filesize;
            let pad2 = (4 - (filesize % 4)) % 4;
            entry_end += pad2;
            parts.push(data[entry_start..entry_end.min(data.len())].to_vec());
        }
        parts.push(CpioUtils::trailer_entry());
        let _ = CpioUtils::write_with_retry(|| {
            let mut out: Vec<u8> = Vec::new();
            for part in &parts { out.extend_from_slice(part); }
            fs::write(archive_path, &out)
        });
    }

    /// [(name, mode, data)] for every entry.
    pub fn read_all(archive_path: &str) -> Vec<(String, u32, Vec<u8>)> {
        let raw = fs::read(archive_path).unwrap_or_default();
        let mut out: Vec<(String, u32, Vec<u8>)> = Vec::new();
        for (name, data_start, filesize, header_pos) in CpioUtils::scan_entries(archive_path) {
            let fields = match CpioUtils::parse_header(&raw[header_pos..(header_pos + 110).min(raw.len())]) {
                Some(f) => f,
                None => continue,
            };
            let end = (data_start + filesize).min(raw.len());
            let start = data_start.min(raw.len());
            out.push((name, fields.mode, raw[start..end].to_vec()));
        }
        out
    }

    pub fn parent_dirs(arcname: &str) -> Vec<String> {
        let trimmed = arcname.trim_matches('/');
        let parts: Vec<&str> = trimmed.split('/').collect();
        let mut out: Vec<String> = Vec::new();
        for i in 1..parts.len() {
            out.push(parts[..i].join("/"));
        }
        out
    }

    /// Guarantee each dir exists as a cpio dir entry placed before all of
    /// its descendants. Returns true when the archive was rewritten.
    pub fn ensure_dir_entries(archive_path: &str, dirs: &[String], dir_mode: u32) -> bool {
        let dirs: Vec<String> = dirs
            .iter()
            .map(|d| d.trim_matches('/').to_string())
            .filter(|d| !d.is_empty())
            .collect();
        if dirs.is_empty() { return false; }
        let raw = fs::read(archive_path).unwrap_or_default();
        let mut chunks: Vec<(String, Vec<u8>)> = Vec::new();
        for (name, data_start, filesize, header_pos) in CpioUtils::scan_entries(archive_path) {
            let pad2 = (4 - (filesize % 4)) % 4;
            let end = (data_start + filesize + pad2).min(raw.len());
            chunks.push((name, raw[header_pos..end].to_vec()));
        }
        let names: Vec<String> = chunks.iter().map(|(n, _)| n.clone()).collect();
        let mut ordered = true;
        'check: for d in &dirs {
            match names.iter().position(|n| n == d) {
                None => { ordered = false; break 'check; }
                Some(di) => {
                    let prefix = format!("{}/", d);
                    for (i, n) in names.iter().enumerate() {
                        if n.starts_with(&prefix) && i < di {
                            ordered = false;
                            break 'check;
                        }
                    }
                }
            }
        }
        if ordered {
            _debug(&format!("ensure_dir_entries: {:?} already ordered", dirs));
            return false;
        }
        _debug(&format!("ensure_dir_entries: rebuilding for {:?}", dirs));
        let wanted: BTreeSet<&String> = dirs.iter().collect();
        let mut result: Vec<(String, Vec<u8>)> = chunks
            .iter()
            .filter(|(n, _)| !wanted.contains(n))
            .cloned()
            .collect();
        let mut sorted_dirs = dirs.clone();
        sorted_dirs.sort_by_key(|p| p.matches('/').count());
        for d in &sorted_dirs {
            let mut idx = result.len();
            for (i, (n, _c)) in result.iter().enumerate() {
                if n.starts_with(&format!("{}/", d)) {
                    idx = i;
                    break;
                }
            }
            let orig = chunks.iter().find(|(n, _)| n == d).map(|(_, c)| c.clone());
            let chunk = match orig {
                Some(c) => c,
                None => CpioUtils::build_entry(d, b"", dir_mode, 0, 0, 1, 0),
            };
            result.insert(idx, (d.clone(), chunk));
        }
        let _ = CpioUtils::write_with_retry(|| {
            let mut out: Vec<u8> = Vec::new();
            for (_n, c) in &result { out.extend_from_slice(c); }
            out.extend_from_slice(&CpioUtils::trailer_entry());
            fs::write(archive_path, &out)
        });
        true
    }

    /// [(name, mode, filesize)] for every entry.
    pub fn list_entries(archive_path: &str) -> Vec<(String, u32, usize)> {
        _debug(&format!("list_entries({})", file_name_of(archive_path)));
        let mut entries: Vec<(String, u32, usize)> = Vec::new();
        let f = match fs::File::open(archive_path) { Ok(f) => f, Err(_) => return entries };
        let mut f = io::BufReader::new(f);
        loop {
            let mut header = [0u8; 110];
            if f.read_exact(&mut header).is_err() { break; }
            let fields = match CpioUtils::parse_header(&header) { Some(x) => x, None => break };
            let mut raw_name = vec![0u8; fields.namesize];
            if f.read_exact(&mut raw_name).is_err() { break; }
            let trimmed: Vec<u8> = raw_name.iter().cloned().take_while(|b| *b != 0).collect();
            if trimmed == b"TRAILER!!!" { break; }
            let name = String::from_utf8_lossy(&trimmed).to_string();
            let mut data_start = f.stream_position().unwrap_or(0) as usize;
            let pad = (4 - (data_start % 4)) % 4;
            data_start += pad;
            entries.push((name, fields.mode, fields.filesize));
            let _ = f.seek(SeekFrom::Start((data_start + fields.filesize) as u64));
            let pad2 = (4 - (fields.filesize % 4)) % 4;
            if pad2 > 0 {
                let mut discard = vec![0u8; pad2];
                if f.read_exact(&mut discard).is_err() { break; }
            }
        }
        _debug(&format!("list_entries: found {} entries", entries.len()));
        entries
    }

    /// Replace an existing entry's payload (delete + add).
    pub fn overwrite_file(archive_path: &str, arcname: &str, file_data: &[u8], mode: Option<u32>) {
        _debug(&format!("overwrite_file({}, {} bytes)", arcname, file_data.len()));
        if CpioUtils::has_file(archive_path, arcname) {
            CpioUtils::delete_file(archive_path, arcname);
        }
        let mode = match mode {
            Some(m) => m,
            None => guess_mode(arcname, file_data),
        };
        CpioUtils::add_file(archive_path, arcname, file_data, mode);
    }

    /// Drop one entry and every descendant under arcname/. Returns count.
    pub fn delete_tree(archive_path: &str, arcname: &str) -> usize {
        let arcname = arcname.trim_matches('/');
        let prefix = format!("{}/", arcname);
        _debug(&format!("delete_tree({})", arcname));
        let entries = CpioUtils::scan_entries(archive_path);
        let victims: BTreeSet<String> = entries
            .iter()
            .map(|(name, _, _, _)| name.clone())
            .filter(|name| name == arcname || name.starts_with(&prefix))
            .collect();
        if victims.is_empty() {
            _debug(&format!("delete_tree({}): nothing to remove", arcname));
            return 0;
        }
        let data = fs::read(archive_path).unwrap_or_default();
        let mut parts: Vec<Vec<u8>> = Vec::new();
        for (name, data_start, filesize, header_pos) in &entries {
            if victims.contains(name) { continue; }
            let mut entry_end = data_start + filesize;
            let pad2 = (4 - (filesize % 4)) % 4;
            entry_end += pad2;
            parts.push(data[*header_pos..entry_end.min(data.len())].to_vec());
        }
        parts.push(CpioUtils::trailer_entry());
        let _ = CpioUtils::write_with_retry(|| {
            let mut out: Vec<u8> = Vec::new();
            for part in &parts { out.extend_from_slice(part); }
            fs::write(archive_path, &out)
        });
        _debug(&format!("delete_tree({}): removed {} entries", arcname, victims.len()));
        victims.len()
    }

    /// Move an entry, carrying its whole subtree when it is a folder.
    pub fn rename_entry(archive_path: &str, old: &str, new: &str) -> Result<bool, String> {
        let old = old.trim_matches('/');
        let new = new.trim_matches('/');
        _debug(&format!("rename_entry({} -> {})", old, new));
        if old.is_empty() || new.is_empty() || old == new { return Ok(false); }
        let modes: BTreeMap<String, u32> = CpioUtils::list_entries(archive_path)
            .into_iter()
            .map(|(n, m, _s)| (n, m))
            .collect();
        if !modes.contains_key(old) {
            return Err(format!("not found in image: {}", old));
        }
        if modes.keys().any(|name| name == new || name.starts_with(&format!("{}/", new))) {
            return Err(format!("already exists: {}", new));
        }
        let is_dir = modes.keys().any(|name| name.starts_with(&format!("{}/", old)));
        let prefix = format!("{}/", old);
        let mut moved: Vec<(String, Vec<u8>, u32)> = Vec::new();
        for (name, mode, _size) in CpioUtils::list_entries(archive_path) {
            let dest = if name == old {
                new.to_string()
            } else if is_dir && name.starts_with(&prefix) {
                format!("{}/{}", new, &name[prefix.len()..])
            } else {
                continue;
            };
            let payload = CpioUtils::read_file(archive_path, &name).unwrap_or_default();
            moved.push((dest, payload, mode));
        }
        if moved.is_empty() {
            return Err(format!("not found in image: {}", old));
        }
        CpioUtils::delete_tree(archive_path, old);
        CpioUtils::add_files(archive_path, &moved);
        let mut dirs = CpioUtils::parent_dirs(new);
        if is_dir { dirs.push(new.to_string()); }
        let mut uniq: BTreeSet<String> = dirs.into_iter().collect();
        let uniq_vec: Vec<String> = uniq.iter().cloned().collect();
        uniq.clear();
        CpioUtils::ensure_dir_entries(archive_path, &uniq_vec, 0o040755);
        _debug(&format!("rename_entry: moved {} entries", moved.len()));
        Ok(true)
    }

    /// Write entries out to dest_dir; names=None extracts everything.
    pub fn extract_to(archive_path: &str, dest_dir: &str, names: Option<&[String]>) -> usize {
        let wanted: Option<BTreeSet<String>> = names.map(|ns| {
            ns.iter().map(|n| n.trim_matches('/').to_string()).collect()
        });
        _debug(&format!(
            "extract_to({}, names={:?})",
            dest_dir,
            wanted.as_ref().map(|w| w.len())
        ));
        let _ = fs::create_dir_all(dest_dir);
        let mut count = 0usize;
        for (name, mode, data) in CpioUtils::read_all(archive_path) {
            let bare = name.trim_matches('/').to_string();
            if bare.is_empty() || bare == "." || bare == ".." || bare == "TRAILER!!!" { continue; }
            if let Some(w) = &wanted {
                let hit = w.iter().any(|x| &bare == x || bare.starts_with(&format!("{}/", x)));
                if !hit { continue; }
            }
            let mut target = PathBuf::from(dest_dir);
            for part in bare.split('/') { target.push(part); }
            let parent = target
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from(dest_dir));
            let kind = mode & 0o170000;
            if kind == 0o040000 {
                let _ = fs::create_dir_all(&target);
                continue;
            }
            let _ = fs::create_dir_all(&parent);
            if kind == 0o120000 {
                if fs::symlink_metadata(&target).is_ok() {
                    let _ = fs::remove_file(&target);
                }
                let target_str = String::from_utf8_lossy(&data).to_string();
                #[cfg(windows)]
                {
                    use std::os::windows::fs::symlink_file;
                    if symlink_file(&target_str, &target).is_err() {
                        if let Ok(mut f) = fs::File::create(&target) {
                            let _ = f.write_all(&data);
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    if std::os::unix::fs::symlink(&target_str, &target).is_err() {
                        if let Ok(mut f) = fs::File::create(&target) {
                            let _ = f.write_all(&data);
                        }
                    }
                }
            } else {
                if let Ok(mut f) = fs::File::create(&target) {
                    let _ = f.write_all(&data);
                }
                let ro = (mode & 0o200) == 0;
                if let Ok(md) = fs::metadata(&target) {
                    let mut perms = md.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(ro);
                    let _ = fs::set_permissions(&target, perms);
                }
            }
            count += 1;
        }
        _debug(&format!("extract_to: wrote {} entries", count));
        count
    }
}

// --- small helpers used by CpioUtils / InitrdManager ----------------------
fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn debug_slice(b: &[u8]) -> String {
    let take = b.len().min(30);
    String::from_utf8_lossy(&b[..take]).to_string()
}

fn count_occurrences(hay: &[u8], needle: &[u8]) -> usize {
    if needle.is_empty() || hay.len() < needle.len() { return 0; }
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if &hay[i..i + needle.len()] == needle {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

fn replace_first(hay: &[u8], needle: &[u8], repl: &[u8]) -> Vec<u8> {
    if needle.is_empty() { return hay.to_vec(); }
    if let Some(pos) = hay.windows(needle.len()).position(|w| w == needle) {
        let mut out = Vec::with_capacity(hay.len() - needle.len() + repl.len());
        out.extend_from_slice(&hay[..pos]);
        out.extend_from_slice(repl);
        out.extend_from_slice(&hay[pos + needle.len()..]);
        out
    } else {
        hay.to_vec()
    }
}

// =========================================================================
// XML mini-parser (port of the xml.etree.ElementTree subset used here)
// =========================================================================
#[derive(Clone, Debug, PartialEq)]
pub struct XmlEl {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<XmlEl>,
}

impl XmlEl {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

fn xml_escape_attr(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// ET.tostring(el, encoding="unicode") equivalent (compact form).
pub fn xml_to_string(el: &XmlEl) -> String {
    let mut out = String::new();
    xml_write(el, &mut out);
    out
}

fn xml_write(el: &XmlEl, out: &mut String) {
    out.push('<');
    out.push_str(&el.tag);
    for (k, v) in &el.attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&xml_escape_attr(v));
        out.push('"');
    }
    if el.children.is_empty() {
        out.push_str(" />");
    } else {
        out.push('>');
        for c in &el.children { xml_write(c, out); }
        out.push_str("</");
        out.push_str(&el.tag);
        out.push('>');
    }
}

/// Minimal XML document parser: one root element, attributes, nesting.
pub fn xml_parse(text: &str) -> Result<XmlEl, String> {
    let b: Vec<char> = text.chars().collect();
    let mut pos = 0usize;
    fn skip_ws(s: &[char], pos: &mut usize) {
        while *pos < s.len() && s[*pos].is_whitespace() { *pos += 1; }
    }
    fn parse_el(s: &[char], pos: &mut usize) -> Result<XmlEl, String> {
        skip_ws(s, pos);
        if *pos >= s.len() || s[*pos] != '<' { return Err("expected '<'".into()); }
        *pos += 1;
        if *pos < s.len() && (s[*pos] == '?' || s[*pos] == '!') {
            // declaration / doctype / comment: skip to matching '>'
            while *pos < s.len() && s[*pos] != '>' { *pos += 1; }
            if *pos < s.len() { *pos += 1; }
            return parse_el(s, pos);
        }
        let mut tag = String::new();
        while *pos < s.len() && !s[*pos].is_whitespace() && s[*pos] != '>' && s[*pos] != '/' {
            tag.push(s[*pos]);
            *pos += 1;
        }
        if tag.is_empty() { return Err("empty tag".into()); }
        let mut attrs: Vec<(String, String)> = Vec::new();
        loop {
            skip_ws(s, pos);
            if *pos >= s.len() { return Err("unterminated tag".into()); }
            if s[*pos] == '>' {
                *pos += 1;
                break;
            }
            if s[*pos] == '/' {
                *pos += 1;
                if *pos < s.len() && s[*pos] == '>' { *pos += 1; }
                return Ok(XmlEl { tag, attrs, children: Vec::new() });
            }
            let mut key = String::new();
            while *pos < s.len() && s[*pos] != '=' && !s[*pos].is_whitespace() {
                key.push(s[*pos]);
                *pos += 1;
            }
            skip_ws(s, pos);
            if *pos >= s.len() || s[*pos] != '=' { return Err("expected '='".into()); }
            *pos += 1;
            skip_ws(s, pos);
            if *pos >= s.len() || (s[*pos] != '"' && s[*pos] != '\'') {
                return Err("expected quoted value".into());
            }
            let quote = s[*pos];
            *pos += 1;
            let mut val = String::new();
            while *pos < s.len() && s[*pos] != quote {
                if s[*pos] == '&' {
                    // unescape basic entities
                    let rest: String = s[*pos..(s.len()).min(*pos + 6)].iter().collect();
                    if let Some(r) = rest.strip_prefix("&amp;") { let _ = r; val.push('&'); *pos += 5; continue; }
                    if rest.starts_with("&lt;") { val.push('<'); *pos += 4; continue; }
                    if rest.starts_with("&gt;") { val.push('>'); *pos += 4; continue; }
                    if rest.starts_with("&quot;") { val.push('"'); *pos += 6; continue; }
                    if rest.starts_with("&apos;") { val.push('\''); *pos += 6; continue; }
                }
                val.push(s[*pos]);
                *pos += 1;
            }
            if *pos >= s.len() { return Err("unterminated value".into()); }
            *pos += 1; // closing quote
            attrs.push((key, val));
        }
        // children until </tag>
        let mut children: Vec<XmlEl> = Vec::new();
        loop {
            skip_ws(s, pos);
            if *pos >= s.len() { return Err(format!("unclosed <{}>", tag)); }
            if s[*pos] == '<' {
                if *pos + 1 < s.len() && s[*pos + 1] == '/' {
                    *pos += 2;
                    while *pos < s.len() && s[*pos] != '>' { *pos += 1; }
                    if *pos < s.len() { *pos += 1; }
                    break;
                }
                children.push(parse_el(s, pos)?);
            } else {
                // text content — not needed for these files, skip it
                while *pos < s.len() && s[*pos] != '<' { *pos += 1; }
            }
        }
        Ok(XmlEl { tag, attrs, children })
    }
    let root = parse_el(&b, &mut pos)?;
    Ok(root)
}

// =========================================================================
// ApkAnalyzer (Python 2007-2058)
// =========================================================================
pub struct ApkAnalyzer;

impl ApkAnalyzer {
    pub fn _run_aaptpp(args_list: &[String]) -> String {
        let aapt = resource_path("assets\\aaptpp.exe");
        if !Path::new(&aapt).exists() { return String::new(); }
        let mut cmd: Vec<String> = vec![aapt.clone()];
        cmd.extend_from_slice(args_list);
        match run_capture(&cmd, Some(10)) {
            Ok(r) => {
                let mut out: Vec<&str> = Vec::new();
                let mut skip_header = true;
                for line in r.stdout.lines() {
                    if skip_header {
                        if line.starts_with("===") || line.trim().is_empty() { continue; }
                        skip_header = false;
                    }
                    out.push(line);
                }
                out.join("\n").trim().to_string()
            }
            Err(e) => {
                _debug(&format!("_run_aaptpp error: {}", e));
                String::new()
            }
        }
    }

    pub fn get_package_name(apk_path: &str) -> String {
        _debug(&format!("ApkAnalyzer.get_package_name({})", file_name_of(apk_path)));
        let raw = ApkAnalyzer::_run_aaptpp(&["package".to_string(), apk_path.to_string()]);
        let pkg = if !raw.is_empty() {
            raw.lines().last().unwrap_or("").trim().to_string()
        } else { String::new() };
        if !pkg.is_empty() && pkg.contains('.') {
            _debug(&format!("  -> {}", pkg));
            return pkg;
        }
        let fallback = Path::new(apk_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        _debug(&format!("  -> fallback: {}", fallback));
        fallback
    }

    pub fn get_app_label(apk_path: &str) -> String {
        _debug(&format!("ApkAnalyzer.get_app_label({})", file_name_of(apk_path)));
        let raw = ApkAnalyzer::_run_aaptpp(&["app-name".to_string(), apk_path.to_string()]);
        let label = if !raw.is_empty() {
            raw.lines().last().unwrap_or("").trim().to_string()
        } else { String::new() };
        if !label.is_empty() {
            _debug(&format!("  -> {}", label));
            return label;
        }
        Path::new(apk_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    pub fn get_all_info(apk_path: &str) -> Vec<(String, String)> {
        _debug(&format!("ApkAnalyzer.get_all_info({})", file_name_of(apk_path)));
        let pkg = ApkAnalyzer::get_package_name(apk_path);
        let label = ApkAnalyzer::get_app_label(apk_path);
        vec![("package".to_string(), pkg), ("label".to_string(), label)]
    }
}

// =========================================================================
// InitrdManager (Python 2061-3145)
// =========================================================================
pub struct InitrdManager {
    pub path: String,
}

pub const HOOK_MODE_LIST: [(&str, u32); 7] = [
    ("lspinit", 0o100750),
    ("magiskinit", 0o100750),
    ("wsainit", 0o100777),
    (POSTFSDATA_ARCNAME, 0o100644),
    (PLAYSTORE_SH_ARCNAME, 0o100755),
    (WEBDAVFS_ARCNAME, 0o100755),
    (WEBDAVFS_SH_ARCNAME, 0o100755),
];

fn entry_set(archive_path: &str) -> BTreeSet<String> {
    CpioUtils::scan_entries(archive_path)
        .into_iter()
        .map(|(n, _, _, _)| n)
        .collect()
}

impl InitrdManager {
    pub fn new(initrd_path: &str) -> Self {
        _debug(&format!("InitrdManager({})", file_name_of(initrd_path)));
        Self { path: initrd_path.to_string() }
    }

    pub fn has_info_json(&self) -> bool {
        let result = CpioUtils::has_file(&self.path, "info.json");
        _debug(&format!("has_info_json() -> {}", result));
        result
    }

    pub fn read_info(&self) -> Option<Json> {
        _debug("read_info()");
        let data = CpioUtils::read_file(&self.path, "info.json")?;
        if data.is_empty() { return None; }
        let text = String::from_utf8_lossy(&data).to_string();
        match json_parse(&text) {
            Some(info) => {
                _debug(&format!("read_info: parsed"));
                Some(info)
            }
            None => {
                _debug("read_info: parse error");
                None
            }
        }
    }

    fn flag_from(raw: &Json) -> bool {
        match raw {
            Json::Str(s) => s.trim().to_lowercase() == "true",
            other => other.truthy(),
        }
    }

    pub fn get_recovery_flag(&self) -> bool {
        let info = match self.read_info() {
            Some(i) => i,
            None => {
                _debug("get_recovery_flag() -> False (no info)");
                return false;
            }
        };
        let raw = info.get("recovery_flag").cloned().unwrap_or(Json::Str("false".into()));
        let flag = InitrdManager::flag_from(&raw);
        _debug(&format!("get_recovery_flag() -> {}", flag));
        flag
    }

    pub fn set_recovery_flag(&self, value: bool) -> usize {
        _debug(&format!("set_recovery_flag({})", value));
        if value {
            for old in CpioUtils::FLAG_FALSE {
                for new in CpioUtils::FLAG_TRUE {
                    if let Ok(result) = CpioUtils::replace_bytes(&self.path, old, new) {
                        if result > 0 {
                            _debug(&format!("set_recovery_flag: {} replacements", result));
                            return result;
                        }
                    }
                }
            }
        } else {
            for old in CpioUtils::FLAG_TRUE {
                for new in CpioUtils::FLAG_FALSE {
                    if let Ok(result) = CpioUtils::replace_bytes(&self.path, old, new) {
                        if result > 0 {
                            _debug(&format!("set_recovery_flag: {} replacements", result));
                            return result;
                        }
                    }
                }
            }
        }
        _debug("set_recovery_flag: no pattern matched");
        // fallback: targeted rewrite of the recovery_flag value
        let data = match CpioUtils::read_file(&self.path, "info.json") {
            Some(d) => d,
            None => {
                _debug("set_recovery_flag fallback: no info.json");
                return 0;
            }
        };
        let wanted: &[u8] = if value { b"\"true\"" } else { b"\"false\"" };
        let (new_data, count) = flag_subn(&data, b"recovery_flag", wanted);
        if count == 0 || new_data == data {
            _debug("set_recovery_flag fallback: nothing to change");
            return 0;
        }
        let mut mode: Option<u32> = None;
        for (name, entry_mode, _size) in CpioUtils::list_entries(&self.path) {
            if name == "info.json" {
                mode = Some(entry_mode);
                break;
            }
        }
        CpioUtils::overwrite_file(&self.path, "info.json", &new_data, mode);
        _debug("set_recovery_flag fallback: info.json rewritten");
        1
    }

    pub fn get_twrp_support(&self) -> bool {
        let info = match self.read_info() {
            Some(i) => i,
            None => {
                _debug("get_twrp_support() -> False (no info)");
                return false;
            }
        };
        let raw = info.get("twrp_support").cloned().unwrap_or(Json::Str("false".into()));
        let flag = InitrdManager::flag_from(&raw);
        _debug(&format!("get_twrp_support() -> {}", flag));
        flag
    }

    /// Rewrite the twrp_support key inside info.json (targeted regex swap).
    pub fn set_twrp_support(&self, value: bool) -> usize {
        _debug(&format!("set_twrp_support({})", value));
        let data = match CpioUtils::read_file(&self.path, "info.json") {
            Some(d) => d,
            None => {
                _debug("set_twrp_support: no info.json");
                return 0;
            }
        };
        let wanted: &[u8] = if value { b"\"true\"" } else { b"\"false\"" };
        let (new_data, count) = flag_subn(&data, b"twrp_support", wanted);
        if count == 0 {
            _debug("set_twrp_support: twrp_support key not found");
            return 0;
        }
        if new_data == data {
            _debug("set_twrp_support: already in that state");
            return 0;
        }
        let mut mode: Option<u32> = None;
        for (name, entry_mode, _size) in CpioUtils::list_entries(&self.path) {
            if name == "info.json" {
                mode = Some(entry_mode);
                break;
            }
        }
        CpioUtils::overwrite_file(&self.path, "info.json", &new_data, mode);
        _debug("set_twrp_support: info.json rewritten");
        1
    }

    pub fn is_stock(&self) -> bool {
        let result = !self.has_info_json();
        _debug(&format!("is_stock() -> {}", result));
        result
    }

    pub fn twrp_missing(&self) -> Vec<String> {
        let entries = entry_set(&self.path);
        let mut missing: Vec<String> = Vec::new();
        for path in TWRP_REQUIRED_FILES {
            if !entries.contains(path.trim_matches('/')) {
                missing.push(path.to_string());
            }
        }
        for path in TWRP_REQUIRED_DIRS {
            let key = format!("{}/", path.trim_matches('/'));
            if !entries.iter().any(|n| n.starts_with(&key)) {
                missing.push(key);
            }
        }
        _debug(&format!("twrp_missing() -> {:?}", missing));
        missing
    }

    pub fn is_twrp_supported(&self) -> bool {
        let result = match self.read_info() {
            None => false,
            Some(info) => {
                let raw = info.get("twrp_support").cloned().unwrap_or(Json::Str("false".into()));
                InitrdManager::flag_from(&raw) && self.twrp_missing().is_empty()
            }
        };
        _debug(&format!("is_twrp_supported() -> {}", result));
        result
    }

    pub fn inject_from_7z(&self, seven_zip_path: &str) -> Result<(), String> {
        _debug(&format!("inject_from_7z({})", seven_zip_path));
        let rt = Runtime::new();
        let tmpdir = rt.inject_temp.clone();
        if Path::new(&tmpdir).exists() {
            let _ = fs::remove_dir_all(&tmpdir);
        }
        let _ = fs::create_dir_all(&tmpdir);
        let result = run_capture(
            &[
                rt.seven_zip.clone(),
                "x".to_string(),
                seven_zip_path.to_string(),
                format!("-o{}", tmpdir),
                "-y".to_string(),
            ],
            Some(30),
        );
        let mut entries_to_add: Vec<(String, Vec<u8>, u32)> = Vec::new();
        for (arcname, full) in walk_files(&tmpdir) {
            let data = fs::read(&full).unwrap_or_default();
            let mode = guess_mode(&arcname, &data);
            entries_to_add.push((arcname, data, mode));
        }
        let _ = result;
        if entries_to_add.is_empty() {
            let _ = fs::remove_dir_all(&tmpdir);
            return Err("TWRP archive is empty".to_string());
        }
        let existing = entry_set(&self.path);
        let mut new_entries: Vec<(String, Vec<u8>, u32)> = Vec::new();
        for (arcname, data, mode) in &entries_to_add {
            if existing.contains(arcname) {
                _debug(&format!("  Replacing existing: {}", arcname));
                CpioUtils::delete_file(&self.path, arcname);
            }
            new_entries.push((arcname.clone(), data.clone(), *mode));
        }
        if !new_entries.is_empty() {
            CpioUtils::add_files(&self.path, &new_entries);
        }
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        for (arcname, _d, _m) in &entries_to_add {
            for d in CpioUtils::parent_dirs(arcname) {
                dirs.insert(d);
            }
        }
        let dirs: Vec<String> = dirs.into_iter().collect();
        CpioUtils::ensure_dir_entries(&self.path, &dirs, 0o040755);
        _log(&format!("Injected {} files from 7z", entries_to_add.len()));
        let _ = fs::remove_dir_all(&tmpdir);
        Ok(())
    }

    fn _dest_join(&self, dest: &str, name: &str) -> String {
        let dest = dest.trim_matches('/');
        if !dest.is_empty() {
            format!("{}/{}", dest, name)
        } else {
            name.to_string()
        }
    }

    pub fn inject_file(&self, src_path: &str, dest: &str) {
        _debug(&format!("inject_file({}, dest={})", src_path, dest));
        let base = Path::new(src_path)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let arcname = self._dest_join(dest, &base);
        _debug(&format!("  arcname: {}", arcname));
        let data = fs::read(src_path).unwrap_or_default();
        let existing = entry_set(&self.path);
        if existing.contains(&arcname) {
            _debug(&format!("  Replacing existing: {}", arcname));
            CpioUtils::delete_file(&self.path, &arcname);
        }
        let mode = guess_mode(&arcname, &data);
        CpioUtils::add_file(&self.path, &arcname, &data, mode);
        CpioUtils::ensure_dir_entries(&self.path, &CpioUtils::parent_dirs(&arcname), 0o040755);
        _log(&format!(
            "Injected {} ({:,} bytes, {:o})",
            arcname,
            data.len(),
            mode & 0o7777
        ));
    }

    pub fn inject_folder(&self, src_folder: &str, dest: &str) {
        _debug(&format!("inject_folder({}, dest={})", src_folder, dest));
        let mut entries_to_add: Vec<(String, Vec<u8>, u32)> = Vec::new();
        for (rel, full) in walk_files(src_folder) {
            let arcname = self._dest_join(dest, &rel);
            let data = fs::read(&full).unwrap_or_default();
            let mode = guess_mode(&arcname, &data);
            entries_to_add.push((arcname, data, mode));
        }
        let existing = entry_set(&self.path);
        let mut new_entries: Vec<(String, Vec<u8>, u32)> = Vec::new();
        for (arcname, data, mode) in &entries_to_add {
            if existing.contains(arcname) {
                _debug(&format!("  Replacing existing: {}", arcname));
                CpioUtils::delete_file(&self.path, arcname);
            }
            new_entries.push((arcname.clone(), data.clone(), *mode));
        }
        if !new_entries.is_empty() {
            CpioUtils::add_files(&self.path, &new_entries);
        }
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        for (arcname, _d, _m) in &entries_to_add {
            for d in CpioUtils::parent_dirs(arcname) {
                dirs.insert(d);
            }
        }
        let dirs: Vec<String> = dirs.into_iter().collect();
        CpioUtils::ensure_dir_entries(&self.path, &dirs, 0o040755);
        _log(&format!("Injected {} files from folder", entries_to_add.len()));
    }

    pub fn inject_7z_with_patch(&self, seven_zip_path: &str, dest: &str) -> Result<(), String> {
        _debug(&format!("inject_7z_with_patch({}, dest={})", seven_zip_path, dest));
        let rt = Runtime::new();
        let tmpdir = rt.inject_temp.clone();
        if Path::new(&tmpdir).exists() {
            let _ = fs::remove_dir_all(&tmpdir);
        }
        let _ = fs::create_dir_all(&tmpdir);
        _debug(&format!("Extracting: {} -> {}", seven_zip_path, tmpdir));
        let result = run_capture(
            &[
                rt.seven_zip.clone(),
                "x".to_string(),
                seven_zip_path.to_string(),
                format!("-o{}", tmpdir),
                "-y".to_string(),
            ],
            Some(30),
        );
        match &result {
            Ok(r) if r.code != 0 => _debug(&format!("7z extract FAILED: {}", r.stderr)),
            Ok(_) => _debug("7z extract OK"),
            Err(e) => _debug(&format!("7z extract FAILED: {}", e)),
        }
        _debug("Temp folder contents:");
        for (rel, _is_dir, full) in _walk_dir(&tmpdir) {
            let fsize = fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
            _debug(&format!("  {} ({:,} bytes)", rel, fsize));
        }
        let patch_path = Path::new(&tmpdir).join("patch.json");
        if patch_path.exists() {
            _log("Reading patch.json");
            _debug(&format!("Path: {}", patch_path.to_string_lossy()));
            let patch_text = fs::read_to_string(&patch_path).unwrap_or_default();
            let patch = json_parse(&patch_text).ok_or("patch.json parse error")?;
            let items = match patch {
                Json::Arr(a) => a,
                _ => return Err("patch.json is not an array".to_string()),
            };
            let existing = entry_set(&self.path);
            let mut pick_items: Vec<&Json> = Vec::new();
            for item in &items {
                if item.get("pick").is_some() { pick_items.push(item); }
            }
            _log(&format!("Injecting {} entries", pick_items.len()));
            let mut entries_to_add: Vec<(String, Vec<u8>, u32)> = Vec::new();
            for item in pick_items {
                let pick = item.get("pick").and_then(|v| v.as_str()).unwrap_or("").trim_matches('/').to_string();
                let drop = item.get("drop").and_then(|v| v.as_str()).unwrap_or("").trim_matches('/').to_string();
                let pick_full = Path::new(&tmpdir).join(pick.replace('/', "\\"));
                _debug(&format!("  Processing: pick={}, drop={}", pick, drop));
                _debug(&format!("    Source: {}", pick_full.to_string_lossy()));
                if pick_full.is_dir() {
                    _debug("    Type: DIRECTORY");
                    for (rel, _is_dir, full) in _walk_dir(&pick_full.to_string_lossy()) {
                        let arcname = format!("{}/{}/{}", drop, pick, rel).trim_matches('/').to_string();
                        let data = fs::read(&full).unwrap_or_default();
                        let mode = guess_mode(&arcname, &data);
                        entries_to_add.push((arcname.clone(), data.clone(), mode));
                        _debug(&format!("      -> {} ({:,} bytes)", arcname, data.len()));
                    }
                } else if pick_full.is_file() {
                    let base = Path::new(&pick)
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let arcname = format!("{}/{}", drop, base).trim_matches('/').to_string();
                    let data = fs::read(&pick_full).unwrap_or_default();
                    let mode = guess_mode(&arcname, &data);
                    entries_to_add.push((arcname.clone(), data.clone(), mode));
                    _debug(&format!("    Type: FILE -> {} ({:,} bytes)", arcname, data.len()));
                } else {
                    _debug("    WARNING: source not found!");
                }
            }
            _debug(&format!("Total entries to inject: {}", entries_to_add.len()));
            let mut new_entries: Vec<(String, Vec<u8>, u32)> = Vec::new();
            for (arcname, data, mode) in &entries_to_add {
                if existing.contains(arcname) {
                    _debug(&format!("  Replacing existing: {}", arcname));
                    CpioUtils::delete_file(&self.path, arcname);
                }
                new_entries.push((arcname.clone(), data.clone(), *mode));
            }
            if !new_entries.is_empty() {
                CpioUtils::add_files(&self.path, &new_entries);
            }
            let mut dirs: BTreeSet<String> = BTreeSet::new();
            for (arcname, _d, _m) in &entries_to_add {
                for d in CpioUtils::parent_dirs(arcname) {
                    dirs.insert(d);
                }
            }
            let dirs: Vec<String> = dirs.into_iter().collect();
            CpioUtils::ensure_dir_entries(&self.path, &dirs, 0o040755);
            _log("Injection complete");
            let _ = fs::remove_dir_all(&tmpdir);
            Ok(())
        } else {
            let _ = fs::remove_dir_all(&tmpdir);
            _debug(&format!("Cleaning temp: {}", tmpdir));
            Err("TWRP archive has no patch.json — rejected".to_string())
        }
    }

    pub fn add_hook_infrastructure(&self) -> Result<bool, String> {
        _debug("add_hook_infrastructure()");
        let rt = Runtime::new();
        if !Path::new(&rt.asset_fix_7z).exists() {
            _debug(&format!("fix.7z not found: {}", rt.asset_fix_7z));
            return Ok(false);
        }
        let existing_entries = entry_set(&self.path);
        if existing_entries.contains(POSTFSDATA_ARCNAME) {
            let current = CpioUtils::read_file(&self.path, POSTFSDATA_ARCNAME);
            let fixed = patch_postfsdata(current.as_deref().unwrap_or(&[]));
            if Some(&fixed) != current.as_ref() {
                CpioUtils::delete_file(&self.path, POSTFSDATA_ARCNAME);
                let mode = guess_mode(POSTFSDATA_ARCNAME, &fixed);
                CpioUtils::add_file(&self.path, POSTFSDATA_ARCNAME, &fixed, mode);
                _log("Upgraded post-fs-data.sh to the debug version");
            }
            self.inject_wsa_playstore_sh();
            self.inject_webdavfs_files();
            _log("Magisk already installed, skipping hook infrastructure");
            return Ok(true);
        }
        let fix_temp = rt.fix_temp.clone();
        if Path::new(&fix_temp).exists() {
            let _ = fs::remove_dir_all(&fix_temp);
        }
        let _ = fs::create_dir_all(&fix_temp);
        let _ = run_capture(
            &[
                rt.seven_zip.clone(),
                "x".to_string(),
                rt.asset_fix_7z.clone(),
                format!("-o{}", fix_temp),
                "-y".to_string(),
            ],
            Some(30),
        );
        _log("Adding Magisk hook infrastructure");
        CpioUtils::delete_file(&self.path, "init");
        _log("  Deleted /init");
        let hook_dirs: Vec<String> = HOOK_DIRS.iter().map(|d| d.to_string()).collect();
        CpioUtils::ensure_dir_entries(&self.path, &hook_dirs, HOOK_DIR_MODE);
        let dirs_line: Vec<String> = HOOK_DIRS.iter().map(|d| format!("{}/", d)).collect();
        _log(&format!("  {} (dir entries)", dirs_line.join(" ")));
        let existing = entry_set(&self.path);
        let mut count = 0usize;
        for (arcname, _is_dir, full) in _walk_dir(&fix_temp) {
            if arcname == "init" {
                _debug(&format!("  Skipping {} from fix.7z (will create symlink)", arcname));
                continue;
            }
            if existing.contains(&arcname) {
                CpioUtils::delete_file(&self.path, &arcname);
            }
            let mut data = fs::read(&full).unwrap_or_default();
            if arcname == POSTFSDATA_ARCNAME {
                data = patch_postfsdata(&data);
            }
            let mode = guess_mode(&arcname, &data);
            CpioUtils::add_file(&self.path, &arcname, &data, mode);
            _log(&format!("  {} ({:,} bytes, {:o})", arcname, data.len(), mode & 0o7777));
            count += 1;
        }
        CpioUtils::ensure_dir_entries(&self.path, &hook_dirs, HOOK_DIR_MODE);
        CpioUtils::add_symlink(&self.path, "init", "lspinit");
        _log("  init -> lspinit (symlink)");
        count += 1;
        if !existing.contains(".backup") {
            CpioUtils::add_file(&self.path, ".backup", b"", 0o040755);
            _log("  .backup/ (empty dir)");
            count += 1;
        }
        _log(&format!("Injected {} files from fix.7z", count));
        self.inject_wsa_playstore_sh();
        self.inject_webdavfs_files();
        let _ = fs::remove_dir_all(&fix_temp);
        Ok(true)
    }

    /// Read-only audit of the installed hook. Empty list = everything correct.
    pub fn hook_issues(&self) -> Vec<String> {
        let mut issues: Vec<String> = Vec::new();
        let entries = CpioUtils::read_all(&self.path);
        let mut modes: BTreeMap<String, u32> = BTreeMap::new();
        let mut names: Vec<String> = Vec::new();
        let mut data_map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for (n, m, d) in &entries {
            modes.insert(n.clone(), *m);
            names.push(n.clone());
            data_map.insert(n.clone(), d.clone());
        }
        for d in HOOK_DIRS {
            match names.iter().position(|n| n == d) {
                None => {
                    issues.push(format!("missing directory entry: {}/", d));
                    continue;
                }
                Some(di) => {
                    let prefix = format!("{}/", d);
                    if names.iter().enumerate().any(|(i, n)| n.starts_with(&prefix) && i < di) {
                        issues.push(format!("directory entry out of order: {}/", d));
                    }
                }
            }
        }
        for (arcname, want) in HOOK_MODE_LIST {
            match modes.get(arcname) {
                None => {
                    issues.push(format!("missing entry: {}", arcname));
                }
                Some(m) => {
                    if *m != want {
                        issues.push(format!(
                            "wrong mode on {}: {:o} (expected {:o})",
                            arcname,
                            m & 0o7777,
                            want & 0o7777
                        ));
                    }
                }
            }
        }
        if let Some(d) = data_map.get(POSTFSDATA_ARCNAME) {
            if *d != patch_postfsdata(d) {
                issues.push(format!(
                    "{} not the debug boot script ({:,} bytes - old version, repair needed)",
                    POSTFSDATA_ARCNAME,
                    d.len()
                ));
            }
        }
        if let Some(d) = data_map.get(PLAYSTORE_SH_ARCNAME) {
            let want_ps = WSA_PLAYSTORE_SH.as_bytes();
            if d.as_slice() != want_ps {
                issues.push(format!(
                    "{} out of date ({:,} bytes vs {:,} - repair needed)",
                    PLAYSTORE_SH_ARCNAME,
                    d.len(),
                    want_ps.len()
                ));
            }
        }
        if let Some(d) = data_map.get(WEBDAVFS_SH_ARCNAME) {
            let want_wdsh = WEBDAVFS_SH.as_bytes();
            if d.as_slice() != want_wdsh {
                issues.push(format!(
                    "{} out of date ({:,} bytes vs {:,} - repair needed)",
                    WEBDAVFS_SH_ARCNAME,
                    d.len(),
                    want_wdsh.len()
                ));
            }
        }
        if !data_map.contains_key(WEBDAVFS_ARCNAME) && Path::new(&rt_asset_webdavfs()).exists() {
            issues.push(format!("missing entry: {}", WEBDAVFS_ARCNAME));
        }
        issues
    }

    /// Fix whatever hook_issues() reported. Safe to call repeatedly.
    pub fn repair_hook_infrastructure(&self) -> Vec<String> {
        let issues = self.hook_issues();
        if issues.is_empty() {
            _debug("repair_hook_infrastructure: nothing to fix");
            return issues;
        }
        _log("Repairing Magisk hook infrastructure");
        for (name, mode, data) in CpioUtils::read_all(&self.path) {
            let want = HOOK_MODE_LIST
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, m)| *m)
                .unwrap_or(mode);
            let fixed = if name == POSTFSDATA_ARCNAME { patch_postfsdata(&data) } else { data.clone() };
            if mode == want && fixed == data { continue; }
            CpioUtils::delete_file(&self.path, &name);
            CpioUtils::add_file(&self.path, &name, &fixed, want);
            if mode != want {
                _log(&format!("  {}: mode {:o} -> {:o}", name, mode & 0o7777, want & 0o7777));
            }
            if fixed != data {
                _log(&format!(
                    "  {}: {:,} -> {:,} bytes (debug boot script written)",
                    name,
                    data.len(),
                    fixed.len()
                ));
            }
        }
        if self.inject_wsa_playstore_sh() {
            _log(&format!("  {}: helper injected/updated", PLAYSTORE_SH_ARCNAME));
        }
        let wd_changed = self.inject_webdavfs_files();
        if wd_changed > 0 {
            _log(&format!("  webdavfs files injected/updated ({})", wd_changed));
        }
        let hook_dirs: Vec<String> = HOOK_DIRS.iter().map(|d| d.to_string()).collect();
        if CpioUtils::ensure_dir_entries(&self.path, &hook_dirs, HOOK_DIR_MODE) {
            let dirs_line: Vec<String> = HOOK_DIRS.iter().map(|d| format!("{}/", d)).collect();
            _log(&format!("  {}: directory entries inserted", dirs_line.join(" ")));
        }
        let remaining = self.hook_issues();
        if !remaining.is_empty() {
            _log("  WARNING: still incorrect after repair:");
            for issue in &remaining {
                _log(&format!("    {}", issue));
            }
        }
        issues
    }

    /// Force a full rebuild of the hook from fix.7z.
    pub fn override_hook_infrastructure(&self) -> bool {
        _debug("override_hook_infrastructure()");
        let mut names: Vec<String> = entry_set(&self.path).into_iter().collect();
        for target in [POSTFSDATA_ARCNAME, ".backup"] {
            if !names.iter().any(|n| n == target) { continue; }
            if names.iter().any(|n| n.starts_with(&format!("{}/", target))) {
                _debug(&format!("  keeping {} (has children)", target));
                continue;
            }
            CpioUtils::delete_file(&self.path, target);
            _log(&format!("  Removed existing {} (forcing rebuild)", target));
            names.retain(|n| n != target);
        }
        match self.add_hook_infrastructure() {
            Ok(true) => {}
            _ => {
                _log("Failed to rebuild Magisk hook!");
                return false;
            }
        }
        let remaining = self.hook_issues();
        if !remaining.is_empty() {
            _log("  WARNING: rebuild left problems:");
            for issue in &remaining {
                _log(&format!("    {}", issue));
            }
            return false;
        }
        true
    }
}

/// os.walk(...)-style files-only traversal (files list; symlinked dirs are
/// in dirnames in Python and are neither returned nor descended into).
fn walk_files(src_dir: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let base = Path::new(src_dir);
    fn walk(base: &Path, dirpath: &Path, out: &mut Vec<(String, String)>) {
        let rel = dirpath
            .strip_prefix(base)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let rel = if rel == "." { String::new() } else { rel };
        let mut entries: Vec<(String, PathBuf, fs::FileType)> = Vec::new();
        if let Ok(rd) = fs::read_dir(dirpath) {
            for e in rd.flatten() {
                if let Ok(ft) = e.file_type() {
                    entries.push((e.file_name().to_string_lossy().to_string(), e.path(), ft));
                }
            }
        }
        for (name, full, ft) in entries {
            if ft.is_symlink() {
                if fs::metadata(&full).map(|m| m.is_dir()).unwrap_or(false) {
                    continue; // symlinked dir: in dirnames for Python
                }
                let arc = if rel.is_empty() { name } else { format!("{}/{}", rel, name) };
                out.push((arc, full.to_string_lossy().to_string()));
            } else if ft.is_dir() {
                walk(base, &full, out);
            } else {
                let arc = if rel.is_empty() { name } else { format!("{}/{}", rel, name) };
                out.push((arc, full.to_string_lossy().to_string()));
            }
        }
    }
    walk(base, base, &mut out);
    out
}

fn rt_asset_webdavfs() -> String {
    resource_path("assets\\webdavfs-x86_64")
}

// --- InitrdManager: statics, permission XML generation (Python 2567-2751) -
impl InitrdManager {
    pub fn get_package_name_static(apk_path: &str) -> String {
        _debug(&format!("get_package_name({})", apk_path));
        let aapt = resource_path("assets\\aaptpp.exe");
        if Path::new(&aapt).exists() {
            let r = run_capture(&[aapt, "package".to_string(), apk_path.to_string()], Some(10));
            if let Ok(r) = r {
                let pkg = r.stdout.trim().to_string();
                if !pkg.is_empty() && pkg.contains('.') {
                    _debug(&format!("get_package_name: {}", pkg));
                    return pkg;
                }
            } else if let Err(e) = r {
                _debug(&format!("get_package_name aaptpp error: {}", e));
            }
        }
        let fallback = Path::new(apk_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        _debug(&format!("get_package_name fallback: {}", fallback));
        fallback
    }

    pub fn has_lsp_image(&self) -> bool {
        let result = CpioUtils::has_file(&self.path, &format!("overlay.d/sbin/{}", lsp_image_name()));
        _debug(&format!("has_lsp_image() -> {}", result));
        result
    }

    /// One <permissions> file with a <privapp-permissions> block per package.
    pub fn generate_privapp_xml_multi(pkg_perms: &BTreeMap<String, Vec<String>>) -> String {
        let mut lines: Vec<String> = vec![
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>".to_string(),
            "<permissions>".to_string(),
        ];
        for (pkg, perms) in pkg_perms {
            lines.push(format!("    <privapp-permissions package=\"{}\">", pkg));
            for perm in perms {
                lines.push(format!("        <permission name=\"{}\"/>", perm));
            }
            lines.push("    </privapp-permissions>".to_string());
        }
        lines.push("</permissions>".to_string());
        lines.join("\n")
    }

    /// One <exceptions> file with an <exception> block per package.
    pub fn generate_default_xml_multi(pkg_data: &BTreeMap<String, (Vec<String>, BTreeSet<String>)>) -> String {
        let mut lines: Vec<String> = vec![
            "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>".to_string(),
            "<exceptions>".to_string(),
        ];
        for (pkg, (runtime_perms, fixed_perms)) in pkg_data {
            lines.push(format!("    <exception package=\"{}\">", pkg));
            for perm in runtime_perms {
                let fixed = if fixed_perms.contains(perm) { "true" } else { "false" };
                lines.push(format!("        <permission name=\"{}\" fixed=\"{}\"/>", perm, fixed));
            }
            lines.push("    </exception>".to_string());
        }
        lines.push("</exceptions>".to_string());
        lines.join("\n")
    }

    pub fn generate_privapp_xml(package_name: &str, privapp_perms: &[String]) -> String {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        m.insert(package_name.to_string(), privapp_perms.to_vec());
        InitrdManager::generate_privapp_xml_multi(&m)
    }

    pub fn generate_default_xml(
        package_name: &str,
        runtime_perms: &[String],
        fixed_perms: Option<&[String]>,
    ) -> String {
        let mut m: BTreeMap<String, (Vec<String>, BTreeSet<String>)> = BTreeMap::new();
        let fixed: BTreeSet<String> = fixed_perms.map(|f| f.iter().cloned().collect()).unwrap_or_default();
        m.insert(package_name.to_string(), (runtime_perms.to_vec(), fixed));
        InitrdManager::generate_default_xml_multi(&m)
    }

    /// {package: profile} from an extracted image's permissions/*.json.
    pub fn _load_permission_profiles(extract_dir: &str) -> BTreeMap<String, Json> {
        let mut profiles: BTreeMap<String, Json> = BTreeMap::new();
        let perm_dir = Path::new(extract_dir).join("permissions");
        if !perm_dir.is_dir() { return profiles; }
        let mut names: Vec<String> = Vec::new();
        if let Ok(rd) = fs::read_dir(&perm_dir) {
            for e in rd.flatten() {
                names.push(e.file_name().to_string_lossy().to_string());
            }
        }
        names.sort();
        for name in names {
            if !name.ends_with(".json") { continue; }
            let text = fs::read_to_string(perm_dir.join(&name));
            match text {
                Ok(t) => {
                    if let Some(v) = json_parse(&t) {
                        profiles.insert(name[..name.len() - 5].to_string(), v);
                    } else {
                        _debug(&format!("  profile permissions/{} unreadable: parse error", name));
                    }
                }
                Err(exc) => {
                    _debug(&format!("  profile permissions/{} unreadable: {}", name, exc));
                }
            }
        }
        profiles
    }

    /// Top-level <tag package=...> elements we cannot derive ourselves.
    pub fn _foreign_blocks(xml_path: &str, decided_pkgs: &BTreeSet<String>, tag: &str) -> Vec<XmlEl> {
        let mut kept: Vec<XmlEl> = Vec::new();
        if !Path::new(xml_path).is_file() { return kept; }
        let text = match fs::read_to_string(xml_path) {
            Ok(t) => t,
            Err(exc) => {
                _debug(&format!(
                    "  {} unreadable ({}), rebuilding from profiles",
                    file_name_of(xml_path),
                    exc
                ));
                return kept;
            }
        };
        let root = match xml_parse(&text) {
            Ok(r) => r,
            Err(exc) => {
                _debug(&format!(
                    "  {} unreadable ({}), rebuilding from profiles",
                    file_name_of(xml_path),
                    exc
                ));
                return kept;
            }
        };
        for el in &root.children {
            let pkg = el.get("package").map(|s| s.to_string());
            if el.tag == tag {
                if let Some(pkg) = pkg {
                    if !decided_pkgs.contains(&pkg) {
                        kept.push(el.clone());
                    }
                }
            }
        }
        kept
    }

    /// Rebuild BOTH merged permission XMLs of one extracted module image.
    /// Returns ({privapp packages}, {exception packages}) now represented.
    pub fn regenerate_permission_xmls(
        extract_dir: &str,
        removed_pkgs: &[String],
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut profiles = InitrdManager::_load_permission_profiles(extract_dir);
        for gone in removed_pkgs {
            profiles.remove(gone);
        }
        let mut decided: BTreeSet<String> = profiles.keys().cloned().collect();
        for gone in removed_pkgs {
            decided.insert(gone.clone());
        }
        let mut priv_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut def_map: BTreeMap<String, (Vec<String>, BTreeSet<String>)> = BTreeMap::new();
        for (pkg, profile) in &profiles {
            let str_list = |key: &str| -> Vec<String> {
                match profile.get(key) {
                    Some(Json::Arr(a)) => a
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect(),
                    _ => Vec::new(),
                }
            };
            let priv_list = str_list("privapp_perms");
            let runtime = str_list("runtime_perms");
            let fixed: BTreeSet<String> = match profile.get("fixed_runtime_perms") {
                Some(Json::Arr(a)) => a
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect(),
                _ => BTreeSet::new(),
            };
            if !priv_list.is_empty() {
                priv_map.insert(pkg.clone(), priv_list);
            }
            if !runtime.is_empty() {
                def_map.insert(pkg.clone(), (runtime, fixed));
            }
        }

        // --- privapp XML ---
        let priv_path = Path::new(extract_dir)
            .join("system")
            .join("etc")
            .join("permissions")
            .join(lsp_priv_xml());
        let priv_path_str = priv_path.to_string_lossy().to_string();
        let priv_kept =
            InitrdManager::_foreign_blocks(&priv_path_str, &decided, "privapp-permissions");
        if !priv_map.is_empty() || !priv_kept.is_empty() {
            let _ = fs::create_dir_all(priv_path.parent().unwrap_or(Path::new(".")));
            let mut lines: Vec<String> = vec![
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>".to_string(),
                "<permissions>".to_string(),
            ];
            for el in &priv_kept {
                lines.push(format!("    {}", xml_to_string(el).trim_end()));
            }
            let generated = InitrdManager::generate_privapp_xml_multi(&priv_map);
            let gen_lines: Vec<&str> = generated.split('\n').collect();
            for l in gen_lines.iter().skip(2).take(gen_lines.len().saturating_sub(3)) {
                lines.push(l.to_string());
            }
            lines.push("</permissions>".to_string());
            let _ = fs::write(&priv_path, lines.join("\n"));
            let n_priv: usize = priv_map.values().map(|v| v.len()).sum();
            _debug(&format!(
                "  Generated {} ({} packages, {} perms)",
                lsp_priv_xml(),
                priv_map.len(),
                n_priv
            ));
        } else if priv_path.is_file() {
            let _ = fs::remove_file(&priv_path);
            _debug(&format!("  Removed {} (no packages left)", lsp_priv_xml()));
        }

        // --- default-permissions XML ---
        let def_path = Path::new(extract_dir)
            .join("system")
            .join("etc")
            .join("default-permissions")
            .join(lsp_def_xml());
        let def_path_str = def_path.to_string_lossy().to_string();
        let def_kept = InitrdManager::_foreign_blocks(&def_path_str, &decided, "exception");
        if !def_map.is_empty() || !def_kept.is_empty() {
            let _ = fs::create_dir_all(def_path.parent().unwrap_or(Path::new(".")));
            let mut lines: Vec<String> = vec![
                "<?xml version='1.0' encoding='utf-8' standalone='yes' ?>".to_string(),
                "<exceptions>".to_string(),
            ];
            for el in &def_kept {
                lines.push(format!("    {}", xml_to_string(el).trim_end()));
            }
            let generated = InitrdManager::generate_default_xml_multi(&def_map);
            let gen_lines: Vec<&str> = generated.split('\n').collect();
            for l in gen_lines.iter().skip(2).take(gen_lines.len().saturating_sub(3)) {
                lines.push(l.to_string());
            }
            lines.push("</exceptions>".to_string());
            let _ = fs::write(&def_path, lines.join("\n"));
            let n_def: usize = def_map.values().map(|v| v.0.len()).sum();
            _debug(&format!(
                "  Generated {} ({} packages, {} perms)",
                lsp_def_xml(),
                def_map.len(),
                n_def
            ));
        } else if def_path.is_file() {
            let _ = fs::remove_file(&def_path);
            _debug(&format!("  Removed {} (no packages left)", lsp_def_xml()));
        }

        (
            priv_map.keys().cloned().collect(),
            def_map.keys().cloned().collect(),
        )
    }

    /// Build the module image (EROFS) from APKs + permission profiles.
    pub fn create_lsp_image(
        &self,
        apk_paths: &[String],
        permission_profiles: Option<&BTreeMap<String, Json>>,
    ) -> Result<Vec<u8>, String> {
        _debug(&format!("create_lsp_image({} APKs)", apk_paths.len()));
        let profiles: BTreeMap<String, Json> =
            permission_profiles.cloned().unwrap_or_default();
        let rt = Runtime::new();
        let lsp_temp = lsp_temp(&rt);
        let lsp_temp = lsp_temp.to_string_lossy().to_string();
        if Path::new(&lsp_temp).exists() {
            let _ = fs::remove_dir_all(&lsp_temp);
        }
        let _ = fs::create_dir_all(&lsp_temp);
        let module_prop = format!(
            "id={}\nname={}\nversion=v1.0\nversionCode=1\nauthor=MR CYBER\ndescription={}\n",
            lsp_mod_id(),
            lsp_mod_name(),
            lsp_mod_desc()
        );
        let _ = fs::write(Path::new(&lsp_temp).join("module.prop"), module_prop);
        let post_fs_data = r####"#!/bin/sh
LOGFILE="/data/adb/module-post-fs-data.log"
log() { echo "[$(date '+%Y-%m-%d %H:%M:%S')] $1" | tee -a "$LOGFILE"; }
log "=== post-fs-data.sh start ==="
BASE="$(dirname "$0")"
NVBASE=/data/adb
MOD_UPDATE_DIRNAME=modules_update
MODULE_UPDATE_ROOT=$NVBASE/$MOD_UPDATE_DIRNAME
grep_prop() {
    dos2unix <"$2" | sed -n "s/^$1=//p" | head -n 1
}
MODID=$(grep_prop id "$BASE"/module.prop)
MOD_UPDATE_PATH=$MODULE_UPDATE_ROOT/$MODID
MOD_PATH=$NVBASE/modules/$MODID
log "MODID=$MODID"
log "BASE=$BASE"
log "MOD_PATH=$MOD_PATH"
log "MOD_UPDATE_PATH=$MOD_UPDATE_PATH"
mkdir -p -m 0755 "$MOD_PATH"
chcon u:object_r:system_file:s0 "$MOD_PATH"
log "Created MOD_PATH"
cp -dr --preserve=all "$BASE/module.prop" "$MOD_PATH"
chown root:root "$MOD_PATH/module.prop"
chmod 644 "$MOD_PATH/module.prop"
touch "$MOD_PATH/update"
log "Copied module.prop to MOD_PATH"
mkdir -p -m 0755 "$MOD_UPDATE_PATH"
chcon u:object_r:system_file:s0 "$MOD_UPDATE_PATH"
cp -dr --preserve=all "$BASE/module.prop" "$MOD_UPDATE_PATH"
chown root:root "$MOD_UPDATE_PATH/module.prop"
chmod 644 "$MOD_UPDATE_PATH/module.prop"
log "Copied module.prop to MOD_UPDATE_PATH"
cp -dr --preserve=all "$BASE/system" "$MOD_UPDATE_PATH"
find "$MOD_UPDATE_PATH/system" -type d -exec chmod 755 {} +
find "$MOD_UPDATE_PATH/system" -type f -exec chmod 644 {} +
find "$MOD_UPDATE_PATH/system" -type f -exec chown root:root {} +
log "Copied system/ to MOD_UPDATE_PATH"
if [ -f "$BASE/service.sh" ]; then
    cp -dr --preserve=all "$BASE/service.sh" "$MOD_UPDATE_PATH"
    chown root:root "$MOD_UPDATE_PATH/service.sh"
    chmod 755 "$MOD_UPDATE_PATH/service.sh"
    log "Copied service.sh to MOD_UPDATE_PATH"
fi
if [ -d "$BASE/permissions" ]; then
    cp -dr --preserve=all "$BASE/permissions" "$MOD_UPDATE_PATH"
    find "$MOD_UPDATE_PATH/permissions" -type f -exec chmod 644 {} +
    find "$MOD_UPDATE_PATH/permissions" -type f -exec chown root:root {} +
    log "Copied permissions/ to MOD_UPDATE_PATH"
fi
log "=== post-fs-data.sh end ==="
"####;
        let _ = fs::write(Path::new(&lsp_temp).join("post-fs-data.sh"), post_fs_data);
        _debug("  Injected post-fs-data.sh with logging");
        let service_sh = r####"#!/system/bin/sh
LOGFILE="$(dirname "$0")/service.log"
log() { echo "[$(date '+%Y-%m-%d %H:%M:%S')] $1" | tee -a "$LOGFILE"; }
log "=== service.sh start ==="
MODDIR=${0%/*}
PERM_DIR="$MODDIR/permissions"
log "MODDIR=$MODDIR"
log "PERM_DIR=$PERM_DIR"

while [ "$(getprop sys.boot_completed)" != "1" ]; do sleep 1; done
sleep 3
log "Boot completed, processing profiles..."

COUNT=0
GRANTED=0
ENABLED=0
for profile in "$PERM_DIR"/*.json; do
    [ -f "$profile" ] || continue
    PKG=$(basename "$profile" .json)
    COUNT=$((COUNT + 1))
    log "--- Processing: $PKG ---"

    if ! pm list packages 2>/dev/null | grep -q "package:$PKG"; then
        log "SKIP: $PKG not installed"
        continue
    fi
    log "FOUND: $PKG is installed"

    log "Granting runtime permissions..."
    grep -o '"android\.[^"]*"' "$profile" | tr -d '"' | while read perm; do
        if pm grant "$PKG" "$perm" 2>/dev/null; then
            log "  GRANTED: $perm"
        else
            log "  SKIP: $perm (already granted or not applicable)"
        fi
        GRANTED=$((GRANTED + 1))
    done

    if grep -q '"hide_disable": *true' "$profile"; then
        if pm enable "$PKG" 2>/dev/null; then
            log "ENABLED: $PKG"
            ENABLED=$((ENABLED + 1))
        else
            log "ENABLE SKIP: $PKG (already enabled)"
        fi
    fi

    if magisk resetprop -n "persist.sys.priapp.$PKG" "1" 2>/dev/null; then
        log "RESETPROP: persist.sys.priapp.$PKG=1"
    else
        log "RESETPROP SKIP: $PKG (magisk not available)"
    fi

    log "--- Done: $PKG ---"
done

log "Summary: profiles=$COUNT granted=$GRANTED enabled=$ENABLED"
log "=== service.sh end ==="
"####;
        let _ = fs::write(Path::new(&lsp_temp).join("service.sh"), service_sh);
        _debug("  Injected service.sh with logging");

        for apk_path in apk_paths {
            let pkg = ApkAnalyzer::get_package_name(apk_path);
            let dest_dir = Path::new(&lsp_temp).join("system").join("priv-app").join(&pkg);
            let _ = fs::create_dir_all(&dest_dir);
            let base = Path::new(apk_path)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let _ = fs::copy(apk_path, dest_dir.join(&base));
            _debug(&format!("  Added: system/priv-app/{}/{}", pkg, base));
            if let Some(profile) = profiles.get(&pkg) {
                let perm_dir = Path::new(&lsp_temp).join("permissions");
                let _ = fs::create_dir_all(&perm_dir);
                let _ = fs::write(
                    perm_dir.join(format!("{}.json", pkg)),
                    json_dump(profile, 2),
                );
                _debug(&format!("  Saved profile: permissions/{}.json", pkg));
            }
        }

        // one merged XML per type: a block for EVERY package above
        InitrdManager::regenerate_permission_xmls(&lsp_temp, &[]);

        let image_path = Path::new(&rt.inject_temp).join(lsp_image_name());
        let image_path = image_path.to_string_lossy().to_string();
        let result = run_capture(
            &[
                rt.img_creater.clone(),
                "-zlz4hc,9".to_string(),
                image_path.clone(),
                lsp_temp.clone(),
            ],
            Some(60),
        );
        match result {
            Ok(r) if r.code != 0 => {
                let _ = fs::remove_dir_all(&lsp_temp);
                return Err(format!("img-creater failed: {}", r.stderr));
            }
            Ok(_) => {}
            Err(e) => {
                let _ = fs::remove_dir_all(&lsp_temp);
                return Err(format!("img-creater failed: {}", e));
            }
        }
        let image_data = fs::read(&image_path).unwrap_or_default();
        _debug(&format!("EROFS image: {:,} bytes", image_data.len()));
        let _ = fs::remove_dir_all(&lsp_temp);
        Ok(image_data)
    }

    pub fn extract_lsp_image(&self) -> Option<String> {
        _debug("extract_lsp_image()");
        let rt = Runtime::new();
        let lsp_temp = lsp_temp(&rt);
        let lsp_temp = lsp_temp.to_string_lossy().to_string();
        let data = CpioUtils::read_file(&self.path, &format!("overlay.d/sbin/{}", lsp_image_name()))?;
        if data.is_empty() { return None; }
        if Path::new(&lsp_temp).exists() {
            let _ = fs::remove_dir_all(&lsp_temp);
        }
        let _ = fs::create_dir_all(&lsp_temp);
        let img_path = Path::new(&lsp_temp).join(lsp_image_name());
        let _ = fs::write(&img_path, &data);
        let extract_dir = Path::new(&lsp_temp).join("extracted");
        let _ = fs::create_dir_all(&extract_dir);
        let result = run_capture(
            &[
                rt.img_extractor.clone(),
                format!("--extract={}", extract_dir.to_string_lossy()),
                "--force".to_string(),
                img_path.to_string_lossy().to_string(),
            ],
            Some(60),
        );
        match result {
            Ok(r) if r.code != 0 => {
                _debug(&format!("extract failed: {}", r.stderr));
                let _ = fs::remove_dir_all(&lsp_temp);
                None
            }
            Ok(_) => Some(extract_dir.to_string_lossy().to_string()),
            Err(e) => {
                _debug(&format!("extract failed: {}", e));
                let _ = fs::remove_dir_all(&lsp_temp);
                None
            }
        }
    }

    pub fn repack_lsp_image(&self) -> Result<bool, String> {
        _debug("repack_lsp_image()");
        let rt = Runtime::new();
        let lsp_temp = lsp_temp(&rt);
        let extract_dir = lsp_temp.join("extracted");
        let extract_dir = extract_dir.to_string_lossy().to_string();
        let result = (|| -> Result<bool, String> {
            let image_path = Path::new(&rt.inject_temp).join(lsp_image_name());
            let image_path = image_path.to_string_lossy().to_string();
            let r = run_capture(
                &[
                    rt.img_creater.clone(),
                    "-zlz4hc,9".to_string(),
                    image_path.clone(),
                    extract_dir.clone(),
                ],
                Some(60),
            )?;
            if r.code != 0 {
                return Err(format!("img-creater failed: {}", r.stderr));
            }
            let image_data = fs::read(&image_path).unwrap_or_default();
            let arcname = format!("overlay.d/sbin/{}", lsp_image_name());
            if CpioUtils::has_file(&self.path, &arcname) {
                CpioUtils::delete_file(&self.path, &arcname);
            }
            CpioUtils::add_file(&self.path, &arcname, &image_data, guess_mode(&arcname, &image_data));
            _log(&format!("Repacked {} ({:,} bytes)", lsp_image_name(), image_data.len()));
            Ok(true)
        })();
        match result {
            Ok(v) => {
                let _ = fs::remove_dir_all(&lsp_temp);
                Ok(v)
            }
            Err(e) => {
                _debug("File locked, using temp copy approach");
                let res = self._repack_lsp_image_via_temp(&extract_dir);
                let _ = fs::remove_dir_all(&lsp_temp);
                match res {
                    Ok(v) => Ok(v),
                    Err(_) => Err(e),
                }
            }
        }
    }

    fn _repack_lsp_image_via_temp(&self, extract_dir: &str) -> Result<bool, String> {
        let rt = Runtime::new();
        let image_path = Path::new(&rt.inject_temp).join(lsp_image_name());
        let image_path = image_path.to_string_lossy().to_string();
        let r = run_capture(
            &[
                rt.img_creater.clone(),
                "-zlz4hc,9".to_string(),
                image_path.clone(),
                extract_dir.to_string(),
            ],
            Some(60),
        )?;
        if r.code != 0 {
            return Err(format!("img-creater failed: {}", r.stderr));
        }
        let image_data = fs::read(&image_path).unwrap_or_default();
        let arcname = format!("overlay.d/sbin/{}", lsp_image_name());
        let tmp_initrd = Path::new(&env_temp())
            .join(format!("twrp_repack_{}.img", UNIX_EPOCH.elapsed().map(|d| d.as_millis()).unwrap_or(0)));
        let tmp_initrd = tmp_initrd.to_string_lossy().to_string();
        fs::copy(&self.path, &tmp_initrd).map_err(|e| e.to_string())?;
        if CpioUtils::has_file(&tmp_initrd, &arcname) {
            CpioUtils::delete_file(&tmp_initrd, &arcname);
        }
        CpioUtils::add_file(&tmp_initrd, &arcname, &image_data, guess_mode(&arcname, &image_data));
        let _ = CpioUtils::write_with_retry(|| {
            let do_replace = || -> io::Result<()> {
                match fs::remove_file(&self.path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        if WSADetector::is_running() {
                            KillWSA::kill_all();
                            std::thread::sleep(Duration::from_secs(3));
                        }
                        fs::remove_file(&self.path)?;
                    }
                    Err(e) => return Err(e),
                }
                fs::copy(&tmp_initrd, &self.path)?;
                Ok(())
            };
            do_replace()
        });
        let _ = fs::remove_file(&tmp_initrd);
        _log(&format!("Repacked {} ({:,} bytes)", lsp_image_name(), image_data.len()));
        Ok(true)
    }

    pub fn inject_uninstall_txt(&self, packages: &[String]) {
        let content = format!("{}\n", packages.join("\n"));
        let arcname = "overlay.d/sbin/uninstall.txt";
        CpioUtils::delete_file(&self.path, arcname);
        CpioUtils::add_file(&self.path, arcname, content.as_bytes(), guess_mode(arcname, content.as_bytes()));
        _log(&format!("Injected uninstall.txt ({} packages)", packages.len()));
    }

    /// Write the canonical debug boot script into the initrd.
    pub fn patch_postfsdata_uninstall(&self) -> bool {
        let arcname = "overlay.d/sbin/post-fs-data.sh";
        let script = build_boot_script();
        CpioUtils::delete_file(&self.path, arcname);
        CpioUtils::add_file(&self.path, arcname, &script, guess_mode(arcname, &script));
        _log(&format!(
            "Replaced post-fs-data.sh with full debug version + uninstall handler ({:,} bytes)",
            script.len()
        ));
        true
    }

    /// Write overlay.d/sbin/wsa-playstore.sh into the initrd (idempotent).
    pub fn inject_wsa_playstore_sh(&self) -> bool {
        let data = WSA_PLAYSTORE_SH.as_bytes();
        if CpioUtils::has_file(&self.path, PLAYSTORE_SH_ARCNAME) {
            let current = CpioUtils::read_file(&self.path, PLAYSTORE_SH_ARCNAME);
            if current.as_deref() == Some(data) {
                return false;
            }
            CpioUtils::delete_file(&self.path, PLAYSTORE_SH_ARCNAME);
        }
        CpioUtils::add_file(
            &self.path,
            PLAYSTORE_SH_ARCNAME,
            data,
            guess_mode(PLAYSTORE_SH_ARCNAME, data),
        );
        _log(&format!("Injected wsa-playstore.sh ({:,} bytes)", data.len()));
        true
    }

    /// Write webdavfs + webdavfs.sh into the initrd. Returns change count.
    pub fn inject_webdavfs_files(&self) -> usize {
        let mut changed = 0usize;
        let asset = rt_asset_webdavfs();
        if !Path::new(&asset).exists() {
            _log(&format!("webdavfs binary not found: {}", asset));
        } else {
            let bin_data = fs::read(&asset).unwrap_or_default();
            if CpioUtils::has_file(&self.path, WEBDAVFS_ARCNAME) {
                let current = CpioUtils::read_file(&self.path, WEBDAVFS_ARCNAME);
                if current.as_deref() != Some(bin_data.as_slice()) {
                    CpioUtils::delete_file(&self.path, WEBDAVFS_ARCNAME);
                    CpioUtils::add_file(
                        &self.path,
                        WEBDAVFS_ARCNAME,
                        &bin_data,
                        guess_mode(WEBDAVFS_ARCNAME, &bin_data),
                    );
                    _log(&format!("Updated webdavfs binary ({:,} bytes)", bin_data.len()));
                    changed += 1;
                }
            } else {
                CpioUtils::add_file(
                    &self.path,
                    WEBDAVFS_ARCNAME,
                    &bin_data,
                    guess_mode(WEBDAVFS_ARCNAME, &bin_data),
                );
                _log(&format!("Injected webdavfs binary ({:,} bytes)", bin_data.len()));
                changed += 1;
            }
        }
        let sh_data = WEBDAVFS_SH.as_bytes();
        if CpioUtils::has_file(&self.path, WEBDAVFS_SH_ARCNAME) {
            let current = CpioUtils::read_file(&self.path, WEBDAVFS_SH_ARCNAME);
            if current.as_deref() != Some(sh_data) {
                CpioUtils::delete_file(&self.path, WEBDAVFS_SH_ARCNAME);
                CpioUtils::add_file(
                    &self.path,
                    WEBDAVFS_SH_ARCNAME,
                    sh_data,
                    guess_mode(WEBDAVFS_SH_ARCNAME, sh_data),
                );
                _log(&format!("Updated webdavfs.sh ({:,} bytes)", sh_data.len()));
                changed += 1;
            }
        } else {
            CpioUtils::add_file(
                &self.path,
                WEBDAVFS_SH_ARCNAME,
                sh_data,
                guess_mode(WEBDAVFS_SH_ARCNAME, sh_data),
            );
            _log(&format!("Injected webdavfs.sh ({:,} bytes)", sh_data.len()));
            changed += 1;
        }
        changed
    }

    pub fn find_existing_apks(&self) -> Vec<(String, String)> {
        _debug("find_existing_apks()");
        let extract_dir = match self.extract_lsp_image() {
            Some(d) => d,
            None => return Vec::new(),
        };
        let mut result: Vec<(String, String)> = Vec::new();
        let priv_app = Path::new(&extract_dir).join("system").join("priv-app");
        if priv_app.is_dir() {
            let mut pkg_dirs: Vec<String> = Vec::new();
            if let Ok(rd) = fs::read_dir(&priv_app) {
                for e in rd.flatten() {
                    pkg_dirs.push(e.file_name().to_string_lossy().to_string());
                }
            }
            for pkg_dir in pkg_dirs {
                let pkg_path = priv_app.join(&pkg_dir);
                if pkg_path.is_dir() {
                    if let Ok(rd) = fs::read_dir(&pkg_path) {
                        for e in rd.flatten() {
                            let apk = e.file_name().to_string_lossy().to_string();
                            if apk.ends_with(".apk") {
                                result.push((pkg_dir.clone(), e.path().to_string_lossy().to_string()));
                            }
                        }
                    }
                }
            }
        }
        let rt = Runtime::new();
        let _ = fs::remove_dir_all(lsp_temp(&rt));
        _debug(&format!("find_existing_apks: {:?}", result));
        result
    }

    /// [(name, mode, size)] for every entry, for the IMG Manager tree.
    pub fn list_tree(&self) -> Vec<(String, u32, usize)> {
        _debug("list_tree()");
        CpioUtils::list_entries(&self.path)
    }

    pub fn overwrite(&self, arcname: &str, file_data: &[u8], mode: Option<u32>) {
        _debug(&format!("overwrite({})", arcname));
        CpioUtils::overwrite_file(&self.path, arcname, file_data, mode);
    }

    pub fn delete_entries(&self, names: &[String]) -> usize {
        _debug(&format!("delete_entries({})", names.len()));
        let mut removed = 0usize;
        for name in names {
            removed += CpioUtils::delete_tree(&self.path, name);
        }
        _log(&format!("Deleted {} entries", removed));
        removed
    }

    pub fn rename(&self, old: &str, new: &str) {
        _debug(&format!("rename({} -> {})", old, new));
        let _ = CpioUtils::rename_entry(&self.path, old, new);
        _log(&format!("Renamed {} -> {}", old, new));
    }

    pub fn extract(&self, dest_dir: &str, names: Option<&[String]>) -> usize {
        _debug(&format!("extract({}, names present={})", dest_dir, names.is_some()));
        let count = CpioUtils::extract_to(&self.path, dest_dir, names);
        _log(&format!("Extracted {} entries to {}", count, dest_dir));
        count
    }

    pub fn new_folder(&self, arcname: &str) -> Result<(), String> {
        let arcname = arcname.trim_matches('/');
        _debug(&format!("new_folder({})", arcname));
        if CpioUtils::has_file(&self.path, arcname) {
            return Err(format!("already exists: {}", arcname));
        }
        let mut dirs = CpioUtils::parent_dirs(arcname);
        dirs.push(arcname.to_string());
        dirs.sort();
        dirs.dedup();
        CpioUtils::ensure_dir_entries(&self.path, &dirs, 0o040755);
        _log(&format!("Created folder {}", arcname));
        Ok(())
    }
}

// =========================================================================
// PORT APPEND MARKER
// =========================================================================

// ---- Ext4 / VHDX layer (Py 3147-3289) ----

/// Python raised `Ext4Error(...)` as an exception type; here it collapses to
/// the String error value every other ported helper already uses.
pub type Ext4Error = String;

fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn le_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

pub struct VhdxDisk {
    pub path: String,
    pub writable: bool,
    pub virtual_size: u64,
    pub logical_sector: u32,
    pub physical_sector: u32,
    pub ext4_base: i64,
    f: fs::File,
}

impl VhdxDisk {
    pub const VHDX_MAGIC: &'static [u8; 8] = b"vhdxfile";
    pub const REGION_OFF: u64 = 192 * 1024;
    pub const META_GUID: [u8; 16] = [
        0x06, 0xa2, 0x7c, 0x8b, 0x90, 0x47, 0x9a, 0x4b, 0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88,
        0x6e,
    ];
    pub const VDSIZE_GUID: [u8; 16] = [
        0x24, 0x42, 0xa5, 0x2f, 0x1b, 0xcd, 0x76, 0x48, 0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b, 0xf4,
        0xb8,
    ];
    pub const LSEC_GUID: [u8; 16] = [
        0x1d, 0xbf, 0x41, 0x81, 0x6f, 0xa9, 0x09, 0x47, 0xba, 0x47, 0xf2, 0x33, 0xa8, 0xfa, 0xab,
        0x5f,
    ];
    pub const PSEC_GUID: [u8; 16] = [
        0xc7, 0x48, 0xa3, 0xcd, 0x5d, 0x44, 0x71, 0x44, 0x9c, 0xc9, 0xe9, 0x88, 0x52, 0x51, 0xc5,
        0x56,
    ];
    pub const EXT4_MAGIC: u16 = 0xEF53;
    pub const KNOWN_EXT4_BASES: [i64; 2] = [0x800000, 0x500000];

    pub fn new(path: &str, writable: bool) -> Result<VhdxDisk, Ext4Error> {
        _debug(&format!("VhdxDisk({}, writable={})", path, writable));
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        if writable {
            opts.write(true);
        }
        let f = opts
            .open(path)
            .map_err(|e| format!("VhdxDisk open failed: {}", e))?;
        let mut disk = VhdxDisk {
            path: path.to_string(),
            writable,
            virtual_size: 0,
            logical_sector: 512,
            physical_sector: 512,
            ext4_base: -1,
            f,
        };
        let parsed = disk
            ._parse_container()
            .and_then(|_| disk._detect_ext4_base());
        match parsed {
            Ok(base) => {
                disk.ext4_base = base;
                _debug(&format!(
                    "  virtual_size={} ext4_base=0x{:x}",
                    disk.virtual_size, disk.ext4_base
                ));
                Ok(disk)
            }
            Err(e) => {
                let _ = disk.f.close();
                Err(e)
            }
        }
    }

    fn _parse_container(&mut self) -> Result<(), Ext4Error> {
        self.f
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("seek: {}", e))?;
        let mut magic = [0u8; 8];
        self.f
            .read_exact(&mut magic)
            .map_err(|e| format!("read: {}", e))?;
        if &magic != Self::VHDX_MAGIC {
            return Err(format!("not a VHDX file: {}", self.path));
        }
        self.f
            .seek(SeekFrom::Start(Self::REGION_OFF))
            .map_err(|e| format!("seek: {}", e))?;
        let mut rt = vec![0u8; 4096];
        self.f
            .read_exact(&mut rt)
            .map_err(|e| format!("read region table: {}", e))?;
        if &rt[0..4] != b"regi" {
            return Err("VHDX region table not found".into());
        }
        let count = le_u32(&rt, 8) as usize;
        let mut meta_off: Option<u64> = None;
        for i in 0..count {
            let e = &rt[16 + i * 32..48 + i * 32];
            if e[0..16] == Self::META_GUID {
                meta_off = Some(le_u64(e, 16));
            }
        }
        let meta_off = meta_off.ok_or_else(|| "VHDX metadata region not found".to_string())?;
        self.f
            .seek(SeekFrom::Start(meta_off))
            .map_err(|e| format!("seek: {}", e))?;
        let mut meta = vec![0u8; 0x11000];
        self.f
            .read_exact(&mut meta)
            .map_err(|e| format!("read metadata: {}", e))?;
        if &meta[0..8] != b"metadata" {
            return Err("VHDX metadata signature missing".into());
        }
        for i in 0..32 {
            let e = &meta[64 + i * 32..96 + i * 32];
            let guid = &e[0..16];
            if guid == [0u8; 16] {
                continue;
            }
            let off = le_u32(e, 16) as usize;
            let length = le_u32(e, 20);
            if guid == Self::VDSIZE_GUID && length == 8 {
                self.virtual_size = le_u64(&meta, off);
            } else if guid == Self::LSEC_GUID && length == 4 {
                self.logical_sector = le_u32(&meta, off);
            } else if guid == Self::PSEC_GUID && length == 4 {
                self.physical_sector = le_u32(&meta, off);
            }
        }
        if self.virtual_size == 0 {
            return Err("VHDX virtual disk size missing".into());
        }
        Ok(())
    }

    fn _sb_plausible(&self, buf: &[u8], off: i64) -> bool {
        if off < 0 || off + 1030 > buf.len() as i64 {
            return false;
        }
        let o = off as usize;
        if le_u16(buf, o + 1024 + 0x38) != Self::EXT4_MAGIC {
            return false;
        }
        let log_bs = le_u32(buf, o + 1024 + 0x18);
        let blocks = le_u32(buf, o + 1024 + 0x04);
        let ipg = le_u32(buf, o + 1024 + 0x28);
        let inodes = le_u32(buf, o + 1024 + 0x00);
        if log_bs > 3 || blocks == 0 || ipg == 0 || inodes == 0 {
            return false;
        }
        if (blocks as u64) * (1024u64 << log_bs) > self.virtual_size + (1 << 20) {
            return false;
        }
        true
    }

    fn _detect_ext4_base(&mut self) -> Result<i64, Ext4Error> {
        self.f
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("seek: {}", e))?;
        let take = std::cmp::min(self.virtual_size, 32 * 1024 * 1024) as usize;
        let mut buf = vec![0u8; take];
        let mut read_total = 0usize;
        while read_total < take {
            match self.f.read(&mut buf[read_total..]) {
                Ok(0) => break,
                Ok(n) => read_total += n,
                Err(e) => return Err(format!("read: {}", e)),
            }
        }
        buf.truncate(read_total);
        let limit = (buf.len() as i64 - 1030).max(0);
        let mut off = 0i64;
        while off < limit {
            if self._sb_plausible(&buf, off) {
                return Ok(off);
            }
            off += 4096;
        }
        for &base in Self::KNOWN_EXT4_BASES.iter() {
            if base < self.virtual_size as i64 && self._sb_plausible(&buf, base) {
                return Ok(base);
            }
        }
        Ok(-1)
    }

    pub fn read(&mut self, voff: i64, size: usize) -> Result<Vec<u8>, Ext4Error> {
        if voff < 0 {
            return Err("negative offset/size".into());
        }
        if self.ext4_base < 0 {
            return Err("no ext4 filesystem detected".into());
        }
        if voff as u64 >= self.virtual_size {
            return Ok(Vec::new());
        }
        let size = std::cmp::min(size as u64, self.virtual_size - voff as u64) as usize;
        self.f
            .seek(SeekFrom::Start((self.ext4_base + voff) as u64))
            .map_err(|e| format!("seek: {}", e))?;
        let mut data = vec![0u8; size];
        let mut got = 0usize;
        while got < size {
            match self.f.read(&mut data[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => return Err(format!("read: {}", e)),
            }
        }
        if got < size {
            for b in data[got..].iter_mut() {
                *b = 0;
            }
        }
        Ok(data)
    }

    pub fn write(&mut self, voff: i64, data: &[u8]) -> Result<(), Ext4Error> {
        if !self.writable {
            return Err("disk opened read-only".into());
        }
        if self.ext4_base < 0 {
            return Err("no ext4 filesystem detected".into());
        }
        if voff < 0 || voff as u64 + data.len() as u64 > self.virtual_size {
            return Err("write beyond virtual disk size".into());
        }
        self.f
            .seek(SeekFrom::Start((self.ext4_base + voff) as u64))
            .map_err(|e| format!("seek: {}", e))?;
        self.f
            .write_all(data)
            .map_err(|e| format!("write: {}", e))
    }

    pub fn info(&self) -> Vec<(String, Json)> {
        let file_size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        vec![
            ("path".into(), Json::Str(self.path.clone())),
            ("file_size".into(), Json::Num(file_size as f64)),
            ("virtual_size".into(), Json::Num(self.virtual_size as f64)),
            (
                "logical_sector".into(),
                Json::Num(self.logical_sector as f64),
            ),
            (
                "physical_sector".into(),
                Json::Num(self.physical_sector as f64),
            ),
            ("ext4_base".into(), Json::Num(self.ext4_base as f64)),
            ("writable".into(), Json::Bool(self.writable)),
        ]
    }

    pub fn flush(&mut self) {
        let _ = self.f.flush();
    }

    pub fn close(&mut self) {
        let _ = self.f.flush();
        // File closes on drop; explicit no-op kept for parity with Py close().
    }
}

impl Drop for VhdxDisk {
    fn drop(&mut self) {
        let _ = self.f.flush();
    }
}

// ---- ext4 filesystem implementation (Py 3291-3972) ----

fn wr_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn unix_now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct GroupDesc {
    pub block_bitmap: u32,
    pub inode_bitmap: u32,
    pub inode_table: u32,
    pub free_blocks: u16,
    pub free_inodes: u16,
    pub used_dirs: u16,
}

#[derive(Clone)]
pub struct Inode {
    pub ino: u64,
    pub raw: Vec<u8>,
    pub mode: u16,
    pub size: u64,
    pub atime: u32,
    pub ctime: u32,
    pub mtime: u32,
    pub nlink: u16,
    pub blocks: u32,
    pub flags: u32,
    pub iblock: Vec<u8>,
}

#[derive(Clone)]
pub struct StatInfo {
    pub ino: u64,
    pub mode: u16,
    pub size: u64,
    pub nlink: u16,
    pub mtime: u32,
    pub is_dir: bool,
    pub is_lnk: bool,
    pub is_reg: bool,
    pub ftype: u8,
}

pub struct Ext4Fs {
    pub disk: VhdxDisk,
    pub inodes_count: u32,
    pub blocks_count: u32,
    pub first_data_block: u32,
    pub block_size: u32,
    pub blocks_per_group: u32,
    pub inodes_per_group: u32,
    pub state: u16,
    pub first_ino: u32,
    pub inode_size: u16,
    pub compat: u32,
    pub incompat: u32,
    pub ro_compat: u32,
    pub desc_size: u16,
    pub groups_count: u64,
    sb_raw: Vec<u8>,
    pub groups: Vec<GroupDesc>,
}

impl Ext4Fs {
    pub const EXTENTS_FL: u32 = 0x0008_0000;
    pub const EXTENT_MAGIC: u16 = 0xF30A;
    pub const INCOMPAT_RECOVER: u32 = 0x4;
    pub const INCOMPAT_64BIT: u32 = 0x80;
    pub const RO_METADATA_CSUM: u32 = 0x400;
    pub const S_IFMT: u16 = 0o170000;
    pub const S_IFDIR: u16 = 0o040000;
    pub const S_IFREG: u16 = 0o100000;
    pub const S_IFLNK: u16 = 0o120000;
    pub const FT_REG: u8 = 1;
    pub const FT_DIR: u8 = 2;
    pub const FT_SYMLINK: u8 = 7;
    pub const ROOT_INO: u64 = 2;

    pub fn new(disk: VhdxDisk) -> Result<Ext4Fs, Ext4Error> {
        _debug("Ext4Fs()");
        let mut disk = disk;
        let sb = disk.read(1024, 1024)?;
        if le_u16(&sb, 0x38) != 0xEF53 {
            return Err("ext4 superblock magic missing".into());
        }
        let inodes_count = le_u32(&sb, 0x00);
        let blocks_count = le_u32(&sb, 0x04);
        let first_data_block = le_u32(&sb, 0x14);
        let block_size = 1024u32 << le_u32(&sb, 0x18);
        let blocks_per_group = le_u32(&sb, 0x20);
        let inodes_per_group = le_u32(&sb, 0x28);
        let state = le_u16(&sb, 0x3A);
        let first_ino = le_u32(&sb, 0x54);
        let inode_size = le_u16(&sb, 0x58);
        let compat = le_u32(&sb, 0x5C);
        let incompat = le_u32(&sb, 0x60);
        let ro_compat = le_u32(&sb, 0x64);
        let desc_size = if le_u16(&sb, 0xFE) == 0 {
            32
        } else {
            le_u16(&sb, 0xFE)
        };
        if !matches!(block_size, 1024 | 2048 | 4096 | 8192) {
            return Err(format!("unsupported block size {}", block_size));
        }
        if inodes_per_group == 0 || blocks_per_group == 0 {
            return Err("corrupt superblock geometry".into());
        }
        if inode_size < 128 || block_size % inode_size as u32 != 0 {
            return Err("unsupported inode size".into());
        }
        let allowed = 0x2u32 | 0x40 | Self::INCOMPAT_RECOVER | Self::INCOMPAT_64BIT | 0x20000;
        if incompat & !allowed != 0 {
            return Err(format!("unsupported incompat features 0x{:x}", incompat));
        }
        let groups_count = std::cmp::max(
            (blocks_count as u64 - first_data_block as u64 + blocks_per_group as u64 - 1)
                / blocks_per_group as u64,
            (inodes_count as u64 + inodes_per_group as u64 - 1) / inodes_per_group as u64,
        );
        let mut fs = Ext4Fs {
            disk,
            inodes_count,
            blocks_count,
            first_data_block,
            block_size,
            blocks_per_group,
            inodes_per_group,
            state,
            first_ino,
            inode_size,
            compat,
            incompat,
            ro_compat,
            desc_size,
            groups_count,
            sb_raw: sb.clone(),
            groups: Vec::new(),
        };
        fs.groups = fs._load_groups()?;
        _debug(&format!(
            "  bs={} blocks={} groups={} state={}",
            fs.block_size, fs.blocks_count, fs.groups_count, fs.state
        ));
        Ok(fs)
    }

    pub fn free_blocks(&self) -> u32 {
        le_u32(&self.sb_raw, 0x0C)
    }
    pub fn set_free_blocks(&mut self, v: u32) {
        wr_u32(&mut self.sb_raw, 0x0C, v & 0xFFFF_FFFF);
    }
    pub fn free_inodes(&self) -> u32 {
        le_u32(&self.sb_raw, 0x10)
    }
    pub fn set_free_inodes(&mut self, v: u32) {
        wr_u32(&mut self.sb_raw, 0x10, v & 0xFFFF_FFFF);
    }

    pub fn writable(&self) -> bool {
        self.disk.writable
            && self.state == 1
            && self.incompat & Self::INCOMPAT_RECOVER == 0
            && self.incompat & Self::INCOMPAT_64BIT == 0
            && self.ro_compat & Self::RO_METADATA_CSUM == 0
    }

    fn _require_writable(&self) -> Result<(), Ext4Error> {
        if self.disk.writable && self.writable() {
            return Ok(());
        }
        let mut reasons: Vec<String> = Vec::new();
        if !self.disk.writable {
            reasons.push("disk is read-only".into());
        }
        if self.state != 1 {
            reasons.push(format!(
                "filesystem state={} (not cleanly unmounted)",
                self.state
            ));
        }
        if self.incompat & Self::INCOMPAT_RECOVER != 0 {
            reasons.push("journal recovery required".into());
        }
        if self.incompat & Self::INCOMPAT_64BIT != 0 {
            reasons.push("64-bit ext4 not supported for writes".into());
        }
        if self.ro_compat & Self::RO_METADATA_CSUM != 0 {
            reasons.push("metadata checksums enabled".into());
        }
        Err(format!("image not writable: {}", reasons.join("; ")))
    }

    fn _group_first_block(&self, g: u64) -> u64 {
        if g == 0 {
            self.first_data_block as u64
        } else {
            g * self.blocks_per_group as u64
        }
    }

    fn _group_block_count(&self, g: u64) -> i64 {
        std::cmp::min(
            self.blocks_per_group as i64,
            self.blocks_count as i64 - self._group_first_block(g) as i64,
        )
    }

    fn _load_groups(&mut self) -> Result<Vec<GroupDesc>, Ext4Error> {
        let gdt_off =
            (self.first_data_block as u64 + 1) * self.block_size as u64;
        let gdt = self
            .disk
            .read(gdt_off as i64, (self.groups_count * self.desc_size as u64) as usize)?;
        let mut groups = Vec::new();
        for g in 0..self.groups_count {
            let o = (g * self.desc_size as u64) as usize;
            groups.push(GroupDesc {
                block_bitmap: le_u32(&gdt, o),
                inode_bitmap: le_u32(&gdt, o + 4),
                inode_table: le_u32(&gdt, o + 8),
                free_blocks: le_u16(&gdt, o + 0x0C),
                free_inodes: le_u16(&gdt, o + 0x0E),
                used_dirs: le_u16(&gdt, o + 0x10),
            });
        }
        Ok(groups)
    }

    fn _write_gdt(&mut self, g: u64) -> Result<(), Ext4Error> {
        let grp = self.groups[g as usize].clone();
        let off = (self.first_data_block as u64 + 1) * self.block_size as u64
            + g * self.desc_size as u64;
        let mut raw = self.disk.read(off as i64, self.desc_size as usize)?;
        wr_u16(&mut raw, 0x0C, grp.free_blocks & 0xFFFF);
        wr_u16(&mut raw, 0x0E, grp.free_inodes & 0xFFFF);
        wr_u16(&mut raw, 0x10, grp.used_dirs & 0xFFFF);
        self.disk.write(off as i64, &raw)
    }

    fn _sync_sb(&mut self) -> Result<(), Ext4Error> {
        wr_u32(&mut self.sb_raw, 0x30, unix_now());
        let raw = self.sb_raw[..1024].to_vec();
        self.disk.write(1024, &raw)
    }

    pub fn commit(&mut self) {
        self.disk.flush();
    }

    fn _inode_loc(&self, ino: u64) -> Result<i64, Ext4Error> {
        if ino < 1 || ino > self.inodes_count as u64 {
            return Err(format!("inode {} out of range", ino));
        }
        let g = (ino - 1) / self.inodes_per_group as u64;
        let idx = (ino - 1) % self.inodes_per_group as u64;
        Ok((self.groups[g as usize].inode_table as u64 * self.block_size as u64
            + idx * self.inode_size as u64) as i64)
    }

    fn _read_inode(&mut self, ino: u64) -> Result<Inode, Ext4Error> {
        let loc = self._inode_loc(ino)?;
        let raw = self.disk.read(loc, self.inode_size as usize)?;
        let mode = le_u16(&raw, 0);
        let size = le_u32(&raw, 4) as u64 | ((le_u32(&raw, 0x6C) as u64) << 32);
        let atime = le_u32(&raw, 8);
        let ctime = le_u32(&raw, 12);
        let mtime = le_u32(&raw, 16);
        let nlink = le_u16(&raw, 0x1A);
        let blocks = le_u32(&raw, 0x1C);
        let flags = le_u32(&raw, 0x20);
        let iblock = raw[0x28..0x64].to_vec();
        Ok(Inode {
            ino,
            raw,
            mode,
            size,
            atime,
            ctime,
            mtime,
            nlink,
            blocks,
            flags,
            iblock,
        })
    }

    fn _write_inode(&mut self, inode: &Inode) -> Result<(), Ext4Error> {
        let mut raw = inode.raw.clone();
        wr_u16(&mut raw, 0, inode.mode);
        wr_u32(&mut raw, 4, (inode.size & 0xFFFF_FFFF) as u32);
        wr_u32(&mut raw, 8, inode.atime);
        wr_u32(&mut raw, 12, inode.ctime);
        wr_u32(&mut raw, 16, inode.mtime);
        wr_u16(&mut raw, 0x1A, inode.nlink);
        wr_u32(&mut raw, 0x1C, inode.blocks & 0xFFFF_FFFF);
        wr_u32(&mut raw, 0x20, inode.flags);
        let mut ib = inode.iblock.clone();
        ib.truncate(60);
        while ib.len() < 60 {
            ib.push(0);
        }
        raw[0x28..0x64].copy_from_slice(&ib);
        wr_u32(&mut raw, 0x6C, ((inode.size >> 32) & 0xFFFF_FFFF) as u32);
        let loc = self._inode_loc(inode.ino)?;
        self.disk.write(loc, &raw)
    }

    fn _new_inode_raw(&self, mode: u16, nlink: u16) -> Vec<u8> {
        let mut raw = vec![0u8; self.inode_size as usize];
        let now = unix_now();
        wr_u16(&mut raw, 0, mode);
        wr_u32(&mut raw, 8, now);
        wr_u32(&mut raw, 12, now);
        wr_u32(&mut raw, 16, now);
        wr_u16(&mut raw, 0x1A, nlink);
        if self.inode_size > 128 {
            wr_u16(&mut raw, 0x80, 32);
        }
        raw
    }

    fn _parse_extent_node(&mut self, node: &[u8], depth: u16) -> Result<Vec<(u32, u64, u32)>, Ext4Error> {
        if node.len() < 12 || depth > 2 {
            return Err("corrupt extent node".into());
        }
        let magic = le_u16(node, 0);
        let entries = le_u16(node, 2);
        let node_depth = le_u16(node, 6);
        if magic != Self::EXTENT_MAGIC {
            return Err(format!("bad extent magic 0x{:04x}", magic));
        }
        let mut out: Vec<(u32, u64, u32)> = Vec::new();
        for i in 0..entries {
            let o = 12 + i as usize * 12;
            if o + 12 > node.len() {
                break;
            }
            if node_depth == 0 {
                let mut lg = le_u32(node, o);
                let mut ln = le_u16(node, o + 4) as u32;
                let hi = le_u16(node, o + 6) as u64;
                let lo = le_u32(node, o + 8) as u64;
                if ln > 32768 {
                    ln -= 32768;
                }
                let _ = &mut lg;
                out.push((lg, (hi << 32) | lo, ln));
            } else {
                let leaf_lo = le_u32(node, o + 4);
                let leaf_hi = le_u16(node, o + 8) as u64;
                let leaf = (leaf_hi << 32) | leaf_lo as u64;
                let body = self.disk.read((leaf * self.block_size as u64) as i64, self.block_size as usize)?;
                let mut sub = self._parse_extent_node(&body, depth + 1)?;
                out.append(&mut sub);
            }
        }
        Ok(out)
    }

    fn _build_extents(&mut self, extents: &[(u32, u64, u32)]) -> Result<Vec<u8>, Ext4Error> {
        if extents.len() <= 4 {
            let mut buf = vec![0u8; 60];
            wr_u16(&mut buf, 0, Self::EXTENT_MAGIC);
            wr_u16(&mut buf, 2, extents.len() as u16);
            wr_u16(&mut buf, 4, 4);
            wr_u16(&mut buf, 6, 0);
            wr_u32(&mut buf, 8, 0);
            for (i, &(lg, phys, ln)) in extents.iter().enumerate() {
                let o = 12 + i * 12;
                wr_u32(&mut buf, o, lg);
                wr_u16(&mut buf, o + 4, ln as u16);
                wr_u16(&mut buf, o + 6, ((phys >> 32) & 0xFFFF) as u16);
                wr_u32(&mut buf, o + 8, (phys & 0xFFFF_FFFF) as u32);
            }
            return Ok(buf);
        }
        let per_leaf = ((self.block_size - 12) / 12) as usize;
        let mut leaves: Vec<&[(u32, u64, u32)]> = Vec::new();
        let mut i = 0;
        while i < extents.len() {
            let end = std::cmp::min(i + per_leaf, extents.len());
            leaves.push(&extents[i..end]);
            i = end;
        }
        if leaves.len() > 4 {
            return Err("file too fragmented (extent index overflow)".into());
        }
        let mut iblock = vec![0u8; 60];
        wr_u16(&mut iblock, 0, Self::EXTENT_MAGIC);
        wr_u16(&mut iblock, 2, leaves.len() as u16);
        wr_u16(&mut iblock, 4, 4);
        wr_u16(&mut iblock, 6, 1);
        wr_u32(&mut iblock, 8, 0);
        let mut log: u32 = 0;
        for (i, leaf_exts) in leaves.iter().enumerate() {
            let runs = self._alloc_blocks(1)?;
            let blk = runs[0].0;
            let mut body = vec![0u8; self.block_size as usize];
            wr_u16(&mut body, 0, Self::EXTENT_MAGIC);
            wr_u16(&mut body, 2, leaf_exts.len() as u16);
            wr_u16(&mut body, 4, per_leaf as u16);
            wr_u16(&mut body, 6, 0);
            wr_u32(&mut body, 8, 0);
            for (j, &(lg, phys, ln)) in leaf_exts.iter().enumerate() {
                let o = 12 + j * 12;
                wr_u32(&mut body, o, lg);
                wr_u16(&mut body, o + 4, ln as u16);
                wr_u16(&mut body, o + 6, ((phys >> 32) & 0xFFFF) as u16);
                wr_u32(&mut body, o + 8, (phys & 0xFFFF_FFFF) as u32);
            }
            self.disk.write((blk * self.block_size as u64) as i64, &body)?;
            let o = 12 + i * 12;
            wr_u32(&mut iblock, o, log);
            wr_u32(&mut iblock, o + 4, (blk & 0xFFFF_FFFF) as u32);
            wr_u16(&mut iblock, o + 8, ((blk >> 32) & 0xFFFF) as u16);
            wr_u16(&mut iblock, o + 10, 0);
            for &(_lg, _p, ln) in leaf_exts.iter() {
                log += ln;
            }
        }
        Ok(iblock)
    }

    fn _inode_extents(&mut self, inode: &Inode) -> Result<Vec<(u32, u64, u32)>, Ext4Error> {
        if inode.flags & Self::EXTENTS_FL == 0 {
            return Err(format!(
                "inode {}: non-extent files not supported",
                inode.ino
            ));
        }
        let ib = inode.iblock.clone();
        self._parse_extent_node(&ib, 0)
    }

    fn _read_inode_data(&mut self, inode: &Inode) -> Result<Vec<u8>, Ext4Error> {
        let size = inode.size as usize;
        if size == 0 {
            return Ok(Vec::new());
        }
        if (inode.mode & Self::S_IFMT) == Self::S_IFLNK && inode.flags & Self::EXTENTS_FL == 0 {
            let mut ib = inode.iblock.clone();
            ib.truncate(size);
            return Ok(ib);
        }
        let mut out = vec![0u8; size];
        let bs = self.block_size as u64;
        let runs = self._inode_extents(inode)?;
        for (lg, phys, ln) in runs {
            let start = lg as u64 * bs;
            if start as usize >= size {
                continue;
            }
            let want = std::cmp::min(ln as u64 * bs, size as u64 - start) as usize;
            let chunk = self.disk.read((phys * bs) as i64, want)?;
            let end = start as usize + chunk.len();
            out[start as usize..end].copy_from_slice(&chunk);
        }
        Ok(out)
    }

    fn _set_inode_data(&mut self, inode: &mut Inode, data: &[u8]) -> Result<(), Ext4Error> {
        let bs = self.block_size as u64;
        let mut old_runs: Vec<(u64, u32)> = Vec::new();
        if let Ok(runs) = self._inode_extents(inode) {
            for (_lg, p, ln) in runs {
                old_runs.push((p, ln));
            }
        }
        let mut runs: Vec<(u64, u32)> = Vec::new();
        if !data.is_empty() {
            let nblocks = (data.len() as u64 + bs - 1) / bs;
            runs = self._alloc_blocks(nblocks as usize)?;
        }
        let mut extents: Vec<(u32, u64, u32)> = Vec::new();
        let mut log: u32 = 0;
        let mut offset: usize = 0;
        for &(phys, ln) in runs.iter() {
            extents.push((log, phys, ln));
            let want = (ln as usize) * (bs as usize);
            let mut chunk = data[offset..std::cmp::min(offset + want, data.len())].to_vec();
            while chunk.len() < want {
                chunk.push(0);
            }
            self.disk.write((phys * bs) as i64, &chunk)?;
            offset += want;
            log += ln;
        }
        if !old_runs.is_empty() {
            self._free_blocks(&old_runs)?;
        }
        inode.size = data.len() as u64;
        let mut total: u64 = 0;
        for &(_p, ln) in runs.iter() {
            total += ln as u64;
        }
        inode.blocks = (total * (bs / 512)) as u32;
        inode.flags |= Self::EXTENTS_FL;
        inode.iblock = if extents.is_empty() {
            vec![0u8; 60]
        } else {
            self._build_extents(&extents)?
        };
        let now = unix_now();
        inode.ctime = now;
        inode.mtime = now;
        let clone = inode.clone();
        self._write_inode(&clone)
    }

    fn _test_bit(buf: &[u8], bit: usize) -> bool {
        (buf[bit / 8] >> (bit % 8)) & 1 == 1
    }

    fn _set_bits(buf: &mut [u8], start: usize, count: usize, value: bool) {
        for bit in start..start + count {
            if value {
                buf[bit / 8] |= 1 << (bit % 8);
            } else {
                buf[bit / 8] &= !(1 << (bit % 8));
            }
        }
    }

    fn _alloc_blocks(&mut self, count: usize) -> Result<Vec<(u64, u32)>, Ext4Error> {
        self._require_writable()?;
        if count <= 0 {
            return Ok(Vec::new());
        }
        let mut runs: Vec<(u64, u32)> = Vec::new();
        let mut remaining = count as i64;
        for g in 0..self.groups_count {
            let grp = self.groups[g as usize].clone();
            let n = self._group_block_count(g);
            if grp.free_blocks == 0 || n <= 0 {
                continue;
            }
            let base = self._group_first_block(g);
            let bmp_off = grp.block_bitmap as i64 * self.block_size as i64;
            let mut bmp = self.disk.read(bmp_off, self.block_size as usize)?;
            let mut taken: i64 = 0;
            let mut i: i64 = 0;
            while i < n && remaining > 0 {
                if Self::_test_bit(&bmp, i as usize) {
                    i += 1;
                    continue;
                }
                let mut run: i64 = 0;
                while run < remaining
                    && i + run < n
                    && !Self::_test_bit(&bmp, (i + run) as usize)
                {
                    run += 1;
                }
                Self::_set_bits(&mut bmp, i as usize, run as usize, true);
                runs.push((base + i as u64, run as u32));
                taken += run;
                remaining -= run;
                i += run;
            }
            if taken > 0 {
                self.disk.write(bmp_off, &bmp)?;
                self.groups[g as usize].free_blocks =
                    (grp.free_blocks as i64 - taken) as u16;
                self._write_gdt(g)?;
                let cur = self.free_blocks();
                self.set_free_blocks((cur as i64 - taken) as u32);
            }
            if remaining == 0 {
                break;
            }
        }
        if remaining > 0 {
            return Err(format!("out of space ({} blocks requested)", count));
        }
        self._sync_sb()?;
        Ok(runs)
    }

    fn _free_blocks(&mut self, runs: &[(u64, u32)]) -> Result<(), Ext4Error> {
        for &(phys, ln) in runs {
            if ln == 0 {
                continue;
            }
            if (phys as i64) < self.first_data_block as i64 {
                continue;
            }
            let g = (phys as i64 - self.first_data_block as i64)
                / self.blocks_per_group as i64;
            if g < 0 || g as u64 >= self.groups_count {
                continue;
            }
            let gu = g as u64;
            let base = self._group_first_block(gu);
            let bit = (phys - base) as usize;
            let grp = self.groups[gu as usize].clone();
            let bmp_off = grp.block_bitmap as i64 * self.block_size as i64;
            let mut bmp = self.disk.read(bmp_off, self.block_size as usize)?;
            Self::_set_bits(&mut bmp, bit, ln as usize, false);
            self.disk.write(bmp_off, &bmp)?;
            self.groups[gu as usize].free_blocks =
                grp.free_blocks.saturating_add(ln as u16);
            self._write_gdt(gu)?;
            let cur = self.free_blocks();
            self.set_free_blocks(cur.wrapping_add(ln));
        }
        Ok(())
    }

    fn _alloc_inode(&mut self) -> Result<u64, Ext4Error> {
        self._require_writable()?;
        for g in 0..self.groups_count {
            let grp = self.groups[g as usize].clone();
            if grp.free_inodes == 0 {
                continue;
            }
            let first = g * self.inodes_per_group as u64 + 1;
            let last = std::cmp::min(
                (g + 1) * self.inodes_per_group as u64,
                self.inodes_count as u64,
            );
            let bmp_off = grp.inode_bitmap as i64 * self.block_size as i64;
            let mut bmp = self.disk.read(bmp_off, self.block_size as usize)?;
            let start = std::cmp::max(first, self.first_ino as u64);
            let mut ino = start;
            while ino <= last {
                let bit = (ino - first) as usize;
                if Self::_test_bit(&bmp, bit) {
                    ino += 1;
                    continue;
                }
                Self::_set_bits(&mut bmp, bit, 1, true);
                self.disk.write(bmp_off, &bmp)?;
                self.groups[g as usize].free_inodes = grp.free_inodes - 1;
                self._write_gdt(g)?;
                let cur = self.free_inodes();
                self.set_free_inodes(cur - 1);
                self._sync_sb()?;
                return Ok(ino);
            }
        }
        Err("out of inodes".into())
    }

    fn _free_inode(&mut self, ino: u64) -> Result<(), Ext4Error> {
        let g = (ino - 1) / self.inodes_per_group as u64;
        let bit = ((ino - 1) % self.inodes_per_group as u64) as usize;
        let grp = self.groups[g as usize].clone();
        let bmp_off = grp.inode_bitmap as i64 * self.block_size as i64;
        let mut bmp = self.disk.read(bmp_off, self.block_size as usize)?;
        Self::_set_bits(&mut bmp, bit, 1, false);
        self.disk.write(bmp_off, &bmp)?;
        self.groups[g as usize].free_inodes = grp.free_inodes + 1;
        self._write_gdt(g)?;
        let cur = self.free_inodes();
        self.set_free_inodes(cur + 1);
        let zeros = vec![0u8; self.inode_size as usize];
        let loc = self._inode_loc(ino)?;
        self.disk.write(loc, &zeros)
    }

    fn _ipath(parent: &str, name: &str) -> String {
        let parent = parent.trim_end_matches('/');
        if parent.is_empty() {
            format!("/{}", name)
        } else {
            format!("{}/{}", parent, name)
        }
    }

    fn _split(path: &str) -> Result<(String, String), Ext4Error> {
        let norm = path.replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Err("invalid path".into());
        }
        let parent = if parts.len() == 1 {
            String::new()
        } else {
            format!("/{}", parts[..parts.len() - 1].join("/"))
        };
        Ok((parent, parts[parts.len() - 1].to_string()))
    }

    pub fn resolve(&mut self, path: &str) -> Result<u64, Ext4Error> {
        let norm = path.replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
        let mut ino = Self::ROOT_INO;
        for part in parts {
            let inode = self._read_inode(ino)?;
            if (inode.mode & Self::S_IFMT) != Self::S_IFDIR {
                return Err(format!("not a directory in path: {}", part));
            }
            let data = self._read_inode_data(&inode)?;
            let mut found: Option<u64> = None;
            for (name, child, _ft) in Self::_parse_dirents(&data) {
                if name == part {
                    found = Some(child);
                    break;
                }
            }
            match found {
                Some(c) => ino = c,
                None => return Err(format!("{}: no such entry: {}", path, part)),
            }
        }
        Ok(ino)
    }

    fn _parse_dirents(data: &[u8]) -> Vec<(String, u64, u8)> {
        let mut out: Vec<(String, u64, u8)> = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= data.len() {
            let ino = le_u32(data, pos) as u64;
            let rec_len = le_u16(data, pos + 4) as usize;
            let name_len = data[pos + 6] as usize;
            let ftype = data[pos + 7];
            if rec_len < 8 {
                break;
            }
            let nb = &data[pos + 8..std::cmp::min(pos + 8 + name_len, data.len())];
            let name = String::from_utf8_lossy(nb).into_owned();
            if ino != 0 {
                out.push((name, ino, ftype));
            }
            pos += rec_len;
        }
        out
    }

    pub fn stat(&mut self, path: &str) -> Option<StatInfo> {
        let ino = self.resolve(path).ok()?;
        let inode = self._read_inode(ino).ok()?;
        let mode = inode.mode;
        let ftype = if mode & Self::S_IFDIR == Self::S_IFDIR {
            Self::FT_DIR
        } else if mode & Self::S_IFMT == Self::S_IFLNK {
            Self::FT_SYMLINK
        } else {
            Self::FT_REG
        };
        Some(StatInfo {
            ino,
            mode,
            size: inode.size,
            nlink: inode.nlink,
            mtime: inode.mtime,
            is_dir: (mode & Self::S_IFMT) == Self::S_IFDIR,
            is_lnk: (mode & Self::S_IFMT) == Self::S_IFLNK,
            is_reg: (mode & Self::S_IFMT) == Self::S_IFREG,
            ftype,
        })
    }

    pub fn listdir(&mut self, path: &str) -> Result<Vec<(String, u64, u8)>, Ext4Error> {
        let ino = self.resolve(path)?;
        let inode = self._read_inode(ino)?;
        if (inode.mode & Self::S_IFMT) != Self::S_IFDIR {
            return Err(format!("not a directory: {}", path));
        }
        let data = self._read_inode_data(&inode)?;
        Ok(Self::_parse_dirents(&data))
    }

    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, Ext4Error> {
        let ino = self.resolve(path)?;
        let inode = self._read_inode(ino)?;
        if (inode.mode & Self::S_IFMT) == Self::S_IFLNK {
            return self._read_inode_data(&inode);
        }
        if (inode.mode & Self::S_IFMT) != Self::S_IFREG {
            return Err(format!("not a regular file: {}", path));
        }
        self._read_inode_data(&inode)
    }

    /// Py is a generator; collect eagerly (consumers only ever iterate once).
    pub fn walk(&mut self, path: &str) -> Result<Vec<(String, Vec<String>, Vec<String>)>, Ext4Error> {
        let ino = self.resolve(path)?;
        let start = path.trim_end_matches('/').to_string();
        let start = if start.is_empty() { "/".into() } else { start };
        let mut stack: Vec<(String, u64)> = vec![(start, ino)];
        let mut out: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
        while let Some((dirpath, dir_ino)) = stack.pop() {
            let inode = self._read_inode(dir_ino)?;
            let data = self._read_inode_data(&inode)?;
            let mut dirs: Vec<String> = Vec::new();
            let mut files: Vec<String> = Vec::new();
            for (name, child, _ft) in Self::_parse_dirents(&data) {
                if name == "." || name == ".." {
                    continue;
                }
                let child_inode = self._read_inode(child)?;
                let mode = child_inode.mode;
                if (mode & Self::S_IFMT) == Self::S_IFDIR {
                    dirs.push(name.clone());
                    stack.push((Self::_ipath(&dirpath, &name), child));
                } else {
                    files.push(name);
                }
            }
            out.push((dirpath, dirs, files));
        }
        Ok(out)
    }

    fn _dir_add(&mut self, parent_ino: u64, name: &str, child_ino: u64, ftype: u8) -> Result<(), Ext4Error> {
        let nb = name.as_bytes().to_vec();
        if nb.len() > 255 {
            return Err("name too long".into());
        }
        let need = (8 + nb.len() + 3) & !3;
        let mut parent = self._read_inode(parent_ino)?;
        let mut data = self._read_inode_data(&parent)?;
        let mut pos = 0usize;
        let mut saw_entry = false;
        while pos + 8 <= data.len() {
            let ino = le_u32(&data, pos) as u64;
            let rec_len = le_u16(&data, pos + 4) as usize;
            let name_len = data[pos + 6] as usize;
            if rec_len < 8 {
                break;
            }
            saw_entry = true;
            let actual = (8 + name_len + 3) & !3;
            if ino == 0 && rec_len >= need {
                wr_u32(&mut data, pos, child_ino as u32);
                wr_u16(&mut data, pos + 4, rec_len as u16);
                data[pos + 6] = nb.len() as u8;
                data[pos + 7] = ftype;
                data[pos + 8..pos + 8 + nb.len()].copy_from_slice(&nb);
                let d = data.clone();
                self._set_inode_data(&mut parent, &d)?;
                return Ok(());
            }
            if rec_len >= actual + need {
                wr_u16(&mut data, pos + 4, actual as u16);
                let npos = pos + actual;
                wr_u32(&mut data, npos, child_ino as u32);
                wr_u16(&mut data, npos + 4, (rec_len - actual) as u16);
                data[npos + 6] = nb.len() as u8;
                data[npos + 7] = ftype;
                data[npos + 8..npos + 8 + nb.len()].copy_from_slice(&nb);
                let d = data.clone();
                self._set_inode_data(&mut parent, &d)?;
                return Ok(());
            }
            pos += rec_len;
        }
        if !saw_entry && data.len() >= self.block_size as usize {
            let mut block = vec![0u8; self.block_size as usize];
            wr_u32(&mut block, 0, child_ino as u32);
            wr_u16(&mut block, 4, self.block_size as u16);
            block[6] = nb.len() as u8;
            block[7] = ftype;
            block[8..8 + nb.len()].copy_from_slice(&nb);
            self._set_inode_data(&mut parent, &block)?;
            return Ok(());
        }
        // Py allocates a run here and then never uses it; kept for parity.
        let _orphan = self._alloc_blocks(1)?;
        let mut block = vec![0u8; self.block_size as usize];
        wr_u32(&mut block, 0, child_ino as u32);
        wr_u16(&mut block, 4, self.block_size as u16);
        block[6] = nb.len() as u8;
        block[7] = ftype;
        block[8..8 + nb.len()].copy_from_slice(&nb);
        data.extend_from_slice(&block);
        self._set_inode_data(&mut parent, &data)
    }

    fn _dir_remove(&mut self, parent_ino: u64, name: &str) -> Result<bool, Ext4Error> {
        let nb = name.as_bytes().to_vec();
        let mut parent = self._read_inode(parent_ino)?;
        let mut data = self._read_inode_data(&parent)?;
        let mut pos = 0usize;
        let mut prev: Option<usize> = None;
        while pos + 8 <= data.len() {
            let ino = le_u32(&data, pos) as u64;
            let rec_len = le_u16(&data, pos + 4) as usize;
            let name_len = data[pos + 6] as usize;
            if rec_len < 8 {
                break;
            }
            if ino != 0 && data[pos + 8..pos + 8 + name_len] == nb[..] {
                match prev {
                    Some(p) => {
                        let prev_rec = le_u16(&data, p + 4) as usize;
                        wr_u16(&mut data, p + 4, (prev_rec + rec_len) as u16);
                    }
                    None => {
                        wr_u32(&mut data, pos, 0);
                    }
                }
                let d = data.clone();
                self._set_inode_data(&mut parent, &d)?;
                return Ok(true);
            }
            prev = Some(pos);
            pos += rec_len;
        }
        Ok(false)
    }

    pub fn write_file(&mut self, path: &str, data: &[u8], mode: u16) -> Result<u64, Ext4Error> {
        self._require_writable()?;
        let (parent_path, name) = Self::_split(path)?;
        let parent_ino = self.resolve(&parent_path)?;
        let mut parent = self._read_inode(parent_ino)?;
        if (parent.mode & Self::S_IFMT) != Self::S_IFDIR {
            return Err(format!("parent is not a directory: {}", parent_path));
        }
        let pdata = self._read_inode_data(&parent)?;
        for (existing_name, existing_ino, _ft) in Self::_parse_dirents(&pdata) {
            if existing_name == name {
                let mut inode = self._read_inode(existing_ino)?;
                if (inode.mode & Self::S_IFMT) != Self::S_IFREG {
                    return Err(format!("exists and is not a file: {}", path));
                }
                self._set_inode_data(&mut inode, data)?;
                return Ok(existing_ino);
            }
        }
        let ino = self._alloc_inode()?;
        let mut inode = Inode {
            ino,
            raw: self._new_inode_raw(Self::S_IFREG | mode, 1),
            mode: Self::S_IFREG | mode,
            size: 0,
            atime: 0,
            ctime: 0,
            mtime: 0,
            nlink: 1,
            blocks: 0,
            flags: 0,
            iblock: vec![0u8; 60],
        };
        self._set_inode_data(&mut inode, data)?;
        self._dir_add(parent_ino, &name, ino, Self::FT_REG)?;
        Ok(ino)
    }

    pub fn mkdir(&mut self, path: &str, mode: u16) -> Result<u64, Ext4Error> {
        self._require_writable()?;
        let (parent_path, name) = Self::_split(path)?;
        let parent_ino = self.resolve(&parent_path)?;
        let mut parent = self._read_inode(parent_ino)?;
        if (parent.mode & Self::S_IFMT) != Self::S_IFDIR {
            return Err(format!("parent is not a directory: {}", parent_path));
        }
        let pdata = self._read_inode_data(&parent)?;
        for (existing_name, _ino, _ft) in Self::_parse_dirents(&pdata) {
            if existing_name == name {
                return Err(format!("already exists: {}", path));
            }
        }
        let ino = self._alloc_inode()?;
        let mut inode = Inode {
            ino,
            raw: self._new_inode_raw(Self::S_IFDIR | mode, 2),
            mode: Self::S_IFDIR | mode,
            size: 0,
            atime: 0,
            ctime: 0,
            mtime: 0,
            nlink: 2,
            blocks: 0,
            flags: 0,
            iblock: vec![0u8; 60],
        };
        let mut block = vec![0u8; self.block_size as usize];
        wr_u32(&mut block, 0, ino as u32);
        wr_u16(&mut block, 4, 12);
        block[6] = 1;
        block[7] = Self::FT_DIR;
        block[8] = b'.';
        wr_u32(&mut block, 12, parent_ino as u32);
        wr_u16(&mut block, 16, (self.block_size - 12) as u16);
        block[18] = 2;
        block[19] = Self::FT_DIR;
        block[20] = b'.';
        block[21] = b'.';
        self._set_inode_data(&mut inode, &block)?;
        self._dir_add(parent_ino, &name, ino, Self::FT_DIR)?;
        let mut parent = self._read_inode(parent_ino)?;
        parent.nlink += 1;
        let now = unix_now();
        parent.ctime = now;
        parent.mtime = now;
        let p = parent.clone();
        self._write_inode(&p)?;
        let g = (ino - 1) / self.inodes_per_group as u64;
        self.groups[g as usize].used_dirs += 1;
        self._write_gdt(g)?;
        Ok(ino)
    }

    pub fn symlink(&mut self, target: &str, path: &str) -> Result<u64, Ext4Error> {
        self._require_writable()?;
        let tb = target.as_bytes().to_vec();
        if tb.len() > 60 {
            return Err("symlink target too long (max 60 bytes)".into());
        }
        let (parent_path, name) = Self::_split(path)?;
        let parent_ino = self.resolve(&parent_path)?;
        let ino = self._alloc_inode()?;
        let mut raw = self._new_inode_raw(Self::S_IFLNK | 0o777, 1);
        raw[0x28..0x28 + tb.len()].copy_from_slice(&tb);
        wr_u32(&mut raw, 4, tb.len() as u32);
        let loc = self._inode_loc(ino)?;
        self.disk.write(loc, &raw)?;
        self._dir_add(parent_ino, &name, ino, Self::FT_SYMLINK)?;
        Ok(ino)
    }

    pub fn unlink(&mut self, path: &str) -> Result<(), Ext4Error> {
        self._require_writable()?;
        let (parent_path, name) = Self::_split(path)?;
        let parent_ino = self.resolve(&parent_path)?;
        let ino = self.resolve(path)?;
        let inode = self._read_inode(ino)?;
        if (inode.mode & Self::S_IFMT) == Self::S_IFDIR {
            return Err(format!("is a directory: {} (use rmdir)", path));
        }
        if !self._dir_remove(parent_ino, &name)? {
            return Err(format!("dirent not found: {}", path));
        }
        let mut runs: Vec<(u64, u32)> = Vec::new();
        if let Ok(ext) = self._inode_extents(&inode) {
            for (_lg, p, ln) in ext {
                runs.push((p, ln));
            }
        }
        self._free_blocks(&runs)?;
        self._free_inode(ino)?;
        let now = unix_now();
        let mut parent = self._read_inode(parent_ino)?;
        parent.ctime = now;
        parent.mtime = now;
        let p = parent.clone();
        self._write_inode(&p)?;
        self._sync_sb()
    }

    pub fn rmdir(&mut self, path: &str) -> Result<(), Ext4Error> {
        self._require_writable()?;
        let (parent_path, name) = Self::_split(path)?;
        let parent_ino = self.resolve(&parent_path)?;
        let ino = self.resolve(path)?;
        let inode = self._read_inode(ino)?;
        if (inode.mode & Self::S_IFMT) != Self::S_IFDIR {
            return Err(format!("not a directory: {}", path));
        }
        let idata = self._read_inode_data(&inode)?;
        let entries: Vec<_> = Self::_parse_dirents(&idata)
            .into_iter()
            .filter(|e| e.0 != "." && e.0 != "..")
            .collect();
        if !entries.is_empty() {
            return Err(format!("directory not empty: {}", path));
        }
        if !self._dir_remove(parent_ino, &name)? {
            return Err(format!("dirent not found: {}", path));
        }
        let runs = self._inode_extents(&inode)?;
        let free: Vec<(u64, u32)> = runs.into_iter().map(|(_lg, p, ln)| (p, ln)).collect();
        self._free_blocks(&free)?;
        self._free_inode(ino)?;
        let mut parent = self._read_inode(parent_ino)?;
        parent.nlink -= 1;
        let now = unix_now();
        parent.ctime = now;
        parent.mtime = now;
        let p = parent.clone();
        self._write_inode(&p)?;
        let g = (ino - 1) / self.inodes_per_group as u64;
        self.groups[g as usize].used_dirs -= 1;
        self._write_gdt(g)?;
        self._sync_sb()
    }
}

// ---- vhdx CLI verbs (Py 3975-4350) ----

/// Py returns `(disk, Ext4Fs(disk))` sharing one file handle; here Ext4Fs
/// owns the disk, so callers close via `fs.disk.close()`.
fn _vhdx_open(path: &str, writable: bool) -> Result<Ext4Fs, Ext4Error> {
    let disk = match VhdxDisk::new(path, writable) {
        Ok(d) => d,
        Err(e) => {
            let mode = if writable { "read-write" } else { "read-only" };
            return Err(format!(
                "cannot open {} ({}): file is locked - stop WSA first \
                 (WsaClient.exe /shutdown) and retry ({})",
                path, mode, e
            ));
        }
    };
    if disk.ext4_base < 0 {
        return Err(format!("no ext4 filesystem detected in {}", path));
    }
    Ext4Fs::new(disk)
}

fn _vhdx_backup_once(path: &str) {
    let bak = format!("{}.preedit.bak", path);
    if !Path::new(&bak).exists() {
        _log(&format!("Backup: {} -> {}", path, bak));
        let _ = fs::copy(path, &bak);
    } else {
        _log(&format!("Backup already exists: {}", bak));
    }
}

pub fn vhdx_info(paths: &[String]) -> i32 {
    _debug(&format!("vhdx_info({:?})", paths));
    let mut rc = 0;
    let mut files: Vec<String> = Vec::new();
    for p in paths {
        let meta = fs::metadata(p);
        if meta.map(|m| m.is_dir()).unwrap_or(false) {
            let mut names: Vec<String> = Vec::new();
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if n.to_lowercase().ends_with(".vhdx") {
                        names.push(n);
                    }
                }
            }
            names.sort();
            for n in names {
                files.push(format!("{}\\{}", p, n));
            }
        } else {
            files.push(p.clone());
        }
    }
    if files.is_empty() {
        println!("No .vhdx files found");
        return 1;
    }
    for p in files {
        let mut disk = match VhdxDisk::new(&p, false) {
            Ok(d) => d,
            Err(e) => {
                println!("{}: ERROR {}", p, e);
                rc = 1;
                continue;
            }
        };
        let info = disk.info();
        let get = |k: &str| -> f64 {
            info.iter()
                .find(|(kk, _)| kk == k)
                .and_then(|(_, v)| match v {
                    Json::Num(n) => Some(*n),
                    _ => None,
                })
                .unwrap_or(0.0)
        };
        println!("{}", p);
        println!("  file size       : {}", get("file_size") as u64);
        println!("  virtual size    : {}", get("virtual_size") as u64);
        println!(
            "  sectors         : logical={} physical={}",
            get("logical_sector") as u64,
            get("physical_sector") as u64
        );
        let ext4_base = get("ext4_base") as i64;
        if ext4_base >= 0 {
            match Ext4Fs::new(disk) {
                Ok(fsx) => {
                    println!("  filesystem      : ext4");
                    println!("  ext4 base       : 0x{:x}", ext4_base);
                    println!("  block size      : {}", fsx.block_size);
                    println!(
                        "  blocks          : {} (free {})",
                        fsx.blocks_count,
                        fsx.free_blocks()
                    );
                    println!(
                        "  inodes          : {} (free {})",
                        fsx.inodes_count,
                        fsx.free_inodes()
                    );
                    println!(
                        "  state           : {} ({})",
                        fsx.state,
                        if fsx.state == 1 { "clean" } else { "dirty" }
                    );
                    println!(
                        "  writable        : {}",
                        if fsx.writable() { "yes" } else { "no" }
                    );
                }
                Err(e) => {
                    println!("  filesystem      : ext4 detected, parse error: {}", e);
                    rc = 1;
                }
            }
        } else {
            println!("  filesystem      : none detected");
        }
        disk.close();
    }
    rc
}

pub fn vhdx_ls(args: &[String]) -> i32 {
    _debug(&format!("vhdx_ls({:?})", args));
    let vhdx = &args[0];
    let target = if args.len() > 1 { args[1].as_str() } else { "/" };
    let mut fsx = match _vhdx_open(vhdx, false) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    match fsx.listdir(target) {
        Ok(entries) => {
            for (name, ino, ftype) in entries {
                let kind = match ftype {
                    Ext4Fs::FT_DIR => "d",
                    Ext4Fs::FT_SYMLINK => "l",
                    _ => "-",
                };
                println!("{} {:>8} {}", kind, ino, name);
            }
            fsx.disk.close();
            0
        }
        Err(e) => {
            println!("{}", e);
            fsx.disk.close();
            1
        }
    }
}

/// Recursively extract image directory `src` to host folder `dst`.
fn _extract_dir_to_host(fsx: &mut Ext4Fs, src: &str, dst: &str) -> Result<usize, String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {}", dst, e))?;
    let base = src.trim_end_matches('/').to_string();
    let base = if base.is_empty() {
        String::new()
    } else {
        base
    };
    let mut count = 0usize;
    let walk = fsx.walk(src).map_err(|e| e.to_string())?;
    for (dirpath, _dirs, files) in walk {
        let rel = if !base.is_empty() && dirpath.len() >= base.len() {
            dirpath[base.len()..].trim_matches('/').to_string()
        } else {
            String::new()
        };
        let out_dir = if !rel.is_empty() {
            format!("{}\\{}", dst, rel.replace('/', "\\"))
        } else {
            dst.to_string()
        };
        fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir {}: {}", out_dir, e))?;
        for fn_ in files {
            let full = Ext4Fs::_ipath(&dirpath, &fn_);
            let data = fsx.read_file(&full).map_err(|e| e.to_string())?;
            fs::write(format!("{}\\{}", out_dir, fn_), &data)
                .map_err(|e| format!("write: {}", e))?;
            count += 1;
        }
    }
    Ok(count)
}

/// Zip image path `src` (a file or a whole subtree) into host `zip_path`.
fn _extract_tree_to_zip(fsx: &mut Ext4Fs, src: &str, zip_path: &str) -> Result<usize, String> {
    let st = fsx.stat(src);
    if let Some(s) = st {
        if s.is_reg {
            let data = fsx.read_file(src).map_err(|e| e.to_string())?;
            let name = src.trim_start_matches('/').to_string();
            let blob = zip_build(&[(name, 0, data)]);
            fs::write(zip_path, blob).map_err(|e| format!("write: {}", e))?;
            return Ok(1);
        }
    }
    let mut entries: Vec<(String, u32, Vec<u8>)> = Vec::new();
    let walk = fsx.walk(if src.is_empty() { "/" } else { src }).map_err(|e| e.to_string())?;
    for (dirpath, _dirs, files) in walk {
        for fn_ in files {
            let full = Ext4Fs::_ipath(&dirpath, &fn_);
            let data = fsx.read_file(&full).map_err(|e| e.to_string())?;
            entries.push((full.trim_start_matches('/').to_string(), 0, data));
        }
    }
    let count = entries.len();
    let blob = zip_build(&entries);
    fs::write(zip_path, blob).map_err(|e| format!("write: {}", e))?;
    Ok(count)
}

/// Create every missing ancestor directory of `path` inside the image.
fn _ensure_dir(fsx: &mut Ext4Fs, path: &str) -> Result<(), Ext4Error> {
    let norm = path.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
    let mut cur = String::new();
    for part in parts {
        cur = format!("{}/{}", cur, part);
        match fsx.stat(&cur) {
            None => {
                fsx.mkdir(&cur, 0o755)?;
            }
            Some(st) => {
                if !st.is_dir {
                    return Err(format!("not a directory in path: {}", cur));
                }
            }
        }
    }
    Ok(())
}

pub fn vhdx_extract(args: &[String]) -> i32 {
    _debug(&format!("vhdx_extract({:?})", args));
    if args.is_empty() {
        println!(
            "usage: --vhdx-extract VHDX [SRC] [DST]   \
             (SRC omitted or / = whole disk -> folder)"
        );
        return 2;
    }
    let vhdx = &args[0];
    let (src, dst) = match args.len() {
        1 => ("/".to_string(), None),
        2 => (args[1].clone(), None),
        _ => (args[1].clone(), Some(args[2].clone())),
    };
    let mut fsx = match _vhdx_open(vhdx, false) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let rc = if src == "/" || src.is_empty() {
        let dst = dst.unwrap_or_else(|| {
            let stem = Path::new(vhdx.trim_end_matches(['/', '\\']))
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if stem.is_empty() {
                "extracted".to_string()
            } else {
                stem
            }
        });
        match _extract_dir_to_host(&mut fsx, "/", &dst) {
            Ok(count) => {
                _log(&format!("Extracted whole disk -> {} ({} files)", dst, count));
                0
            }
            Err(e) => {
                println!("{}", e);
                1
            }
        }
    } else {
        let st = fsx.stat(&src);
        match st {
            None => {
                println!("not found in image: {}", src);
                1
            }
            Some(s) if s.is_reg => {
                let dst = dst.unwrap_or_else(|| {
                    let stem = Path::new(src.trim_end_matches('/'))
                        .file_name()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if stem.is_empty() {
                        "extracted.bin".to_string()
                    } else {
                        stem
                    }
                });
                match fsx.read_file(&src) {
                    Ok(data) => {
                        let n = data.len();
                        if let Err(e) = fs::write(&dst, &data) {
                            println!("write {}: {}", dst, e);
                            1
                        } else {
                            _log(&format!("Extracted {} -> {} ({} bytes)", src, dst, n));
                            0
                        }
                    }
                    Err(e) => {
                        println!("{}", e);
                        1
                    }
                }
            }
            Some(s) if s.is_dir => {
                let dst = dst.unwrap_or_else(|| {
                    let stem = Path::new(src.trim_end_matches('/'))
                        .file_name()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if stem.is_empty() {
                        "extracted".to_string()
                    } else {
                        stem
                    }
                });
                match _extract_dir_to_host(&mut fsx, &src, &dst) {
                    Ok(count) => {
                        _log(&format!("Extracted {} files from {} -> {}", count, src, dst));
                        0
                    }
                    Err(e) => {
                        println!("{}", e);
                        1
                    }
                }
            }
            Some(_) => {
                println!("unsupported type: {}", src);
                1
            }
        }
    };
    fsx.disk.close();
    rc
}

pub fn vhdx_extract_file(args: &[String]) -> i32 {
    _debug(&format!("vhdx_extract_file({:?})", args));
    if args.len() < 2 {
        println!("usage: --vhdx-extract-file VHDX SRC [DST]");
        return 2;
    }
    let vhdx = &args[0];
    let src = &args[1];
    let mut fsx = match _vhdx_open(vhdx, false) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let rc = match fsx.stat(src) {
        None => {
            println!("not found in image: {}", src);
            1
        }
        Some(s) if !s.is_reg => {
            println!("not a regular file: {}", src);
            1
        }
        Some(_) => {
            let dst = if args.len() > 2 {
                args[2].clone()
            } else {
                let stem = Path::new(src.trim_end_matches('/'))
                    .file_name()
                    .map(|x| x.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if stem.is_empty() {
                    "extracted.bin".to_string()
                } else {
                    stem
                }
            };
            match fsx.read_file(src) {
                Ok(data) => {
                    let n = data.len();
                    if let Err(e) = fs::write(&dst, &data) {
                        println!("write {}: {}", dst, e);
                        1
                    } else {
                        _log(&format!("Extracted {} -> {} ({} bytes)", src, dst, n));
                        0
                    }
                }
                Err(e) => {
                    println!("{}", e);
                    1
                }
            }
        }
    };
    fsx.disk.close();
    rc
}

pub fn vhdx_extract_dir(args: &[String]) -> i32 {
    _debug(&format!("vhdx_extract_dir({:?})", args));
    if args.len() < 2 {
        println!("usage: --vhdx-extract-dir VHDX SRC [DST]");
        return 2;
    }
    let vhdx = &args[0];
    let src = &args[1];
    let mut fsx = match _vhdx_open(vhdx, false) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let rc = match fsx.stat(src) {
        None => {
            println!("not found in image: {}", src);
            1
        }
        Some(s) if !s.is_dir => {
            println!("not a directory: {}", src);
            1
        }
        Some(_) => {
            let dst = if args.len() > 2 {
                args[2].clone()
            } else {
                let stem = Path::new(src.trim_end_matches('/'))
                    .file_name()
                    .map(|x| x.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if stem.is_empty() {
                    "extracted".to_string()
                } else {
                    stem
                }
            };
            match _extract_dir_to_host(&mut fsx, src, &dst) {
                Ok(count) => {
                    _log(&format!("Extracted {} files from {} -> {}", count, src, dst));
                    0
                }
                Err(e) => {
                    println!("{}", e);
                    1
                }
            }
        }
    };
    fsx.disk.close();
    rc
}

pub fn vhdx_zip(args: &[String]) -> i32 {
    _debug(&format!("vhdx_zip({:?})", args));
    if args.len() < 2 {
        println!(
            "usage: --vhdx-zip VHDX [SRC] DST   \
             (SRC omitted or / = whole disk; DST ends in .zip)"
        );
        return 2;
    }
    let vhdx = &args[0];
    let (src, dst) = if args.len() >= 3 {
        (args[1].clone(), args[2].clone())
    } else {
        ("/".to_string(), args[1].clone())
    };
    let mut fsx = match _vhdx_open(vhdx, false) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let rc = match fsx.stat(&src) {
        None => {
            println!("not found in image: {}", src);
            1
        }
        Some(_) => match _extract_tree_to_zip(&mut fsx, &src, &dst) {
            Ok(count) => {
                _log(&format!("Zipped {} file(s) from {} -> {}", count, src, dst));
                0
            }
            Err(e) => {
                println!("{}", e);
                1
            }
        },
    };
    fsx.disk.close();
    rc
}

pub fn vhdx_tree(args: &[String]) -> i32 {
    _debug(&format!("vhdx_tree({:?})", args));
    let vhdx = &args[0];
    let target = if args.len() > 1 { args[1].as_str() } else { "/" };
    let mut fsx = match _vhdx_open(vhdx, false) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    fn walk_print(fsx: &mut Ext4Fs, path: &str, depth: usize) {
        let entries = match fsx.listdir(path) {
            Ok(e) => e,
            Err(_) => return,
        };
        for (name, ino, ftype) in entries {
            if name == "." || name == ".." {
                continue;
            }
            let kind = match ftype {
                Ext4Fs::FT_DIR => "d",
                Ext4Fs::FT_SYMLINK => "l",
                _ => "-",
            };
            let full = Ext4Fs::_ipath(path, &name);
            println!("{}{} {:>8} {}", "  ".repeat(depth), kind, ino, full);
            if ftype == Ext4Fs::FT_DIR {
                walk_print(fsx, &full, depth + 1);
            }
        }
    }
    walk_print(&mut fsx, target, 0);
    fsx.disk.close();
    0
}

pub fn vhdx_put(args: &[String]) -> i32 {
    _debug(&format!("vhdx_put({:?})", args));
    if args.len() != 3 {
        println!("usage: --vhdx-put VHDX LOCAL DEST");
        return 2;
    }
    let (vhdx, local, dest) = (&args[0], &args[1], &args[2]);
    if !Path::new(local).is_file() {
        println!("local file not found: {}", local);
        return 1;
    }
    _vhdx_backup_once(vhdx);
    let mut fsx = match _vhdx_open(vhdx, true) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let data = match fs::read(local) {
        Ok(d) => d,
        Err(e) => {
            println!("read {}: {}", local, e);
            fsx.disk.close();
            return 1;
        }
    };
    let mut dest = dest.replace('\\', "/");
    if dest.ends_with('/') {
        let base = Path::new(local)
            .file_name()
            .map(|x| x.to_string_lossy().into_owned())
            .unwrap_or_default();
        dest = dest + &base;
    }
    let n = data.len();
    let rc = match fsx.write_file(&dest, &data, 0o644) {
        Ok(_) => {
            fsx.commit();
            _log(&format!("Written {} bytes -> {}", n, dest));
            0
        }
        Err(e) => {
            println!("{}", e);
            1
        }
    };
    fsx.disk.close();
    rc
}

pub fn vhdx_put_folder(args: &[String]) -> i32 {
    _debug(&format!("vhdx_put_folder({:?})", args));
    if args.len() < 2 {
        println!("usage: --vhdx-put-folder VHDX LOCALDIR [DESTDIR]");
        return 2;
    }
    let vhdx = &args[0];
    let localdir = &args[1];
    let mut destdir = if args.len() > 2 {
        args[2].clone()
    } else {
        "/".to_string()
    };
    let meta = match fs::metadata(localdir) {
        Ok(m) if m.is_dir() => m,
        _ => {
            println!("local directory not found: {}", localdir);
            return 1;
        }
    };
    let _ = meta;
    destdir = destdir.replace('\\', "/");
    destdir = destdir.trim_end_matches('/').to_string();
    _vhdx_backup_once(vhdx);
    let mut fsx = match _vhdx_open(vhdx, true) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let mut count = 0usize;
    let mut stack: Vec<(String, String)> = vec![(localdir.to_string(), String::new())];
    let mut rc = 0;
    while let Some((dirpath, rel)) = stack.pop() {
        let rd = match fs::read_dir(&dirpath) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut subdirs: Vec<(String, String)> = Vec::new();
        let mut file_names: Vec<String> = Vec::new();
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if p.is_dir() {
                let child_rel = if rel.is_empty() {
                    fname.clone()
                } else {
                    format!("{}/{}", rel, fname)
                };
                subdirs.push((p.to_string_lossy().into_owned(), child_rel));
            } else {
                file_names.push(fname);
            }
        }
        file_names.sort();
        let mut img_dir = destdir.clone();
        for part in rel.split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if img_dir.is_empty() {
                img_dir = format!("/{}", part);
            } else {
                img_dir = format!("{}/{}", img_dir, part);
            }
        }
        if !img_dir.is_empty() {
            if let Err(e) = _ensure_dir(&mut fsx, &img_dir) {
                println!("{}", e);
                rc = 1;
                break;
            }
        }
        for fn_ in file_names {
            let dest = if img_dir.is_empty() {
                format!("/{}", fn_)
            } else {
                format!("{}/{}", img_dir, fn_)
            };
            let full = format!("{}\\{}", dirpath, fn_);
            match fs::read(&full) {
                Ok(data) => match fsx.write_file(&dest, &data, 0o644) {
                    Ok(_) => count += 1,
                    Err(e) => {
                        println!("{}", e);
                        rc = 1;
                    }
                },
                Err(e) => {
                    println!("read {}: {}", full, e);
                    rc = 1;
                }
            }
        }
        stack.extend(subdirs);
    }
    if rc == 0 {
        fsx.commit();
        _log(&format!(
            "Injected {} file(s) from {} -> {}",
            count,
            localdir,
            if destdir.is_empty() { "/" } else { &destdir }
        ));
    }
    fsx.disk.close();
    rc
}

pub fn vhdx_mkdir(args: &[String]) -> i32 {
    _debug(&format!("vhdx_mkdir({:?})", args));
    if args.len() != 2 {
        println!("usage: --vhdx-mkdir VHDX DIR");
        return 2;
    }
    let (vhdx, target) = (&args[0], &args[1]);
    _vhdx_backup_once(vhdx);
    let mut fsx = match _vhdx_open(vhdx, true) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let rc = if fsx.stat(target).is_some() {
        println!("already exists: {}", target);
        1
    } else {
        match _ensure_dir(&mut fsx, target) {
            Ok(()) => {
                fsx.commit();
                _log(&format!("Created directory {}", target));
                0
            }
            Err(e) => {
                println!("{}", e);
                1
            }
        }
    };
    fsx.disk.close();
    rc
}

pub fn vhdx_rm(args: &[String]) -> i32 {
    _debug(&format!("vhdx_rm({:?})", args));
    if args.len() != 2 {
        println!("usage: --vhdx-rm VHDX PATH");
        return 2;
    }
    let (vhdx, target) = (&args[0], &args[1]);
    _vhdx_backup_once(vhdx);
    let mut fsx = match _vhdx_open(vhdx, true) {
        Ok(f) => f,
        Err(e) => {
            println!("{}", e);
            return 1;
        }
    };
    let rc = match fsx.stat(target) {
        None => {
            println!("not found in image: {}", target);
            1
        }
        Some(s) if s.is_dir => match fsx.rmdir(target) {
            Ok(()) => {
                _log(&format!("Removed directory {}", target));
                0
            }
            Err(e) => {
                println!("{}", e);
                1
            }
        },
        Some(_) => match fsx.unlink(target) {
            Ok(()) => {
                _log(&format!("Removed file {}", target));
                0
            }
            Err(e) => {
                println!("{}", e);
                1
            }
        },
    };
    if rc == 0 {
        fsx.commit();
    }
    fsx.disk.close();
    rc
}

// ---- WSA detection / kill / adb (Py 4353-4673) ----

/// ADB_PATH = resource_path(os.path.join("assets", "adb.exe"))
pub fn adb_path() -> String {
    resource_path("assets/adb.exe")
}

fn sleep_secs(secs: u64) {
    std::thread::sleep(Duration::from_secs(secs));
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct WSADetector;

impl WSADetector {
    pub fn is_installed() -> bool {
        _debug("WSADetector.is_installed()");
        let args: Vec<String> = [
            "powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "Get-AppxPackage *WindowsSubsystemForAndroid* \
             | Select-Object -ExpandProperty PackageFamilyName"
                .to_string(),
        ]
        .to_vec();
        match run_capture(&args, Some(10)) {
            Ok(r) => r.stdout.trim().contains("WindowsSubsystemForAndroid"),
            Err(_) => false,
        }
    }

    pub fn find_path() -> Option<String> {
        _debug("WSADetector.find_path()");
        let args: Vec<String> = [
            "powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "Get-AppxPackage *WindowsSubsystemForAndroid* \
             | Select-Object -ExpandProperty InstallLocation"
                .to_string(),
        ]
        .to_vec();
        if let Ok(r) = run_capture(&args, Some(10)) {
            let loc = r.stdout.trim().to_string();
            _debug(&format!("  PowerShell output: {}", loc));
            if !loc.is_empty() && Path::new(&loc).is_dir() && Self::_validate(&loc) {
                _debug(&format!("  find_path() -> {}", loc));
                return Some(loc);
            }
        }
        let local = env::var("LOCALAPPDATA").unwrap_or_default();
        if !local.is_empty() {
            for sub in [
                format!("Microsoft\\WindowsApps\\{}", WSA_FAMILY),
                WSA_FAMILY.to_string(),
            ] {
                let p = format!("{}\\{}", local, sub);
                if Path::new(&p).is_dir() && Self::_validate(&p) {
                    _debug(&format!("  find_path() -> {}", p));
                    return Some(p);
                }
            }
        }
        _debug("  find_path() -> None");
        None
    }

    fn _validate(path: &str) -> bool {
        let required = [
            "WsaClient\\WsaClient.exe",
            "Tools\\kernel",
            "system.vhdx",
        ];
        let result = required
            .iter()
            .all(|f| Path::new(path).join(f).exists());
        _debug(&format!("_validate({}) -> {}", path, result));
        result
    }

    pub fn initrd_path(wsa_path: &str) -> String {
        let p = format!("{}\\Tools\\initrd.img", wsa_path);
        _debug(&format!("initrd_path() -> {}", p));
        p
    }

    /// [{"name", "path", "size"}] for every .vhdx under the known roots.
    pub fn vhdx_list(wsa_path: Option<&str>) -> Vec<(String, String, u64)> {
        _debug("WSADetector.vhdx_list()");
        let mut roots: Vec<String> = Vec::new();
        match wsa_path {
            Some(p) => roots.push(p.to_string()),
            None => {
                if let Some(loc) = Self::find_path() {
                    roots.push(loc);
                }
            }
        }
        let local = env::var("LOCALAPPDATA").unwrap_or_default();
        if !local.is_empty() {
            roots.push(format!("{}\\Packages\\{}\\LocalCache", local, WSA_FAMILY));
        }
        let mut seen: Vec<String> = Vec::new();
        let mut out: Vec<(String, String, u64)> = Vec::new();
        for root in roots {
            if root.is_empty() || !Path::new(&root).is_dir() {
                continue;
            }
            let mut names: Vec<String> = Vec::new();
            if let Ok(rd) = fs::read_dir(&root) {
                for e in rd.flatten() {
                    names.push(e.file_name().to_string_lossy().into_owned());
                }
            }
            names.sort();
            for name in names {
                if !name.to_lowercase().ends_with(".vhdx") {
                    continue;
                }
                let p = format!("{}\\{}", root, name);
                let key = p.to_lowercase();
                if seen.contains(&key) || !Path::new(&p).is_file() {
                    continue;
                }
                seen.push(key);
                let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                out.push((name, p, size));
            }
        }
        _debug(&format!("  found {} vhdx", out.len()));
        out
    }

    pub fn is_running() -> bool {
        _debug("WSADetector.is_running()");
        let args: Vec<String> = [
            "tasklist".to_string(),
            "/FI".to_string(),
            "IMAGENAME eq WsaClient.exe".to_string(),
        ]
        .to_vec();
        match run_capture(&args, Some(5)) {
            Ok(r) => {
                let result = r.stdout.contains("WsaClient.exe");
                _debug(&format!("is_running() -> {}", result));
                result
            }
            Err(_) => {
                _debug("is_running() -> False (exception)");
                false
            }
        }
    }

    pub fn ensure_running() -> bool {
        _debug("ensure_running()");
        for _attempt in 0..3 {
            if Self::is_running() {
                return true;
            }
            let args: Vec<String> = [
                "powershell.exe".to_string(),
                "-NoProfile".to_string(),
                "-Command".to_string(),
                "Start-Process 'wsa://system'".to_string(),
            ]
            .to_vec();
            let _ = run_cmd_args(&args, false, Some(10));
            sleep_secs(12);
        }
        Self::is_running()
    }

    pub fn check_root() -> bool {
        _debug("WSADetector.check_root()");
        let args: Vec<String> = [
            "adb".to_string(),
            "shell".to_string(),
            "su -c 'id'".to_string(),
        ]
        .to_vec();
        match run_capture(&args, Some(10)) {
            Ok(r) => {
                let result = r.stdout.contains("uid=0");
                _debug(&format!("check_root() -> {}", result));
                result
            }
            Err(_) => {
                _debug("check_root() -> False (exception)");
                false
            }
        }
    }
}

pub struct KillWSA;

impl KillWSA {
    pub fn kill_all() {
        _debug("KillWSA.kill_all()");
        let args: Vec<String> = [
            "WsaClient.exe".to_string(),
            "/shutdown".to_string(),
        ]
        .to_vec();
        match run_cmd_args(&args, false, Some(5)) {
            Ok(_) => _debug("  WsaClient.exe /shutdown sent"),
            Err(_) => _debug("  WsaClient.exe /shutdown failed"),
        }
        sleep_secs(1);
        let ps_cmd = "Get-CimInstance Win32_Process | \
                      Where-Object { ($_.Name -match \"powershell.exe\" -or \
                      $_.Name -match \"pwsh.exe\") \
                      -and $_.CommandLine -match \"Install.ps1\" } | \
                      ForEach-Object { Stop-Process -Id $_.ProcessId -Force }";
        let ps_args: Vec<String> = [
            "powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            ps_cmd.to_string(),
        ]
        .to_vec();
        let _ = run_cmd_args(&ps_args, false, Some(10));
        for target in [
            "WsaClient.exe",
            "WindowsSubsystemForAndroid.exe",
            "adb.exe",
            "vmmemWSA.exe",
            "WsaService.exe",
            "vmwp.exe",
            "vmconnect.exe",
        ] {
            let args: Vec<String> = [
                "taskkill".to_string(),
                "/F".to_string(),
                "/IM".to_string(),
                target.to_string(),
                "/T".to_string(),
            ]
            .to_vec();
            match run_cmd_args(&args, false, Some(5)) {
                Ok(_) => _debug(&format!("  taskkill {} sent", target)),
                Err(_) => {}
            }
        }
        _debug("KillWSA.kill_all() waiting 5s...");
        sleep_secs(5);
    }

    pub fn wait_file_free(file_path: &str, timeout: u64) -> bool {
        let start = now_secs();
        while now_secs() - start < timeout as f64 {
            match fs::File::open(file_path) {
                Ok(mut f) => {
                    let mut b = [0u8; 1];
                    let _ = f.read(&mut b);
                    return true;
                }
                Err(_) => sleep_secs(2),
            }
        }
        false
    }
}

pub struct ADBManager {
    pub device: String,
}

impl ADBManager {
    pub fn new(device: Option<&str>) -> ADBManager {
        ADBManager {
            device: device
                .filter(|d| !d.is_empty())
                .unwrap_or(ADB_DEVICE)
                .to_string(),
        }
    }

    fn _run(&self, args: &[String], timeout: u64) -> String {
        let mut cmd: Vec<String> = vec![adb_path()];
        cmd.extend_from_slice(args);
        match run_capture(&cmd, Some(timeout)) {
            Ok(r) => r.stdout,
            Err(_) => String::new(),
        }
    }

    /// Wait until Android reports sys.boot_completed=1, then check
    /// `pm list packages -s` for every package - the package must be
    /// installed as a SYSTEM app (a plain user install does not count).
    /// Returns [(pkg, bool)]; empty means boot could not be confirmed.
    pub fn verify_boot_and_packages(
        &self,
        packages: &[String],
        log: &mut dyn FnMut(&str),
        timeout: u64,
        poll: u64,
    ) -> Vec<(String, bool)> {
        let deadline = now_secs() + timeout as f64;
        loop {
            self._run(&["connect".into(), self.device.clone()], 10);
            let out = self._run(&["shell".into(), "getprop".into(), "sys.boot_completed".into()], 10);
            if out.trim().replace('\r', "") == "1" {
                break;
            }
            if now_secs() >= deadline {
                log(&format!(
                    "Verification skipped: WSA boot not confirmed within {}s \
                     (is adb available?)",
                    timeout
                ));
                return Vec::new();
            }
            sleep_secs(poll);
        }
        log("WSA boot completed - verifying SYSTEM install");
        let mut result: Vec<(String, bool)> = Vec::new();
        for pkg in packages {
            let out = self._run(
                &[
                    "shell".into(),
                    "pm".into(),
                    "list".into(),
                    "packages".into(),
                    "-s".into(),
                    pkg.clone(),
                ],
                10,
            );
            let found = out.replace('\r', "").contains(&format!("package:{}", pkg));
            if found {
                result.push((pkg.clone(), true));
                log(&format!(
                    "Verified: {} is installed as a SYSTEM app",
                    pkg
                ));
                continue;
            }
            let plain = self._run(
                &[
                    "shell".into(),
                    "pm".into(),
                    "list".into(),
                    "packages".into(),
                    pkg.clone(),
                ],
                10,
            );
            let user_only = plain.replace('\r', "").contains(&format!("package:{}", pkg));
            result.push((pkg.clone(), false));
            if user_only {
                log(&format!(
                    "NOT a system app: {} is installed as USER app only",
                    pkg
                ));
                log("  The system module was not merged yet - reboot WSA \
                     once more and re-check.");
            } else {
                log(&format!("NOT visible yet: {}", pkg));
                log("  The module is merged at the next post-fs-data - \
                     reboot WSA once more and re-check.");
            }
            log("  Boot diagnostics: adb root; cat /data/adb/lsp-boot.log");
        }
        result
    }

    /// Wait for boot, then poll `pm list packages -s` until none of
    /// `packages` is still listed as a SYSTEM package.
    pub fn verify_system_removed(
        &self,
        packages: &[String],
        log: &mut dyn FnMut(&str),
        timeout: u64,
        poll: u64,
    ) -> Vec<(String, bool)> {
        let deadline = now_secs() + timeout as f64;
        loop {
            self._run(&["connect".into(), self.device.clone()], 10);
            let out = self._run(&["shell".into(), "getprop".into(), "sys.boot_completed".into()], 10);
            if out.trim().replace('\r', "") == "1" {
                break;
            }
            if now_secs() >= deadline {
                log(&format!(
                    "Verification skipped: WSA boot not confirmed within {}s \
                     (is adb available?)",
                    timeout
                ));
                return Vec::new();
            }
            sleep_secs(poll);
        }
        log("WSA boot completed - verifying system removal");
        let mut pending: Vec<String> = packages.to_vec();
        let deadline = now_secs() + timeout as f64;
        while !pending.is_empty() && now_secs() < deadline {
            let mut still: Vec<String> = Vec::new();
            for pkg in pending.iter() {
                let out = self._run(
                    &[
                        "shell".into(),
                        "pm".into(),
                        "list".into(),
                        "packages".into(),
                        "-s".into(),
                        pkg.clone(),
                    ],
                    10,
                );
                if out.replace('\r', "").contains(&format!("package:{}", pkg)) {
                    still.push(pkg.clone());
                }
            }
            pending = still;
            if !pending.is_empty() {
                sleep_secs(poll);
            }
        }
        let mut result: Vec<(String, bool)> = Vec::new();
        for pkg in packages {
            let removed = !pending.contains(pkg);
            result.push((pkg.clone(), removed));
            if removed {
                log(&format!(
                    "Verified: {} is no longer a system app \
                     (a later user reinstall stays separate)",
                    pkg
                ));
            } else {
                log(&format!(
                    "STILL a system app: {} - the boot handler has not \
                     removed it yet",
                    pkg
                ));
            }
        }
        result
    }

    pub fn is_recovery(&self) -> bool {
        let out = self._run(&["devices".into()], 10);
        out.contains(&format!("{}\trecovery", self.device))
    }

    pub fn connect_and_check_recovery(&self) -> bool {
        if !Path::new(&adb_path()).exists() {
            return false;
        }
        self._run(&["connect".into(), self.device.clone()], 10);
        sleep_secs(2);
        let out = self._run(&["devices".into()], 10);
        out.contains(&format!("{}\trecovery", self.device))
    }

    pub fn wait_for_recovery(&self) -> bool {
        loop {
            self._run(&["connect".into(), self.device.clone()], 10);
            let out = self._run(&["devices".into()], 10);
            if out.contains(&format!("{}\trecovery", self.device)) {
                return true;
            }
            sleep_secs(2);
        }
    }
}

// =========================================================================
// GUI: eframe/egui 0.31 port of the PySide6 windows
// (single eframe window, overlay screens; Qt paint/hit-test logic ported
//  at reference coordinates, scaled like QPainter.scale(sx, sy))
// =========================================================================

use eframe::egui::{self, Align, Align2, Color32, FontId, Pos2, Rect, Rounding, Stroke, TextureHandle, Vec2};

pub fn gui_rgb(c: (u8, u8, u8)) -> Color32 {
    Color32::from_rgb(c.0, c.1, c.2)
}

pub fn gui_font(px: f32) -> FontId {
    FontId::proportional(px)
}

/// Qt drawText(QRect, align, text): position by alignment inside rect.
pub fn gui_text(p: &egui::Painter, rect: Rect, text: &str, color: Color32, size: f32, ha: Align, va: Align) {
    let x = match ha {
        Align::Min => rect.min.x,
        Align::Center => rect.center().x,
        Align::Max => rect.max.x,
    };
    let y = match va {
        Align::Min => rect.min.y,
        Align::Center => rect.center().y,
        Align::Max => rect.max.y,
    };
    p.text(Pos2::new(x, y), Align2::new(ha, va), text, gui_font(size), color);
}

pub fn gui_rrect_fill(p: &egui::Painter, rect: Rect, r: f32, color: Color32) {
    p.rect_filled(rect, Rounding::same(r), color);
}

pub fn gui_rrect_stroke(p: &egui::Painter, rect: Rect, r: f32, stroke: Stroke) {
    p.rect_stroke(rect, Rounding::same(r), stroke);
}

/// Rounded path with only the requested corners rounded (Qt quadTo header).
pub fn gui_top_rounded(p: &egui::Painter, rect: Rect, r: f32, fill: Color32) {
    let rounding = Rounding {
        nw: r,
        ne: r,
        sw: 0.0,
        se: 0.0,
    };
    p.rect_filled(rect, rounding, fill);
}

pub fn gui_line(p: &egui::Painter, a: Pos2, b: Pos2, color: Color32, width: f32) {
    p.line_segment([a, b], Stroke::new(width, color));
}

pub fn gui_contains(r: (i32, i32, i32, i32), x: f32, y: f32) -> bool {
    x >= r.0 as f32 && x <= (r.0 + r.2) as f32 && y >= r.1 as f32 && y <= (r.1 + r.3) as f32
}

/// Scale a screen point into the reference coordinate system of a widget
/// whose content box is `local` and whose reference size is (rw, rh).
pub fn to_ref(pos: Pos2, local: Rect, rw: f32, rh: f32) -> Pos2 {
    let sx = rw / local.width().max(1.0);
    let sy = rh / local.height().max(1.0);
    Pos2::new((pos.x - local.min.x) * sx, (pos.y - local.min.y) * sy)
}

// Geometry constants from the Python painter (Py 1517-1521).
pub const ICON_RECT: (f32, f32, f32, f32) = (29.0, 18.0, 60.0, 60.0);
pub const TITLE_RECT: (f32, f32, f32, f32) = (123.0, 25.0, 430.0, 52.0);
pub const CLOSE_CENTER: (f32, f32) = (1950.0, 47.0);
pub const CLOSE_HALF: f32 = 16.0;
pub const LOGO_RECT: (f32, f32, f32, f32) = (854.0, 417.0, 292.0, 287.0);

pub fn rect_of(t: (f32, f32, f32, f32)) -> Rect {
    Rect::from_min_size(Pos2::new(t.0, t.1), Vec2::new(t.2, t.3))
}

/// Load assets/wsa_twrp_logo.png once, like QPixmap(str(LOGO_PATH)).
pub fn load_logo(ctx: &egui::Context) -> Option<TextureHandle> {
    static LOGO: Mutex<Option<Option<TextureHandle>>> = Mutex::new(None);
    let mut slot = LOGO.lock().unwrap();
    if slot.is_none() {
        let path = logo_path();
        let loaded = std::fs::read(&path).ok().and_then(|bytes| {
            let img = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().ok()?;
            let mut buf = vec![0u8; img.buffer_size()];
            let mut reader = img.next_frame(&mut buf).ok()?;
            let info = reader.info();
            let size = [info.width as usize, info.height as usize];
            let color = match info.color_type {
                png::ColorType::Rgba => egui::ColorImage::from_rgba_unmultiplied(size, &buf),
                png::ColorType::Rgb => {
                    let mut rgba = Vec::with_capacity(size[0] * size[1] * 4);
                    for px in buf.chunks(3) {
                        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                    egui::ColorImage::from_rgba_unmultiplied(size, &rgba)
                }
                _ => return None,
            };
            Some(ctx.load_texture("wsa_twrp_logo", color, Default::default()))
        });
        *slot = Some(loaded);
    }
    slot.as_ref().unwrap().as_ref().map(|t| t.clone())
}

// ---- RecoveryWindow (Py 4676-4836) ----

/// Cross-thread stand-in for RecoverySignals (Qt Signal str/float/()).
pub struct RecoverySignals {
    log_q: Mutex<Vec<String>>,
    close_q: std::sync::atomic::AtomicBool,
    progress_q: Mutex<Option<f64>>,
}

impl RecoverySignals {
    pub fn new() -> RecoverySignals {
        RecoverySignals {
            log_q: Mutex::new(Vec::new()),
            close_q: std::sync::atomic::AtomicBool::new(false),
            progress_q: Mutex::new(None),
        }
    }
    pub fn emit_log(&self, msg: String) {
        self.log_q.lock().unwrap().push(msg);
    }
    pub fn emit_close(&self) {
        self.close_q.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn emit_progress(&self, value: f64) {
        *self.progress_q.lock().unwrap() = Some(value);
    }
}

pub struct RecoveryWindow {
    pub signals: std::sync::Arc<RecoverySignals>,
    pub status_text: String,
    pub bottom_text: String,
    pub progress_value: f32,
    pub show_progress_fill: bool,
    pub open: bool,
    last_anim: std::time::Instant,
}

impl RecoveryWindow {
    pub fn new() -> RecoveryWindow {
        RecoveryWindow {
            signals: std::sync::Arc::new(RecoverySignals::new()),
            status_text: "Starting...".into(),
            bottom_text: "Starting Window Subsystem For Android\u{2122} Into Twrp Recovery".into(),
            progress_value: 0.0,
            show_progress_fill: true,
            open: true,
            last_anim: std::time::Instant::now(),
        }
    }

    pub fn update_log(&self, msg: &str) {
        self.signals.emit_log(msg.to_string());
    }
    pub fn request_close(&self) {
        self.signals.emit_close();
    }

    /// Drain signals, animate (QTimer 50ms, +0.02), paint; false = closed.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        // _on_log_update / _on_progress_update / close signal
        let logs: Vec<String> = {
            let mut q = self.signals.log_q.lock().unwrap();
            std::mem::take(&mut *q)
        };
        for m in logs {
            self.status_text = m;
        }
        if let Some(v) = self.signals.progress_q.lock().unwrap().take() {
            self.progress_value = v as f32;
        }
        if self.signals.close_q.load(std::sync::atomic::Ordering::Relaxed) {
            self.open = false;
        }
        // _animate_progress: every 50ms +0.02, wrap at >1.0
        if self.last_anim.elapsed() >= Duration::from_millis(50) {
            self.last_anim = std::time::Instant::now();
            self.progress_value += 0.02;
            if self.progress_value > 1.0 {
                self.progress_value = 0.0;
            }
        }

        let mut close_clicked = false;
        let mut drag: Option<Vec2> = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let p = ui.painter();
                let sx = rect.width() / REFERENCE_WIDTH as f32;
                let sy = rect.height() / REFERENCE_HEIGHT as f32;
                let s = sx.min(sy);
                // content box preserving aspect, centered
                let cw = REFERENCE_WIDTH as f32 * s;
                let ch = REFERENCE_HEIGHT as f32 * s;
                let local = Rect::from_center_size(rect.center(), Vec2::new(cw, ch));

                // pointer in reference coords
                let ptr = ui.input(|i| i.pointer.latest_pos());
                let ref_ptr = ptr.map(|pt| to_ref(pt, local, REFERENCE_WIDTH as f32, REFERENCE_HEIGHT as f32));
                let clicked = ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
                if let (Some(rp), true) = (ref_ptr, clicked) {
                    let dx = rp.x - CLOSE_CENTER.0;
                    let dy = rp.y - CLOSE_CENTER.1;
                    if dx.abs() + dy.abs() <= 28.0 {
                        close_clicked = true;
                    } else if rp.y <= HEADER_HEIGHT as f32 {
                        if let Some(screen) = ptr {
                            drag = Some(screen - local.min);
                        }
                    }
                }

                // paint in local (reference-scaled) space
                let tp = p.with_clip_rect(local);
                let map = |x: f32, y: f32| -> Pos2 {
                    Pos2::new(local.min.x + x * s, local.min.y + y * s)
                };
                let mapr = |t: (f32, f32, f32, f32)| -> Rect {
                    Rect::from_min_size(map(t.0, t.1), Vec2::new(t.2 * s, t.3 * s))
                };

                // outer = window path
                let outer = Rect::from_min_max(
                    map(1.5, 1.5),
                    map(REFERENCE_WIDTH as f32 - 1.5, REFERENCE_HEIGHT as f32 - 1.5),
                );
                tp.rect_filled(outer, Rounding::same(WINDOW_RADIUS as f32 * s), gui_rgb(MAIN_COLOR));
                // header path (top rounded)
                let header = Rect::from_min_max(
                    map(1.5, 1.5),
                    map(REFERENCE_WIDTH as f32 - 1.5, HEADER_HEIGHT as f32),
                );
                let hr = WINDOW_RADIUS as f32 * s;
                tp.rect_filled(
                    header,
                    Rounding {
                        nw: hr,
                        ne: hr,
                        sw: 0.0,
                        se: 0.0,
                    },
                    gui_rgb(HEADER_COLOR),
                );

                // logo + icon
                if let Some(tex) = load_logo(ctx) {
                    let img_p = |t: (f32, f32, f32, f32)| {
                        let r = mapr(t);
                        tp.image(r, tex.id(), Rect::from_min_max(Pos2::ZERO, Pos2::ONE), Color32::WHITE);
                    };
                    img_p(LOGO_RECT);
                    img_p(ICON_RECT);
                }

                // title
                gui_text(
                    &tp,
                    mapr(TITLE_RECT),
                    APP_NAME,
                    gui_rgb(TITLE_COLOR),
                    TITLE_FONT_SIZE as f32 * s,
                    Align::Min,
                    Align::Center,
                );

                // close X: pen QColor(232,232,232) width 4 round
                let cx = CLOSE_CENTER.0;
                let cy = CLOSE_CENTER.1;
                let col = Color32::from_rgb(232, 232, 232);
                gui_line(
                    &tp,
                    map(cx - CLOSE_HALF, cy - CLOSE_HALF),
                    map(cx + CLOSE_HALF, cy + CLOSE_HALF),
                    col,
                    4.0 * s,
                );
                gui_line(
                    &tp,
                    map(cx + CLOSE_HALF, cy - CLOSE_HALF),
                    map(cx - CLOSE_HALF, cy + CLOSE_HALF),
                    col,
                    4.0 * s,
                );

                // progress bar
                let progress_w = (REFERENCE_WIDTH as f32 * 0.35) as i32;
                let progress_x = (REFERENCE_WIDTH - progress_w) / 2;
                let progress_y = 831.0;
                let progress_h = 8.0;
                let track = Rect::from_min_size(
                    map(progress_x as f32, progress_y),
                    Vec2::new(progress_w as f32 * s, progress_h * s),
                );
                tp.rect_filled(track, Rounding::same(4.0 * s), gui_rgb(PROGRESS_TRACK));
                if self.show_progress_fill {
                    let fill_w = track.width() * self.progress_value;
                    let fill = Rect::from_min_size(track.min, Vec2::new(fill_w, track.height()));
                    tp.rect_filled(fill, Rounding::same(4.0 * s), gui_rgb(PROGRESS_FILL));
                }

                // status text
                let status_font_size = (18.0f32).max((REFERENCE_WIDTH as f32 * 0.018) as i32 as f32);
                let status_rect = Rect::from_min_max(
                    map(0.0, progress_y + progress_h + 10.0),
                    map(
                        REFERENCE_WIDTH as f32,
                        progress_y + progress_h + 10.0 + status_font_size + 20.0,
                    ),
                );
                gui_text(
                    &tp,
                    status_rect,
                    &self.status_text,
                    gui_rgb(TEXT_COLOR),
                    status_font_size * s,
                    Align::Center,
                    Align::Min,
                );

                // bottom text
                let bottom_font_size = (20.0f32).max((REFERENCE_WIDTH as f32 * 0.018) as i32 as f32);
                let bottom_rect = Rect::from_min_max(
                    map(60.0, 1020.0),
                    map(
                        REFERENCE_WIDTH as f32 - 120.0,
                        1020.0 + bottom_font_size + 20.0,
                    ),
                );
                gui_text(
                    &tp,
                    bottom_rect,
                    &self.bottom_text,
                    gui_rgb(TEXT_COLOR),
                    bottom_font_size * s,
                    Align::Min,
                    Align::Center,
                );

                // border stroke on outer
                tp.rect_stroke(
                    outer,
                    Rounding::same(WINDOW_RADIUS as f32 * s),
                    Stroke::new(BORDER_WIDTH as f32 * s, gui_rgb(BORDER_COLOR)),
                );
            });

        if close_clicked {
            self.open = false;
        }
        let _ = drag; // frameless OS-window drag: fullscreen screen, no-op here
        self.open
    }
}

// ---- PermissionManagerWindow (Py 4839-5212) ----

#[derive(Clone, Debug)]
pub struct PermManagerResult {
    pub hide_uninstall: bool,
    pub hide_disable: bool,
    pub privapp_perms: Vec<String>,
    pub runtime_perms: Vec<String>,
    pub fixed_runtime_perms: Vec<String>,
}

#[derive(Clone)]
struct PermItem {
    perm: String,
    checked: bool,
    locked: bool,
    greyed: bool,
    cat: &'static str,
}

pub struct PermissionManagerWindow {
    pm_w: i32,
    pm_h: i32,
    pm_hdr_h: i32,
    pm_radius: i32,
    row_h: i32,
    lock_w: i32,
    perm_box_h: i32,
    package_name: String,
    app_label: String,
    result_emitted: bool,
    chk_hide_uninstall: bool,
    chk_hide_disable: bool,
    perm_checks: Vec<PermItem>,
    scroll_y: f32,
    hover_btn: Option<&'static str>,
    drag_offset: Option<Vec2>,
    // layout (Py _build_layout)
    close_rect: (i32, i32, i32, i32),
    app_label_y: i32,
    prot_label_y: i32,
    prot_box_y: i32,
    prot_chk1_y: i32,
    prot_chk2_y: i32,
    perm_label_y: i32,
    perm_box_y: i32,
    perm_content_y: i32,
    perm_box_h_live: i32,
    btn_ok_rect: (i32, i32, i32, i32),
    btn_cancel_rect: (i32, i32, i32, i32),
    pub open: bool,
    pub result: Option<Option<PermManagerResult>>, // None = still open
    offset: Vec2, // card position inside the host window
}

impl PermissionManagerWindow {
    pub fn new(package_name: &str, app_label: &str) -> PermissionManagerWindow {
        let mut w = PermissionManagerWindow {
            pm_w: 640,
            pm_h: 500,
            pm_hdr_h: 44,
            pm_radius: 16,
            row_h: 28,
            lock_w: 24,
            perm_box_h: 240,
            package_name: package_name.to_string(),
            app_label: app_label.to_string(),
            result_emitted: false,
            chk_hide_uninstall: true,
            chk_hide_disable: true,
            perm_checks: Vec::new(),
            scroll_y: 0.0,
            hover_btn: None,
            drag_offset: None,
            close_rect: (0, 0, 0, 0),
            app_label_y: 0,
            prot_label_y: 0,
            prot_box_y: 0,
            prot_chk1_y: 0,
            prot_chk2_y: 0,
            perm_label_y: 0,
            perm_box_y: 0,
            perm_content_y: 0,
            perm_box_h_live: 0,
            btn_ok_rect: (0, 0, 0, 0),
            btn_cancel_rect: (0, 0, 0, 0),
            open: true,
            result: None,
            offset: Vec2::ZERO,
        };
        let mut seen: Vec<String> = Vec::new();
        let mut push = |items: &mut Vec<PermItem>, list: &[&str], cat: &'static str, checked: bool, locked: bool, greyed: bool, seen: &mut Vec<String>| {
            for perm in list {
                if seen.iter().any(|s| s == perm) {
                    continue;
                }
                seen.push(perm.to_string());
                items.push(PermItem {
                    perm: perm.to_string(),
                    checked,
                    locked,
                    greyed,
                    cat,
                });
            }
        };
        push(&mut w.perm_checks, PRIVILEGED_PERMS, "privileged", true, true, false, &mut seen);
        push(&mut w.perm_checks, DANGEROUS_PERMS, "dangerous", true, true, false, &mut seen);
        push(&mut w.perm_checks, SPECIAL_PERMS, "special", true, false, false, &mut seen);
        push(&mut w.perm_checks, NORMAL_PERMS, "normal", false, false, true, &mut seen);
        push(&mut w.perm_checks, SIGNATURE_PERMS, "signature", false, true, true, &mut seen);
        push(&mut w.perm_checks, GMS_PERMS, "gms", false, true, true, &mut seen);
        w._build_layout();
        w
    }

    fn _build_layout(&mut self) {
        let cx = self.pm_w - 10 - 24;
        self.close_rect = (cx, 10, 24, 24);
        let mut y = self.pm_hdr_h + 8;
        self.app_label_y = y;
        y += 32;
        self.prot_label_y = y;
        y += 22;
        self.prot_box_y = y;
        self.prot_chk1_y = y + 9;
        self.prot_chk2_y = y + 9 + 30;
        y += 30 * 2 + 18;
        self.perm_label_y = y;
        y += 24;
        self.perm_box_y = y;
        self.perm_content_y = y + 8;
        self.perm_box_h_live = self.perm_box_h;
        let btn_y = self.pm_h - 50;
        self.btn_ok_rect = (self.pm_w / 2 - 130, btn_y, 120, 36);
        self.btn_cancel_rect = (self.pm_w / 2 + 10, btn_y, 120, 36);
    }

    fn _max_scroll(&self) -> f32 {
        let content_h = self.perm_checks.len() as f32 * self.row_h as f32 + 16.0;
        (content_h - self.perm_box_h_live as f32).max(0.0)
    }

    pub fn get_result(&self) -> PermManagerResult {
        let collect = |cat: &str, pred: Option<fn(&PermItem) -> bool>| -> Vec<String> {
            self.perm_checks
                .iter()
                .filter(|it| it.cat == cat && it.checked && pred.map(|f| f(it)).unwrap_or(true))
                .map(|it| it.perm.clone())
                .collect()
        };
        PermManagerResult {
            hide_uninstall: self.chk_hide_uninstall,
            hide_disable: self.chk_hide_disable,
            privapp_perms: collect("privileged", None),
            runtime_perms: self
                .perm_checks
                .iter()
                .filter(|it| it.checked && (it.cat == "dangerous" || it.cat == "special"))
                .map(|it| it.perm.clone())
                .collect(),
            fixed_runtime_perms: self
                .perm_checks
                .iter()
                .filter(|it| it.checked && it.locked && (it.cat == "dangerous" || it.cat == "special"))
                .map(|it| it.perm.clone())
                .collect(),
        }
    }

    fn _on_ok(&mut self) {
        self.result_emitted = true;
        self.result = Some(Some(self.get_result()));
        self.open = false;
    }
    fn _on_cancel(&mut self) {
        self.result_emitted = true;
        self.result = Some(None);
        self.open = false;
    }
    /// closeEvent: any close that is not OK/Cancel emits the cancelled result once.
    fn _close_event(&mut self) {
        if !self.result_emitted {
            self.result_emitted = true;
            self.result = Some(None);
        }
        self.open = false;
    }

    fn _hit_test(&self, refp: Pos2) -> Option<String> {
        let (cx, cy, cw, ch) = self.close_rect;
        if gui_contains(self.close_rect, refp.x, refp.y) {
            let _ = (cx, cy, cw, ch);
            return Some("close".into());
        }
        if gui_contains(self.btn_ok_rect, refp.x, refp.y) {
            return Some("ok".into());
        }
        if gui_contains(self.btn_cancel_rect, refp.x, refp.y) {
            return Some("cancel".into());
        }
        let bx = 20.0;
        if refp.x >= bx && refp.x <= bx + 500.0
            && refp.y >= self.prot_chk1_y as f32
            && refp.y <= self.prot_chk1_y as f32 + 20.0
        {
            return Some("prot_disable".into());
        }
        if refp.x >= bx && refp.x <= bx + 500.0
            && refp.y >= self.prot_chk2_y as f32
            && refp.y <= self.prot_chk2_y as f32 + 20.0
        {
            return Some("prot_uninstall".into());
        }
        for i in 0..self.perm_checks.len() {
            let px = 20.0;
            let py = self.perm_content_y as f32 + i as f32 * self.row_h as f32 - self.scroll_y;
            let lock_x = (self.pm_w - 60) as f32;
            if refp.x >= lock_x
                && refp.x <= lock_x + self.lock_w as f32
                && refp.y >= py
                && refp.y <= py + self.row_h as f32
            {
                if !self.perm_checks[i].greyed && self.perm_checks[i].checked {
                    return Some(format!("lock_{}", i));
                }
            }
            if refp.x >= px
                && refp.x <= px + 500.0
                && refp.y >= py
                && refp.y <= py + 20.0
            {
                return Some(format!("perm_{}", i));
            }
        }
        None
    }

    /// Draw the card and process input; returns true while open.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let mut local_rect = Rect::NOTHING;
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let host = ui.max_rect();
                // dim background like a modal
                ui.painter().rect_filled(host, 0.0, Color32::from_black_alpha(140));
                let size = Vec2::new(self.pm_w as f32, self.pm_h as f32);
                if self.offset == Vec2::ZERO {
                    self.offset = (host.size() - size) / 2.0;
                }
                let min = host.min + self.offset;
                local_rect = Rect::from_min_size(min, size);

                let ptr = ui.input(|i| i.pointer.latest_pos());
                let ref_ptr = ptr.map(|p| Pos2::new(p.x - min.x, p.y - min.y));
                let primary_down = ui.input(|i| i.pointer.button_down(egui::PointerButton::Primary));
                let primary_clicked = ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary));
                let scroll = ui.input(|i| i.raw_scroll_delta.y);

                if scroll.abs() > 0.0 && ref_ptr.map(|p| gui_contains((0, self.perm_box_y, self.pm_w, self.perm_box_h_live), p.x, p.y)).unwrap_or(false) {
                    self.scroll_y -= scroll / 3.0;
                    self.scroll_y = self.scroll_y.clamp(0.0, self._max_scroll());
                }

                // hover
                let new_hover = ref_ptr
                    .and_then(|p| self._hit_test(p))
                    .and_then(|h| match h.as_str() {
                        "ok" => Some("ok"),
                        "cancel" => Some("cancel"),
                        _ => None,
                    })
                    .map(|s| s.to_string());
                let new_hover: Option<&'static str> = match new_hover.as_deref() {
                    Some("ok") => Some("ok"),
                    Some("cancel") => Some("cancel"),
                    _ => None,
                };
                if new_hover != self.hover_btn {
                    self.hover_btn = new_hover;
                }

                // clicks
                if primary_clicked {
                    if let Some(rp) = ref_ptr {
                        let hit = self._hit_test(rp);
                        match hit.as_deref() {
                            Some("close") | Some("cancel") => self._on_cancel(),
                            Some("ok") => self._on_ok(),
                            Some(h) if h.starts_with("perm_") => {
                                let idx: usize = h[5..].parse().unwrap_or(usize::MAX);
                                if let Some(item) = self.perm_checks.get_mut(idx) {
                                    if !item.greyed {
                                        item.checked = !item.checked;
                                    }
                                }
                            }
                            Some(h) if h.starts_with("lock_") => {
                                let idx: usize = h[5..].parse().unwrap_or(usize::MAX);
                                if let Some(item) = self.perm_checks.get_mut(idx) {
                                    item.locked = !item.locked;
                                }
                            }
                            Some(h) if h.starts_with("prot_") => {
                                if h == "prot_uninstall" {
                                    self.chk_hide_uninstall = !self.chk_hide_uninstall;
                                } else if h == "prot_disable" {
                                    self.chk_hide_disable = !self.chk_hide_disable;
                                }
                            }
                            _ => {
                                if rp.y <= self.pm_hdr_h as f32 {
                                    if let Some(screen) = ptr {
                                        self.drag_offset = Some(screen - min);
                                    }
                                }
                            }
                        }
                    }
                }
                if primary_down {
                    if let (Some(drag), Some(screen)) = (self.drag_offset, ptr) {
                        let new_off = screen - drag - host.min;
                        self.offset = new_off.clamp(Vec2::ZERO, (host.size() - size).max(Vec2::ZERO));
                    }
                } else {
                    self.drag_offset = None;
                }

                // ---- painting (Qt paintEvent) ----
                let p = ui.painter();
                let outer = Rect::from_min_max(
                    min + Vec2::new(1.5, 1.5),
                    min + Vec2::new(self.pm_w as f32 - 1.5, self.pm_h as f32 - 1.5),
                );
                p.rect_filled(outer, Rounding::same(self.pm_radius as f32), gui_rgb(MAIN_COLOR));
                let header = Rect::from_min_max(
                    min + Vec2::new(1.5, 1.5),
                    min + Vec2::new(self.pm_w as f32 - 1.5, self.pm_hdr_h as f32),
                );
                let hr = self.pm_radius as f32;
                p.rect_filled(
                    header,
                    Rounding {
                        nw: hr,
                        ne: hr,
                        sw: 0.0,
                        se: 0.0,
                    },
                    gui_rgb(HEADER_COLOR),
                );
                // title
                gui_text(
                    p,
                    Rect::from_min_size(min + Vec2::new(14.0, 8.0), Vec2::new(200.0, 28.0)),
                    "Permission Manager",
                    gui_rgb(TITLE_COLOR),
                    14.0,
                    Align::Min,
                    Align::Center,
                );
                // close X (width 2)
                let cx = min.x + (self.pm_w - 22) as f32;
                let cy = min.y + 14.0;
                let col = Color32::from_rgb(232, 232, 232);
                gui_line(p, Pos2::new(cx, cy), Pos2::new(cx + 10.0, cy + 10.0), col, 2.0);
                gui_line(p, Pos2::new(cx + 10.0, cy), Pos2::new(cx, cy + 10.0), col, 2.0);
                // app label
                gui_text(
                    p,
                    Rect::from_min_size(
                        min + Vec2::new(14.0, self.app_label_y as f32),
                        Vec2::new(self.pm_w as f32 - 28.0, 28.0),
                    ),
                    &format!("{} ({})", self.app_label, self.package_name),
                    gui_rgb(TEXT_COLOR),
                    13.0,
                    Align::Min,
                    Align::Center,
                );
                // App Protection label
                gui_text(
                    p,
                    Rect::from_min_size(
                        min + Vec2::new(14.0, self.prot_label_y as f32),
                        Vec2::new(self.pm_w as f32 - 28.0, 20.0),
                    ),
                    "App Protection",
                    Color32::from_rgb(160, 160, 160),
                    11.0,
                    Align::Min,
                    Align::Center,
                );
                // protection box
                let prot_box = Rect::from_min_size(
                    min + Vec2::new(10.0, self.prot_box_y as f32),
                    Vec2::new(self.pm_w as f32 - 20.0, 70.0),
                );
                gui_rrect_stroke(p, prot_box, 6.0, Stroke::new(1.0, gui_rgb(BORDER_COLOR)));
                Self::_draw_chk_static(
                    p,
                    min + Vec2::new(20.0, self.prot_chk1_y as f32),
                    self.chk_hide_disable,
                    "Hide Disable",
                    18.0,
                );
                Self::_draw_chk_static(
                    p,
                    min + Vec2::new(20.0, self.prot_chk2_y as f32),
                    self.chk_hide_uninstall,
                    "Hide Uninstall",
                    18.0,
                );
                // permissions label
                gui_text(
                    p,
                    Rect::from_min_size(
                        min + Vec2::new(14.0, self.perm_label_y as f32),
                        Vec2::new(self.pm_w as f32 - 28.0, 20.0),
                    ),
                    &format!("Permissions ({})", self.perm_checks.len()),
                    Color32::from_rgb(160, 160, 160),
                    11.0,
                    Align::Min,
                    Align::Center,
                );
                // permissions box + clipped rows
                let perm_box = Rect::from_min_size(
                    min + Vec2::new(10.0, self.perm_box_y as f32),
                    Vec2::new(self.pm_w as f32 - 20.0, self.perm_box_h_live as f32),
                );
                gui_rrect_stroke(p, perm_box, 6.0, Stroke::new(1.0, gui_rgb(BORDER_COLOR)));
                let clip = Rect::from_min_size(
                    min + Vec2::new(14.0, self.perm_box_y as f32 + 4.0),
                    Vec2::new(self.pm_w as f32 - 28.0, self.perm_box_h_live as f32 - 8.0),
                );
                let tp = p.with_clip_rect(clip);
                for (i, item) in self.perm_checks.iter().enumerate() {
                    let cy = min.y + self.perm_content_y as f32 + i as f32 * self.row_h as f32 - self.scroll_y;
                    if item.greyed {
                        gui_text(
                            &tp,
                            Rect::from_min_size(
                                Pos2::new(min.x + 44.0, cy),
                                Vec2::new(self.pm_w as f32 - 120.0, 16.0),
                            ),
                            &item.perm,
                            Color32::from_rgb(100, 100, 100),
                            11.0,
                            Align::Min,
                            Align::Center,
                        );
                        gui_text(
                            &tp,
                            Rect::from_min_size(
                                Pos2::new(min.x + (self.pm_w - 70) as f32, cy + 2.0),
                                Vec2::new(50.0, 16.0),
                            ),
                            "auto",
                            Color32::from_rgb(80, 80, 80),
                            9.0,
                            Align::Max,
                            Align::Center,
                        );
                    } else {
                        Self::_draw_square_chk_static(
                            &tp,
                            min + Vec2::new(20.0, cy - min.y),
                            item.checked,
                            &item.perm,
                            self.pm_w,
                        );
                        if item.checked {
                            let lock_x = min.x + (self.pm_w - 60) as f32;
                            Self::_draw_lock_static(
                                &tp,
                                Pos2::new(lock_x, cy),
                                item.locked,
                                self.lock_w,
                            );
                        }
                    }
                }
                // buttons
                Self::_draw_btn_static(
                    p,
                    Rect::from_min_size(
                        min + Vec2::new(self.btn_ok_rect.0 as f32, self.btn_ok_rect.1 as f32),
                        Vec2::new(self.btn_ok_rect.2 as f32, self.btn_ok_rect.3 as f32),
                    ),
                    "Install",
                    true,
                    self.hover_btn == Some("ok"),
                );
                Self::_draw_btn_static(
                    p,
                    Rect::from_min_size(
                        min + Vec2::new(self.btn_cancel_rect.0 as f32, self.btn_cancel_rect.1 as f32),
                        Vec2::new(self.btn_cancel_rect.2 as f32, self.btn_cancel_rect.3 as f32),
                    ),
                    "Cancel",
                    false,
                    self.hover_btn == Some("cancel"),
                );
                // border
                p.rect_stroke(
                    outer,
                    Rounding::same(self.pm_radius as f32),
                    Stroke::new(2.0, gui_rgb(BORDER_COLOR)),
                );
            });
        let _ = local_rect;
        if !self.open {
            self._close_event();
        }
        self.open
    }

    fn _draw_chk_static(p: &egui::Painter, pos: Pos2, checked: bool, text: &str, sz: f32) {
        let rect = Rect::from_min_size(pos, Vec2::new(sz, sz));
        if checked {
            p.rect_filled(rect, Rounding::same(3.0), gui_rgb(PROGRESS_FILL));
            gui_text(p, rect, "\u{2713}", Color32::WHITE, sz - 7.0, Align::Center, Align::Center);
        } else {
            gui_rrect_stroke(p, rect, 3.0, Stroke::new(1.0, Color32::from_rgb(120, 120, 120)));
        }
        gui_text(
            p,
            Rect::from_min_size(pos + Vec2::new(sz + 6.0, 0.0), Vec2::new(500.0, sz)),
            text,
            gui_rgb(TEXT_COLOR),
            11.0,
            Align::Min,
            Align::Center,
        );
    }

    fn _draw_square_chk_static(p: &egui::Painter, pos: Pos2, checked: bool, text: &str, pm_w: i32) {
        let sz = 16.0;
        let rect = Rect::from_min_size(pos, Vec2::new(sz, sz));
        if checked {
            p.rect_filled(rect, Rounding::same(3.0), gui_rgb(PROGRESS_FILL));
            gui_text(p, rect, "\u{2713}", Color32::WHITE, 10.0, Align::Center, Align::Center);
        } else {
            gui_rrect_stroke(p, rect, 3.0, Stroke::new(1.0, Color32::from_rgb(120, 120, 120)));
        }
        gui_text(
            p,
            Rect::from_min_size(
                pos + Vec2::new(sz + 6.0, 0.0),
                Vec2::new(pm_w as f32 - pos.x - sz - 80.0, sz),
            ),
            text,
            gui_rgb(TEXT_COLOR),
            11.0,
            Align::Min,
            Align::Center,
        );
    }

    fn _draw_lock_static(p: &egui::Painter, pos: Pos2, locked: bool, lock_w: i32) {
        let sz = lock_w as f32;
        let rect = Rect::from_min_size(pos, Vec2::new(sz, sz));
        let (glyph, color) = if locked {
            ("\u{1F512}", Color32::from_rgb(255, 180, 0))
        } else {
            ("\u{1F513}", Color32::from_rgb(120, 120, 120))
        };
        gui_text(p, rect, glyph, color, 14.0, Align::Center, Align::Center);
    }

    fn _draw_btn_static(p: &egui::Painter, rect: Rect, text: &str, is_ok: bool, hovered: bool) {
        if is_ok {
            let fill = if hovered {
                Color32::from_rgb(180, 70, 220)
            } else {
                gui_rgb(PROGRESS_FILL)
            };
            p.rect_filled(rect, Rounding::same(8.0), fill);
        } else {
            let fill = if hovered {
                Color32::from_rgb(50, 50, 50)
            } else {
                Color32::TRANSPARENT
            };
            if hovered {
                p.rect_filled(rect, Rounding::same(8.0), fill);
            } else {
                gui_rrect_stroke(p, rect, 8.0, Stroke::new(1.0, gui_rgb(BORDER_COLOR)));
            }
        }
        let color = if is_ok { Color32::WHITE } else { gui_rgb(TEXT_COLOR) };
        gui_text(p, rect, text, color, 12.0, Align::Center, Align::Center);
    }
}

// ---- shared dialog shell: QMessageBox / QFileDialog stand-ins ----------

pub fn fmt_size(count: u64) -> String {
    if count >= 1024 * 1024 {
        format!("{:.1} MB", count as f64 / (1024.0 * 1024.0))
    } else if count >= 1024 {
        format!("{:.1} KB", count as f64 / 1024.0)
    } else {
        format!("{} B", count)
    }
}

pub fn kind_label(mode: u32) -> &'static str {
    match mode & 0o170000 {
        0o040000 => "Folder",
        0o120000 => "Symlink",
        0o100000 => "File",
        _ => "Other",
    }
}

#[derive(Clone)]
pub struct MsgBox {
    pub title: String,
    pub text: String,
    pub warning: bool,
}

#[derive(Clone)]
pub struct FolderPicker {
    pub title: String,
    pub cur: PathBuf,
    /// Some(None) = cancelled, Some(Some(dir)) = chosen
    pub done: Option<Option<String>>,
    pub last_click: std::time::Instant,
}

/// QMessageBox.question(...)
#[derive(Clone)]
pub struct ConfirmBox {
    pub title: String,
    pub text: String,
}

/// QInputDialog.getText(...)
#[derive(Clone)]
pub struct TextBox {
    pub title: String,
    pub label: String,
    pub initial: Option<String>,
    pub password: bool,
}

/// QMessageBox with N buttons (_open_unknown's 3-way box)
#[derive(Clone)]
pub struct ChoiceBox {
    pub title: String,
    pub text: String,
    pub info: String,
    pub options: Vec<String>,
}

/// QInputDialog.getItem(...)
#[derive(Clone)]
pub struct ItemBox {
    pub title: String,
    pub label: String,
    pub items: Vec<String>,
}

/// QFileDialog.getOpenFileNames(...) - multi-select open
#[derive(Clone)]
pub struct MultiFilePicker {
    pub title: String,
    pub cur: PathBuf,
    /// Some(None) = cancelled, Some(paths) = chosen
    pub done: Option<Option<Vec<String>>>,
}

/// QFileDialog.getOpenFileName / getSaveFileName(...)
#[derive(Clone)]
pub struct FilePicker {
    pub title: String,
    pub cur: PathBuf,
    pub save_mode: bool,
    /// Some(None) = cancelled, Some(Some(path)) = chosen
    pub done: Option<Option<String>>,
}

pub struct GuiShell {
    pub msgs: Vec<MsgBox>,
    pub picker: Option<FolderPicker>,
    pub confirm: Vec<ConfirmBox>,
    pub confirm_result: Option<bool>,
    pub text_req: Vec<TextBox>,
    pub text_value: Option<String>,
    pub text_result: Option<Option<String>>,
    pub file_req: Vec<FilePicker>,
    pub file_name: Option<String>,
    pub choice_req: Vec<ChoiceBox>,
    pub choice_result: Option<usize>,
    pub item_req: Vec<ItemBox>,
    pub item_value: Option<String>,
    pub item_result: Option<Option<String>>,
    pub multi_req: Vec<MultiFilePicker>,
    pub multi_sel: Vec<String>,
    pub multi_result: Option<Option<Vec<String>>>,
}

fn shell() -> &'static Mutex<GuiShell> {
    static S: OnceLock<Mutex<GuiShell>> = OnceLock::new();
    S.get_or_init(|| {
        Mutex::new(GuiShell {
            msgs: Vec::new(),
            picker: None,
            confirm: Vec::new(),
            confirm_result: None,
            text_req: Vec::new(),
            text_value: None,
            text_result: None,
            file_req: Vec::new(),
            file_name: None,
            choice_req: Vec::new(),
            choice_result: None,
            item_req: Vec::new(),
            item_value: None,
            item_result: None,
            multi_req: Vec::new(),
            multi_sel: Vec::new(),
            multi_result: None,
        })
    })
}

/// QMessageBox.information(...)
pub fn msg_info(title: &str, text: &str) {
    shell().lock().unwrap().msgs.push(MsgBox {
        title: title.to_string(),
        text: text.to_string(),
        warning: false,
    });
}

/// QMessageBox.warning(...)
pub fn msg_warning(title: &str, text: &str) {
    shell().lock().unwrap().msgs.push(MsgBox {
        title: title.to_string(),
        text: text.to_string(),
        warning: true,
    });
}

/// QFileDialog.getExistingDirectory(...) - async: poll take_folder_result().
pub fn ask_folder(title: &str) {
    let cur = env::current_dir().unwrap_or_else(|_| PathBuf::from("\\"));
    shell().lock().unwrap().picker = Some(FolderPicker {
        title: title.to_string(),
        cur,
        done: None,
        last_click: std::time::Instant::now(),
    });
}

pub fn take_folder_result() -> Option<Option<String>> {
    let mut sh = shell().lock().unwrap();
    match sh.picker.as_ref().and_then(|p| p.done.clone()) {
        Some(v) => {
            sh.picker = None;
            Some(v)
        }
        None => None,
    }
}

/// QMessageBox.question(...) - async: poll take_confirm_result().
pub fn ask_confirm(title: &str, text: &str) {
    shell().lock().unwrap().confirm.push(ConfirmBox {
        title: title.to_string(),
        text: text.to_string(),
    });
}

pub fn take_confirm_result() -> Option<bool> {
    let mut sh = shell().lock().unwrap();
    let v = sh.confirm_result.take();
    v
}

/// QInputDialog.getText(...) - async: poll take_text_result().
pub fn ask_text(title: &str, label: &str) {
    ask_text_init(title, label, None, false);
}

/// QInputDialog.getText(..., text=initial) - async: poll take_text_result().
pub fn ask_text_init(title: &str, label: &str, initial: Option<&str>, password: bool) {
    let mut sh = shell().lock().unwrap();
    sh.text_req.push(TextBox {
        title: title.to_string(),
        label: label.to_string(),
        initial: initial.map(|s| s.to_string()),
        password,
    });
    sh.text_value = None;
    sh.text_result = None;
}

/// QInputDialog.getText(..., EchoMode.Password) - async: poll take_text_result().
pub fn ask_password(title: &str, label: &str) {
    ask_text_init(title, label, None, true);
}

pub fn take_text_result() -> Option<Option<String>> {
    let mut sh = shell().lock().unwrap();
    sh.text_result.take()
}

/// QMessageBox with several buttons (Py: QMessageBox.question with Yes/No/No...)
/// - async: poll take_choice_result().
pub fn ask_choice(title: &str, text: &str, info: &str, options: &[&str]) {
    let mut sh = shell().lock().unwrap();
    sh.choice_req.push(ChoiceBox {
        title: title.to_string(),
        text: text.to_string(),
        info: info.to_string(),
        options: options.iter().map(|s| s.to_string()).collect(),
    });
    sh.choice_result = None;
}

/// Returns the picked button index, or None while the box is open.
pub fn take_choice_result() -> Option<usize> {
    let mut sh = shell().lock().unwrap();
    sh.choice_result.take()
}

/// QInputDialog.getItem(...) - async: poll take_item_result().
pub fn ask_item(title: &str, label: &str, items: &[String], current: usize) {
    let mut sh = shell().lock().unwrap();
    sh.item_req.push(ItemBox {
        title: title.to_string(),
        label: label.to_string(),
        items: items.to_vec(),
    });
    sh.item_value = Some(
        items
            .get(current)
            .cloned()
            .or_else(|| items.first().cloned())
            .unwrap_or_default(),
    );
    sh.item_result = None;
}

pub fn take_item_result() -> Option<Option<String>> {
    let mut sh = shell().lock().unwrap();
    sh.item_result.take()
}

/// QFileDialog.getOpenFileName(...) - async: poll take_file_result().
pub fn ask_open_file(title: &str) {
    let cur = env::current_dir().unwrap_or_else(|_| PathBuf::from("\\"));
    let mut sh = shell().lock().unwrap();
    sh.file_req.push(FilePicker {
        title: title.to_string(),
        cur,
        save_mode: false,
        done: None,
    });
    sh.file_name = None;
}

/// QFileDialog.getSaveFileName(...) - async: poll take_file_result().
pub fn ask_save_file(title: &str) {
    let cur = env::current_dir().unwrap_or_else(|_| PathBuf::from("\\"));
    let mut sh = shell().lock().unwrap();
    sh.file_req.push(FilePicker {
        title: title.to_string(),
        cur,
        save_mode: true,
        done: None,
    });
    sh.file_name = None;
}

/// QFileDialog.getOpenFileNames(...) - multi-select open - async: poll
/// take_files_result().
pub fn ask_open_files(title: &str) {
    let cur = env::current_dir().unwrap_or_else(|_| PathBuf::from("\\"));
    let mut sh = shell().lock().unwrap();
    sh.multi_req.push(MultiFilePicker {
        title: title.to_string(),
        cur,
        done: None,
    });
    sh.multi_sel = Vec::new();
    sh.multi_result = None;
}

pub fn take_files_result() -> Option<Option<Vec<String>>> {
    let mut sh = shell().lock().unwrap();
    match sh.multi_req.first().and_then(|p| p.done.clone()) {
        Some(v) => {
            sh.multi_req.remove(0);
            sh.multi_sel = Vec::new();
            Some(v)
        }
        None => None,
    }
}

pub fn take_file_result() -> Option<Option<String>> {
    let mut sh = shell().lock().unwrap();
    match sh.file_req.first().and_then(|p| p.done.clone()) {
        Some(v) => {
            sh.file_req.remove(0);
            sh.file_name = None;
            Some(v)
        }
        None => None,
    }
}

pub fn has_modal() -> bool {
    let sh = shell().lock().unwrap();
    !sh.msgs.is_empty()
        || sh.picker.is_some()
        || !sh.confirm.is_empty()
        || !sh.text_req.is_empty()
        || !sh.file_req.is_empty()
        || !sh.choice_req.is_empty()
        || !sh.item_req.is_empty()
        || !sh.multi_req.is_empty()
}

/// Render the queued message boxes / folder picker on top of everything.
pub fn show_shell_overlays(ctx: &egui::Context) {
    // QMessageBox.question -> confirm box
    let confirm = shell().lock().unwrap().confirm.first().cloned();
    if let Some(c) = confirm {
        let mut answer: Option<bool> = None;
        let size = Vec2::new(420.0, 160.0);
        egui::Area::new(egui::Id::new("shell_confirm"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&c.title).strong().size(14.0));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&c.text).size(12.0));
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("No").clicked() {
                            answer = Some(false);
                        }
                        if ui.button("Yes").clicked() {
                            answer = Some(true);
                        }
                    });
                });
            });
        if let Some(a) = answer {
            shell().lock().unwrap().confirm.remove(0);
            let mut sh = shell().lock().unwrap();
            sh.confirm_result = Some(a);
        }
    }
    // QInputDialog.getText -> text input
    let text_req = shell().lock().unwrap().text_req.first().cloned();
    if let Some(t) = text_req {
        let mut done: Option<Option<String>> = None;
        {
            // seed the buffer once with the requested initial text
            let mut sh = shell().lock().unwrap();
            if sh.text_value.is_none() {
                sh.text_value = t.initial.clone();
            }
        }
        let mut value = shell()
            .lock()
            .unwrap()
            .text_value
            .clone()
            .unwrap_or_default();
        let size = Vec2::new(400.0, 150.0);
        egui::Area::new(egui::Id::new("shell_text"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&t.title).strong().size(14.0));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&t.label).size(12.0));
                    ui.add_space(6.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut value).password(t.password),
                    );
                    resp.request_focus();
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            done = Some(None);
                        }
                        if ui.button("OK").clicked() {
                            done = Some(Some(value.clone()));
                        }
                    });
                });
            });
        // keep the edited text across frames
        shell().lock().unwrap().text_value = Some(value);
        if let Some(d) = done {
            let mut sh = shell().lock().unwrap();
            sh.text_req.remove(0);
            sh.text_result = d;
            sh.text_value = None;
        }
    }
    // QMessageBox with N buttons -> choice box (Py _open_unknown)
    let choice_req = shell().lock().unwrap().choice_req.first().cloned();
    if let Some(c) = choice_req {
        let mut picked: Option<usize> = None;
        let size = Vec2::new(460.0, 190.0);
        egui::Area::new(egui::Id::new("shell_choice"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&c.title).strong().size(14.0));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&c.text).size(12.0));
                    if !c.info.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(&c.info)
                                .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                                .size(11.0),
                        );
                    }
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        for (i, opt) in c.options.iter().enumerate().rev() {
                            if ui.button(opt).clicked() {
                                picked = Some(i);
                            }
                        }
                    });
                });
            });
        if let Some(i) = picked {
            let mut sh = shell().lock().unwrap();
            sh.choice_req.remove(0);
            sh.choice_result = Some(i);
        }
    }
    // QInputDialog.getItem -> item picker
    let item_req = shell().lock().unwrap().item_req.first().cloned();
    if let Some(it) = item_req {
        let mut done: Option<Option<String>> = None;
        let mut value = shell()
            .lock()
            .unwrap()
            .item_value
            .clone()
            .unwrap_or_default();
        let size = Vec2::new(400.0, 300.0);
        egui::Area::new(egui::Id::new("shell_item"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&it.title).strong().size(14.0));
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&it.label).size(12.0));
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .id_salt("item_list")
                        .max_height(180.0)
                        .show(ui, |ui| {
                            for item in &it.items {
                                if ui.selectable_label(value == *item, item).clicked() {
                                    value = item.clone();
                                }
                            }
                        });
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            done = Some(None);
                        }
                        if ui.button("OK").clicked() {
                            done = Some(Some(value.clone()));
                        }
                    });
                });
            });
        shell().lock().unwrap().item_value = Some(value);
        if let Some(d) = done {
            let mut sh = shell().lock().unwrap();
            sh.item_req.remove(0);
            sh.item_result = d;
            sh.item_value = None;
        }
    }
    // QFileDialog.getOpenFileName / getSaveFileName -> file picker
    let file_req = shell().lock().unwrap().file_req.first().cloned();
    if let Some(f) = file_req {
        let size = Vec2::new(560.0, 440.0);
        let mut action: Option<Option<String>> = None;
        let mut enter: Option<PathBuf> = None;
        let mut name = shell()
            .lock()
            .unwrap()
            .file_name
            .clone()
            .unwrap_or_default();
        egui::Area::new(egui::Id::new("shell_file"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&f.title).strong().size(14.0));
                    ui.separator();
                    ui.label(egui::RichText::new(f.cur.to_string_lossy()).size(12.0));
                    ui.add_space(4.0);
                    if ui.button("Up one level").clicked() {
                        if let Some(parent) = f.cur.parent() {
                            enter = Some(parent.to_path_buf());
                        }
                    }
                    ui.add_space(4.0);
                    let mut dirs: Vec<String> = Vec::new();
                    let mut files: Vec<String> = Vec::new();
                    if let Ok(rd) = fs::read_dir(&f.cur) {
                        for e in rd.flatten() {
                            let n = e.file_name().to_string_lossy().into_owned();
                            if e.path().is_dir() {
                                dirs.push(n);
                            } else {
                                files.push(n);
                            }
                        }
                    }
                    dirs.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                    files.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                    egui::ScrollArea::vertical()
                        .id_salt("file_list")
                        .max_height(250.0)
                        .show(ui, |ui| {
                            for d in dirs {
                                let r = ui.selectable_label(
                                    false,
                                    egui::RichText::new(format!("\u{2518} {}", d)).size(12.0),
                                );
                                if r.double_clicked() {
                                    enter = Some(f.cur.join(&d));
                                }
                            }
                            if f.save_mode {
                                ui.add_space(4.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut name)
                                        .font(FontId::monospace(12.0))
                                        .desired_width(400.0),
                                );
                                let _ = resp;
                            } else {
                                for fl in files {
                                    let r = ui.selectable_label(
                                        false,
                                        egui::RichText::new(format!("    {}", fl)).size(12.0),
                                    );
                                    if r.clicked() {
                                        let mut sh = shell().lock().unwrap();
                                        sh.file_name = Some(fl.clone());
                                    }
                                    if r.double_clicked() {
                                        action = Some(Some(f.cur.join(&fl).to_string_lossy().to_string()));
                                    }
                                }
                            }
                        });
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            action = Some(None);
                        }
                        let label = if f.save_mode { "Save" } else { "Open" };
                        if ui.button(label).clicked() {
                            if f.save_mode {
                                if !name.trim().is_empty() {
                                    action = Some(Some(
                                        f.cur.join(name.trim()).to_string_lossy().to_string(),
                                    ));
                                }
                            } else {
                                let sel = shell().lock().unwrap().file_name.clone();
                                if let Some(fl) = sel {
                                    action =
                                        Some(Some(f.cur.join(fl).to_string_lossy().to_string()));
                                }
                            }
                        }
                    });
                });
            });
        if let Some(dir) = enter {
            let mut sh = shell().lock().unwrap();
            if let Some(p) = sh.file_req.as_mut() {
                p.cur = dir;
            }
            sh.file_name = None;
        }
        if let Some(res) = action {
            let mut sh = shell().lock().unwrap();
            if let Some(p) = sh.file_req.as_mut() {
                p.done = Some(res);
            }
        }
    }
    // message box
    let msg = shell().lock().unwrap().msgs.first().cloned();
    if let Some(m) = msg {
        let area = egui::Area::new(egui::Id::new("shell_msgbox"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - Vec2::new(190.0, 90.0));
        area.show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(380.0);
                ui.add_space(4.0);
                ui.label(egui::RichText::new(&m.title).strong().size(14.0));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(&m.text).size(12.0));
                ui.add_space(10.0);
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("OK").clicked() {
                        shell().lock().unwrap().msgs.remove(0);
                    }
                });
            });
        });
    }
    // folder picker
    let picker = shell().lock().unwrap().picker.clone();
    if let Some(pk) = picker {
        let size = Vec2::new(560.0, 420.0);
        let pos = ctx.screen_rect().center() - size / 2.0;
        let mut action: Option<Option<String>> = None;
        let mut enter: Option<PathBuf> = None;
        egui::Area::new(egui::Id::new("shell_folder"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&pk.title).strong().size(14.0));
                    ui.separator();
                    ui.label(egui::RichText::new(pk.cur.to_string_lossy()).size(12.0));
                    ui.add_space(4.0);
                    // parent button
                    if ui.button("Up one level").clicked() {
                        if let Some(parent) = pk.cur.parent() {
                            enter = Some(parent.to_path_buf());
                        }
                    }
                    ui.add_space(4.0);
                    let mut dirs: Vec<String> = Vec::new();
                    if let Ok(rd) = fs::read_dir(&pk.cur) {
                        for e in rd.flatten() {
                            if e.path().is_dir() {
                                dirs.push(e.file_name().to_string_lossy().into_owned());
                            }
                        }
                    }
                    dirs.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                    egui::ScrollArea::vertical()
                        .id_salt("folder_list")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for d in dirs {
                                let r = ui.selectable_label(false, egui::RichText::new(format!("\u{2518} {}", d)).size(12.0));
                                if r.double_clicked() {
                                    enter = Some(pk.cur.join(&d));
                                }
                            }
                        });
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            action = Some(None);
                        }
                        if ui.button("Select Folder").clicked() {
                            action = Some(Some(pk.cur.to_string_lossy().to_string()));
                        }
                    });
                });
            });
        if let Some(dir) = enter {
            let mut sh = shell().lock().unwrap();
            if let Some(p) = sh.picker.as_mut() {
                p.cur = dir;
            }
        }
        if let Some(res) = action {
            let mut sh = shell().lock().unwrap();
            if let Some(p) = sh.picker.as_mut() {
                p.done = Some(res);
            }
        }
    }
    // QFileDialog.getOpenFileNames -> multi-select file picker
    let multi_req = shell().lock().unwrap().multi_req.first().cloned();
    if let Some(mp) = multi_req {
        let size = Vec2::new(560.0, 440.0);
        let pos = ctx.screen_rect().center() - size / 2.0;
        let mut action: Option<Option<Vec<String>>> = None;
        let mut enter: Option<PathBuf> = None;
        egui::Area::new(egui::Id::new("shell_multi_file"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.label(egui::RichText::new(&mp.title).strong().size(14.0));
                    ui.separator();
                    ui.label(egui::RichText::new(mp.cur.to_string_lossy()).size(12.0));
                    ui.add_space(4.0);
                    if ui.button("Up one level").clicked() {
                        if let Some(parent) = mp.cur.parent() {
                            enter = Some(parent.to_path_buf());
                        }
                    }
                    ui.add_space(4.0);
                    let mut dirs: Vec<String> = Vec::new();
                    let mut files: Vec<String> = Vec::new();
                    if let Ok(rd) = fs::read_dir(&mp.cur) {
                        for e in rd.flatten() {
                            let n = e.file_name().to_string_lossy().into_owned();
                            if e.path().is_dir() {
                                dirs.push(n);
                            } else {
                                files.push(n);
                            }
                        }
                    }
                    dirs.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                    files.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                    egui::ScrollArea::vertical()
                        .id_salt("multi_file_list")
                        .max_height(250.0)
                        .show(ui, |ui| {
                            for d in dirs {
                                let r = ui.selectable_label(
                                    false,
                                    egui::RichText::new(format!("\u{2518} {}", d)).size(12.0),
                                );
                                if r.double_clicked() {
                                    enter = Some(mp.cur.join(&d));
                                }
                            }
                            for fl in files {
                                let full =
                                    mp.cur.join(&fl).to_string_lossy().to_string();
                                let on = shell().lock().unwrap().multi_sel.contains(&full);
                                let mut checked = on;
                                if ui.checkbox(&mut checked, &fl).changed() {
                                    let mut sh = shell().lock().unwrap();
                                    if checked {
                                        if !sh.multi_sel.contains(&full) {
                                            sh.multi_sel.push(full.clone());
                                        }
                                    } else {
                                        sh.multi_sel.retain(|s| s != &full);
                                    }
                                }
                            }
                        });
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            action = Some(None);
                        }
                        if ui.button("Open").clicked() {
                            let sel = shell().lock().unwrap().multi_sel.clone();
                            if !sel.is_empty() {
                                action = Some(Some(sel));
                            }
                        }
                    });
                });
            });
        if let Some(dir) = enter {
            let mut sh = shell().lock().unwrap();
            if let Some(p) = sh.multi_req.as_mut() {
                p.cur = dir;
            }
            sh.multi_sel = Vec::new();
        }
        if let Some(res) = action {
            let mut sh = shell().lock().unwrap();
            if let Some(p) = sh.multi_req.as_mut() {
                p.done = Some(res);
            }
        }
    }
}

// ---- ScriptEditorDialog (Py 5215-5286) ----

pub struct ScriptEditorDialog {
    pub title: String,
    pub arcname: String,
    pub text: String,
    pub open: bool,
    /// Some(bytes) = accepted, Some(None)... None = still open; false = rejected
    pub accepted: Option<bool>,
    status: String,
}

impl ScriptEditorDialog {
    pub fn new(arcname: &str, data: &[u8]) -> ScriptEditorDialog {
        let text = String::from_utf8_lossy(data).into_owned();
        let status = format!("{} lines \u{b7} {} chars", text.matches('\n').count() + 1, text.chars().count());
        ScriptEditorDialog {
            title: format!("Edit \u{2014} {}", arcname),
            arcname: arcname.to_string(),
            text,
            open: true,
            accepted: None,
            status,
        }
    }

    pub fn result_bytes(&self) -> Vec<u8> {
        self.text.clone().into_bytes()
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let size = Vec2::new(780.0, 560.0);
        let mut accepted: Option<bool> = None;
        egui::Area::new(egui::Id::new("script_editor"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(Color32::from_rgb(0x17, 0x1a, 0x21))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x2b, 0x32, 0x42)))
                    .rounding(6.0)
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.set_min_size(size - Vec2::new(24.0, 24.0));
                        ui.label(
                            egui::RichText::new(format!(
                                "/{}   \u{b7}   saving writes to the staged image",
                                self.arcname
                            ))
                            .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                            .size(11.0),
                        );
                        ui.add_space(8.0);
                        let te = egui::TextEdit::multiline(&mut self.text)
                            .font(FontId::monospace(13.0))
                            .text_color(Color32::from_rgb(0xe6, 0xe9, 0xef))
                            .frame(true)
                            .desired_width(f32::INFINITY)
                            .desired_rows(24);
                        let resp = ui.add(te);
                        if resp.changed() {
                            self.status = format!(
                                "{} lines \u{b7} {} chars",
                                self.text.matches('\n').count() + 1,
                                self.text.chars().count()
                            );
                        }
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(&self.status)
                                .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                                .size(11.0),
                        );
                        ui.add_space(8.0);
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("Save").size(12.0))
                                        .fill(Color32::from_rgb(0x15, 0x58, 0xb0)),
                                )
                                .clicked()
                            {
                                accepted = Some(true);
                            }
                            if ui.button(egui::RichText::new("Cancel").size(12.0)).clicked() {
                                accepted = Some(false);
                            }
                        });
                    });
            });
        if let Some(a) = accepted {
            self.accepted = Some(a);
            self.open = false;
        }
        self.open
    }
}

// ---- ArchiveViewerDialog (Py 5289-5792) ----

enum Extractor {
    Cpio(String),
    Zip(Vec<u8>),
    Tar(Vec<u8>),
    SevenZ(String),
}

impl Extractor {
    /// Returns Some(count) for cpio (Py returns an int), None otherwise.
    fn extract(&self, dest: &str, names: Option<&[String]>) -> Result<Option<i32>, String> {
        match self {
            Extractor::Cpio(path) => {
                let n = CpioUtils::extract_to(path, dest, names);
                Ok(Some(n as i32))
            }
            Extractor::Zip(blob) => {
                let entries = zip_read(blob)?;
                let want: Option<Vec<&String>> = names.map(|ns| ns.iter().collect());
                let mut count = 0usize;
                for e in &entries {
                    if e.name.is_empty() {
                        continue;
                    }
                    if let Some(w) = &want {
                        if !w.iter().any(|n| **n == e.name) {
                            continue;
                        }
                    }
                    let rel = e.name.replace('\\', "/");
                    let out = Path::new(dest).join(rel.trim_start_matches('/'));
                    if e.name.ends_with('/') || e.name.ends_with('\\') {
                        fs::create_dir_all(&out).map_err(|x| x.to_string())?;
                        continue;
                    }
                    if let Some(parent) = out.parent() {
                        fs::create_dir_all(parent).map_err(|x| x.to_string())?;
                    }
                    fs::write(&out, &e.data).map_err(|x| x.to_string())?;
                    count += 1;
                }
                Ok(Some(count as i32))
            }
            Extractor::Tar(blob) => {
                let entries = tar_read(blob)?;
                let want: Option<Vec<&String>> = names.map(|ns| ns.iter().collect());
                let mut count = 0usize;
                for e in &entries {
                    if e.name.is_empty() {
                        continue;
                    }
                    if let Some(w) = &want {
                        if !w.iter().any(|n| **n == e.name) {
                            continue;
                        }
                    }
                    let rel = e.name.replace('\\', "/");
                    let out = Path::new(dest).join(rel.trim_start_matches('/'));
                    match e.typeflag {
                        b'5' => {
                            fs::create_dir_all(&out).map_err(|x| x.to_string())?;
                        }
                        b'0' | 0 => {
                            if let Some(parent) = out.parent() {
                                fs::create_dir_all(parent).map_err(|x| x.to_string())?;
                            }
                            fs::write(&out, &e.data).map_err(|x| x.to_string())?;
                            count += 1;
                        }
                        _ => {} // symlinks/links: no host equivalent, skipped
                    }
                }
                Ok(Some(count as i32))
            }
            Extractor::SevenZ(path) => {
                let rt = Runtime::new();
                let mut argv: Vec<String> = vec![
                    rt.seven_zip,
                    "x".into(),
                    format!("-o{}", dest),
                    "-y".into(),
                    path.clone(),
                ];
                if let Some(ns) = names {
                    argv.extend_from_slice(ns);
                }
                let r = run_capture(&argv, Some(600)).map_err(|e| e.to_string())?;
                if r.code != 0 {
                    let msg = if !r.stderr.trim().is_empty() {
                        r.stderr.trim()
                    } else {
                        r.stdout.trim()
                    };
                    return Err(msg.chars().take(400).collect());
                }
                Ok(None)
            }
        }
    }
}

/// The pieces of an opened archive needed to rebuild it from an edited tree
/// (Py: the bound `self._rebuild_from_dir` packer passed to NestedImgDialog).
#[derive(Clone)]
pub struct RebuildSpec {
    pub arcname: String,
    pub container: Option<String>,
    pub modes: HashMap<String, u32>,
    pub layers: Vec<String>,
}

impl RebuildSpec {
    /// container bytes for an edited tree, re-wrapped in every peeled layer.
    pub fn rebuild(&self, src_dir: &str) -> Result<Vec<u8>, String> {
        let blob = match self.container.as_deref() {
            Some("cpio") => build_cpio_from_dir(src_dir, &self.modes),
            Some("zip") => build_zip_from_dir(src_dir, &self.modes),
            Some("tar") => build_tar_from_dir(src_dir, &self.modes),
            _ => {
                return Err(format!(
                    "\"{}\" is a {} archive; only cpio, zip and tar can be rebuilt here.",
                    self.arcname,
                    self.container.clone().unwrap_or_else(|| "unknown".into())
                ))
            }
        };
        let mut blob = blob;
        for layer in self.layers.iter().rev() {
            match layer.as_str() {
                "gzip" => {
                    use flate2::write::GzEncoder;
                    use flate2::Compression;
                    let mut enc = GzEncoder::new(Vec::new(), Compression::new(9));
                    std::io::Write::write_all(&mut enc, &blob).map_err(|e| e.to_string())?;
                    blob = enc.finish().map_err(|e| e.to_string())?;
                }
                other => return Err(format!("cannot re-apply the \"{}\" layer.", other)),
            }
        }
        Ok(blob)
    }
}

pub struct ArchiveViewerDialog {
    pub title: String,
    arcname: String,
    entries: Vec<(String, u64, bool)>,
    extractor: Option<Extractor>,
    error: Option<String>,
    used_7z: bool,
    temp_files: Vec<String>,
    layers: Vec<String>,
    container: Option<String>,
    modes: HashMap<String, u32>,
    packed: Option<Vec<u8>>,
    header: String,
    hint: String,
    // tree selection (flat list, ExtendedSelection)
    selected: Vec<String>,
    scroll: f32,
    pub open: bool,
    pub accepted: bool,
    // extract state machine (folder picker is async in egui)
    extract_pending: Option<Option<Vec<String>>>,
    // edit state machine
    pub edit_work: Option<String>, // parent watches: NestedImgDialog opens on this dir
    pub edit_requested: bool,
    close_cleanup: bool,
}

impl ArchiveViewerDialog {
    pub fn new(arcname: &str, data: &[u8]) -> ArchiveViewerDialog {
        let mut d = ArchiveViewerDialog {
            title: format!("Archive \u{2014} {}", arcname),
            arcname: arcname.to_string(),
            entries: Vec::new(),
            extractor: None,
            error: None,
            used_7z: false,
            temp_files: Vec::new(),
            layers: Vec::new(),
            container: None,
            modes: HashMap::new(),
            packed: None,
            header: String::new(),
            hint: String::new(),
            selected: Vec::new(),
            scroll: 0.0,
            open: true,
            accepted: false,
            extract_pending: None,
            edit_work: None,
            edit_requested: false,
            close_cleanup: false,
        };
        match d._open_payload(data) {
            Ok(()) => {}
            Err(e) => d.error = Some(e),
        }
        d._fill();
        d
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn arcname(&self) -> &str {
        &self.arcname
    }
    /// The rebuild recipe for the extracted tree (Py: bound `self._rebuild_from_dir`).
    pub fn rebuild_spec(&self) -> RebuildSpec {
        RebuildSpec {
            arcname: self.arcname.clone(),
            container: self.container.clone(),
            modes: self.modes.clone(),
            layers: self.layers.clone(),
        }
    }
    pub fn editable(&self) -> bool {
        matches!(self.container.as_deref(), Some("cpio") | Some("zip") | Some("tar"))
            && self.extractor.is_some()
            && self.error.is_none()
    }
    pub fn result_bytes(&self) -> Option<Vec<u8>> {
        self.packed.clone()
    }

    /// Format tag for `data` from its MAGIC ONLY, or None (Py sniff).
    pub fn sniff(data: &[u8], _name: &str) -> Option<&'static str> {
        if data.is_empty() {
            return None;
        }
        if data.len() >= 6
            && (&data[..6] == b"070701" || &data[..6] == b"070702" || &data[..6] == b"070707")
        {
            return Some("cpio");
        }
        if data.len() >= 2 && &data[..2] == b"\x1f\x8b" {
            return Some("gzip");
        }
        if data.len() >= 6 && &data[..6] == b"\xfd7zXZ\x00" {
            return Some("xz");
        }
        if data.len() >= 3 && &data[..3] == b"BZh" {
            return Some("bz2");
        }
        if data.len() >= 4
            && (&data[..4] == b"PK\x03\x04"
                || &data[..4] == b"PK\x05\x06"
                || &data[..4] == b"PK\x07\x08")
        {
            return Some("zip");
        }
        if data.len() >= 6 && &data[..6] == b"7z\xbc\xaf\x27\x1c" {
            return Some("7z");
        }
        if data.len() >= 4 && &data[..4] == b"\x04\x22\x4d\x18" {
            return Some("lz4");
        }
        if data.len() >= 4 && &data[..4] == b"\x28\xb5\x2f\xfd" {
            return Some("zstd");
        }
        if data.len() >= 262 && &data[257..262] == b"ustar" {
            return Some("tar");
        }
        None
    }

    fn _stage_temp(&mut self, suffix: &str) -> String {
        let base = env_temp();
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = format!("{}\\tmp_{:013x}{}", base, n, suffix);
        let _ = fs::write(&path, b"");
        self.temp_files.push(path.clone());
        path
    }

    fn _open_payload(&mut self, data: &[u8]) -> Result<(), String> {
        let kind = Self::sniff(data, &self.arcname);
        let mut errors: Vec<String> = Vec::new();
        match self._open_stdlib(data, 0) {
            Ok(()) => return Ok(()),
            Err(exc) => {
                errors.push(format!("built-in decoder: {}", exc));
                // a half-opened backend must not leak into the 7-Zip retry
                self.entries.clear();
                self.extractor = None;
                self.layers.clear();
                self.container = None;
                self.modes.clear();
            }
        }
        if kind != Some("7z") {
            match self._open_kind("7z", data) {
                Ok(()) => {
                    self.used_7z = true;
                    return Ok(());
                }
                Err(exc) => errors.push(format!("7-Zip: {}", exc)),
            }
        }
        Err(format!(
            "\"{}\" could not be opened.\n\n{}",
            self.arcname,
            errors.join("\n")
        ))
    }

    fn _open_stdlib(&mut self, data: &[u8], depth: u32) -> Result<(), String> {
        let kind = Self::sniff(data, &self.arcname);
        match kind {
            Some("gzip") | Some("xz") | Some("bz2") => {
                if depth >= 4 {
                    return Err("Compression nesting is too deep.".into());
                }
                // xz/bz2 have no in-file decoder (see summary): they fall
                // through to the 7-Zip retry in _open_payload, same as Py.
                let decompressed = match kind {
                    Some("gzip") => {
                        use flate2::read::MultiGzDecoder;
                        use std::io::Read;
                        let mut out = Vec::new();
                        MultiGzDecoder::new(data)
                            .read_to_end(&mut out)
                            .map_err(|e| e.to_string())?;
                        out
                    }
                    _ => return Err(format!("{} decoder not built in", kind.unwrap())),
                };
                self.layers.push(kind.unwrap().to_string());
                self._open_stdlib(&decompressed, depth + 1)
            }
            Some(k @ ("cpio" | "zip" | "tar" | "7z")) => self._open_kind(k, data),
            _ => Err("format not recognised by the built-in decoders".into()),
        }
    }

    fn _open_kind(&mut self, kind: &str, data: &[u8]) -> Result<(), String> {
        if kind == "cpio" {
            let path = self._stage_temp(".cpio");
            fs::write(&path, data).map_err(|e| e.to_string())?;
            let rows = CpioUtils::list_entries(&path);
            self.entries = rows
                .iter()
                .map(|(name, mode, size)| (name.trim_matches('/').to_string(), *size as u64, (mode & 0o170000) == 0o040000))
                .filter(|(name, _, _)| !name.is_empty() && name != "TRAILER!!!")
                .collect();
            self.extractor = Some(Extractor::Cpio(path.clone()));
            self.container = Some("cpio".into());
            self.modes = rows
                .iter()
                .map(|(name, mode, _)| (name.trim_matches('/').to_string(), *mode))
                .filter(|(name, _)| !name.is_empty() && name != "TRAILER!!!")
                .collect();
            return Ok(());
        }
        if kind == "zip" {
            let entries = zip_read(data)?;
            self.entries = entries
                .iter()
                .map(|e| {
                    let is_dir = e.name.ends_with('/');
                    (e.name.clone(), e.uncomp_size as u64, is_dir)
                })
                .filter(|(n, _, _)| !n.is_empty())
                .collect();
            self.extractor = Some(Extractor::Zip(data.to_vec()));
            self.container = Some("zip".into());
            // external_attr >> 16 is 0 on zips written by Windows tools;
            // _file_perms() then falls back to guess_mode(). Zip stores folder
            // names with a trailing slash -- strip it so they match _walk_dir().
            self.modes = entries
                .iter()
                .map(|e| (e.name.trim_end_matches('/').to_string(), e.external_attr >> 16))
                .filter(|(n, _)| !n.is_empty())
                .collect();
            return Ok(());
        }
        if kind == "tar" {
            let entries = tar_read(data)?;
            self.entries = entries
                .iter()
                .map(|e| {
                    let is_dir = e.typeflag == b'5';
                    (e.name.clone(), e.data.len() as u64, is_dir)
                })
                .filter(|(n, _, _)| !n.is_empty())
                .collect();
            self.extractor = Some(Extractor::Tar(data.to_vec()));
            self.container = Some("tar".into());
            // TarInfo.mode is only the permission bits; carry the type too
            self.modes = entries
                .iter()
                .map(|e| {
                    let t = if e.typeflag == b'2' {
                        0o120000
                    } else if e.typeflag == b'5' {
                        0o040000
                    } else {
                        0o100000
                    };
                    (e.name.clone(), e.mode | t)
                })
                .filter(|(n, _)| !n.is_empty())
                .collect();
            return Ok(());
        }
        if kind == "7z" {
            let rt = Runtime::new();
            if !Path::new(&rt.seven_zip).exists() {
                return Err("7z.exe is not available.".into());
            }
            let path = self._stage_temp(".7z");
            fs::write(&path, data).map_err(|e| e.to_string())?;
            let argv = vec![rt.seven_zip.clone(), "l".into(), "-slt".into(), path.clone()];
            let r = run_capture(&argv, Some(300)).map_err(|e| e.to_string())?;
            if r.code != 0 {
                let msg = if !r.stderr.trim().is_empty() {
                    &r.stderr
                } else {
                    &r.stdout
                };
                return Err(format!(
                    "7z could not list this archive:\n{}",
                    msg.trim().chars().take(400).collect::<String>()
                ));
            }
            struct SevenEntry {
                name: String,
                size: u64,
                dir: bool,
                header: bool,
                folder: bool,
            }
            let mut entries: Vec<SevenEntry> = Vec::new();
            let mut current: Option<SevenEntry> = None;
            for line in r.stdout.split('\n') {
                let line = line.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("Path = ") {
                    if let Some(c) = current.take() {
                        entries.push(c);
                    }
                    current = Some(SevenEntry {
                        name: rest.trim().to_string(),
                        size: 0,
                        dir: false,
                        header: false,
                        folder: false,
                    });
                } else if let Some(c) = current.as_mut() {
                    if let Some(rest) = line.strip_prefix("Size = ") {
                        if let Ok(v) = rest.trim().parse::<u64>() {
                            c.size = v;
                        }
                    } else if let Some(rest) = line.strip_prefix("Folder = ") {
                        c.dir = rest.trim().starts_with('+');
                        c.folder = true;
                    } else if line.starts_with("Type = ") {
                        // present on the archive's own block, never on an entry
                        c.header = true;
                    }
                }
            }
            if let Some(c) = current.take() {
                entries.push(c);
            }
            // 7z prints the archive itself as the first block; drop it
            let self_name = Path::new(&path)
                .file_name()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            entries.retain(|e| {
                !(e.header && !e.folder) && e.name.trim_matches('/').to_lowercase() != self_name
            });
            if entries.is_empty() {
                return Err("7z listed no entries for this archive.".into());
            }
            self.entries = entries
                .iter()
                .map(|e| (e.name.clone(), e.size, e.dir))
                .collect();
            self.extractor = Some(Extractor::SevenZ(path));
            self.container = Some("7z".into());
            return Ok(());
        }
        Err(format!("unknown archive kind {}", kind))
    }

    fn _fill(&mut self) {
        if let Some(err) = &self.error {
            self.header = err.clone();
            self.hint = String::new();
            return;
        }
        let via = if self.used_7z { "  \u{b7}  via 7-Zip" } else { "" };
        let chain: String = self.layers.iter().map(|x| format!(" \u{2192} {}", x)).collect();
        self.header = format!(
            "{}{}  \u{b7}  {} entries{}",
            self.arcname,
            chain,
            self.entries.len(),
            via
        );
        if self.editable() {
            self.hint = "Edits go to the staged image \u{b7} press Apply to write it".into();
        } else {
            self.hint = "Read-only preview \u{b7} select entries to extract only those \
                         (Ctrl+A selects all)"
                .into();
        }
    }

    /// container bytes for an edited tree, re-wrapped in every peeled layer.
    pub fn rebuild_from_dir(&self, src_dir: &str) -> Result<Vec<u8>, String> {
        RebuildSpec {
            arcname: self.arcname.clone(),
            container: self.container.clone(),
            modes: self.modes.clone(),
            layers: self.layers.clone(),
        }
        .rebuild(src_dir)
    }

    pub fn set_packed(&mut self, bytes: Vec<u8>) {
        self.packed = Some(bytes);
        self.accepted = true;
        self.open = false;
    }

    fn _selected_names(&self) -> Vec<String> {
        // "Top-level entry names currently ticked in the tree (order kept)."
        self.selected.clone()
    }

    fn _expand_names(&self, names: &[String]) -> Vec<String> {
        // Selecting a folder pulls in every entry stored beneath it.
        let mut expanded: Vec<String> = Vec::new();
        for name in names {
            if !expanded.contains(name) {
                expanded.push(name.clone());
            }
            // 7-Zip reports paths with backslashes, stdlib archives with
            // slashes -- a folder row must swallow children either way.
            let base = name.trim_end_matches(['/']);
            let prefixes = [format!("{}/", base), format!("{}\\", base)];
            for (entry, _size, _is_dir) in &self.entries {
                if !expanded.contains(entry) && prefixes.iter().any(|p| entry.starts_with(p)) {
                    expanded.push(entry.clone());
                }
            }
        }
        expanded
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let size = Vec2::new(820.0, 560.0);
        let mut close = false;
        let mut clicked_extract: Option<bool> = None; // Some(selected_only)
        let mut clicked_edit = false;
        let mut menu_action: Option<&'static str> = None;
        let mut primary_clicked = false;
        let mut ctrl = false;
        let mut shift = false;
        let mut secondary_clicked = false;
        let mut pointer: Option<Pos2> = None;
        let mut double = false;

        egui::Area::new(egui::Id::new("archive_viewer"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                ui.input(|i| {
                    primary_clicked = i.pointer.button_pressed(egui::PointerButton::Primary);
                    secondary_clicked = i.pointer.button_pressed(egui::PointerButton::Secondary);
                    pointer = i.pointer.latest_pos();
                    double = i.pointer.double_pressed();
                    ctrl = i.modifiers.command || i.modifiers.ctrl;
                    shift = i.modifiers.shift;
                });
                egui::Frame::none()
                    .fill(Color32::from_rgb(0x17, 0x1a, 0x21))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x2b, 0x32, 0x42)))
                    .rounding(6.0)
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.set_min_size(size - Vec2::new(24.0, 24.0));
                        // header
                        ui.label(
                            egui::RichText::new(&self.header)
                                .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                                .size(11.0),
                        );
                        ui.add_space(6.0);

                        // tree: header row + rows
                        let tree_id = egui::Id::new("arc_tree");
                        let (body, _resp) = egui::ScrollArea::vertical()
                            .id_salt(tree_id)
                            .max_height(380.0)
                            .show(ui, |ui| {
                                ui.set_min_width(size.x - 40.0);
                                // header
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Name")
                                            .color(Color32::from_rgb(0xaa, 0xb2, 0xc5))
                                            .size(11.0)
                                            .strong(),
                                    );
                                    ui.add_space(120.0);
                                    ui.label(
                                        egui::RichText::new("Size")
                                            .color(Color32::from_rgb(0xaa, 0xb2, 0xc5))
                                            .size(11.0)
                                            .strong(),
                                    );
                                    ui.add_space(50.0);
                                    ui.label(
                                        egui::RichText::new("Type")
                                            .color(Color32::from_rgb(0xaa, 0xb2, 0xc5))
                                            .size(11.0)
                                            .strong(),
                                    );
                                });
                                ui.separator();
                                let mut row_rects: Vec<(String, Rect)> = Vec::new();
                                for (i, (name, sz, is_dir)) in self.entries.iter().enumerate() {
                                    let sel = self.selected.contains(name);
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(size.x - 60.0, 20.0),
                                        egui::Sense::click(),
                                    );
                                    row_rects.push((name.clone(), rect));
                                    if i % 2 == 1 {
                                        ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(0x17, 0x1b, 0x24));
                                    }
                                    if sel {
                                        ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(0x2f, 0x5f, 0x9e));
                                    }
                                    let color = if sel {
                                        Color32::WHITE
                                    } else {
                                        Color32::from_rgb(0xe6, 0xe9, 0xef)
                                    };
                                    gui_text(
                                        ui.painter(),
                                        Rect::from_min_size(rect.min, Vec2::new(320.0, 20.0)),
                                        name,
                                        color,
                                        12.0,
                                        Align::Min,
                                        Align::Center,
                                    );
                                    let size_str = if *is_dir {
                                        String::new()
                                    } else {
                                        fmt_size(*sz)
                                    };
                                    gui_text(
                                        ui.painter(),
                                        Rect::from_min_size(
                                            rect.min + Vec2::new(330.0, 0.0),
                                            Vec2::new(70.0, 20.0),
                                        ),
                                        &size_str,
                                        color,
                                        12.0,
                                        Align::Min,
                                        Align::Center,
                                    );
                                    gui_text(
                                        ui.painter(),
                                        Rect::from_min_size(
                                            rect.min + Vec2::new(410.0, 0.0),
                                            Vec2::new(70.0, 20.0),
                                        ),
                                        if *is_dir { "Folder" } else { "File" },
                                        color,
                                        12.0,
                                        Align::Min,
                                        Align::Center,
                                    );
                                    if resp.clicked() {
                                        let idx = i;
                                        if ctrl {
                                            if sel {
                                                self.selected.retain(|s| s != name);
                                            } else {
                                                self.selected.push(name.clone());
                                            }
                                        } else if shift {
                                            // range over current row order
                                            let (a, b) = if let Some(first) = self
                                                .selected
                                                .first()
                                                .and_then(|f| self.entries.iter().position(|e| &e.0 == f))
                                            {
                                                (first.min(idx), first.max(idx))
                                            } else {
                                                (idx, idx)
                                            };
                                            self.selected.clear();
                                            for j in a..=b {
                                                let n = self.entries[j].0.clone();
                                                if !self.selected.contains(&n) {
                                                    self.selected.push(n);
                                                }
                                            }
                                        } else {
                                            self.selected.clear();
                                            self.selected.push(name.clone());
                                        }
                                    }
                                }
                                if secondary_clicked {
                                    if let Some(pos) = pointer {
                                        if let Some((n, r)) = row_rects.iter().find(|(_, r)| r.contains(pos)) {
                                            if !self.selected.contains(n) {
                                                self.selected.clear();
                                                self.selected.push(n.clone());
                                            }
                                        }
                                    }
                                }
                            });

                        // context menu
                        if secondary_clicked {
                            if let Some(pos) = pointer {
                                egui::Area::new(egui::Id::new("arc_menu"))
                                    .order(egui::Order::Foreground)
                                    .fixed_pos(pos)
                                    .show(ctx, |ui| {
                                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                                            let has_entries =
                                                !self.entries.is_empty() && self.error.is_none();
                                            let has_sel = !self._selected_names().is_empty();
                                            if ui
                                                .add_enabled(
                                                    has_entries && has_sel,
                                                    egui::Button::new("Extract selected\u{2026}"),
                                                )
                                                .clicked()
                                            {
                                                menu_action = Some("sel");
                                            }
                                            if ui
                                                .add_enabled(
                                                    has_entries,
                                                    egui::Button::new("Extract all\u{2026}"),
                                                )
                                                .clicked()
                                            {
                                                menu_action = Some("all");
                                            }
                                            ui.separator();
                                            if ui
                                                .add_enabled(
                                                    has_entries,
                                                    egui::Button::new("Select all\tCtrl+A"),
                                                )
                                                .clicked()
                                            {
                                                menu_action = Some("a");
                                            }
                                            if ui
                                                .add_enabled(
                                                    has_entries,
                                                    egui::Button::new("Invert selection"),
                                                )
                                                .clicked()
                                            {
                                                menu_action = Some("i");
                                            }
                                            if ui
                                                .add_enabled(has_sel, egui::Button::new("Clear selection"))
                                                .clicked()
                                            {
                                                menu_action = Some("c");
                                            }
                                        });
                                    });
                            }
                        }
                        let _ = body;

                        // hint
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(&self.hint)
                                .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                                .size(11.0),
                        );
                        ui.add_space(8.0);
                        // buttons
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            let can = !self.entries.is_empty() && self.error.is_none();
                            if ui
                                .add_enabled(self.editable(), egui::Button::new("Edit\u{2026}"))
                                .clicked()
                            {
                                clicked_edit = true;
                            }
                            if ui
                                .add_enabled(can, egui::Button::new("Extract all\u{2026}"))
                                .clicked()
                            {
                                clicked_extract = Some(false);
                            }
                            if ui
                                .add_enabled(can, egui::Button::new("Extract selected\u{2026}"))
                                .clicked()
                            {
                                clicked_extract = Some(true);
                            }
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                        });
                    });
            });

        // context menu actions
        match menu_action {
            Some("sel") => clicked_extract = Some(true),
            Some("all") => clicked_extract = Some(false),
            Some("a") => {
                if self.error.is_none() {
                    self.selected = self.entries.iter().map(|e| e.0.clone()).collect();
                }
            }
            Some("i") => {
                if self.error.is_none() {
                    let cur: Vec<String> = self.selected.clone();
                    self.selected = self
                        .entries
                        .iter()
                        .map(|e| e.0.clone())
                        .filter(|n| !cur.contains(n))
                        .collect();
                }
            }
            Some("c") => self.selected.clear(),
            _ => {}
        }
        let _ = double;

        // extract flow (folder picker is async)
        if let Some(selected_only) = clicked_extract {
            if self.extractor.is_some() {
                let mut names: Option<Vec<String>> = None;
                if selected_only {
                    let picked = self._selected_names();
                    if picked.is_empty() {
                        msg_info(
                            "IMG Manager",
                            "Nothing selected.\n\nCtrl+Click or Shift+Click entries \
                             first (Ctrl+A selects everything).",
                        );
                    } else {
                        names = Some(self._expand_names(&picked));
                        ask_folder("Extract to folder");
                        self.extract_pending = Some(names);
                    }
                } else {
                    ask_folder("Extract to folder");
                    self.extract_pending = Some(None);
                }
            }
        }
        if self.extract_pending.is_some() {
            if let Some(res) = take_folder_result() {
                let names = self.extract_pending.take().flatten();
                if let Some(dest) = res {
                    let result = self
                        .extractor
                        .as_ref()
                        .map(|ex| ex.extract(&dest, names.as_deref()));
                    match result {
                        Some(Ok(count)) => {
                            let how = match count {
                                Some(n) if n != 0 => format!("Extracted {} entries", n),
                                _ => format!(
                                    "Extracted {} entries",
                                    names
                                        .as_ref()
                                        .map(|n| n.len())
                                        .unwrap_or(self.entries.len())
                                ),
                            };
                            msg_info("IMG Manager", &format!("{} to:\n{}", how, dest));
                        }
                        Some(Err(exc)) => {
                            msg_warning("IMG Manager", &format!("Extract failed:\n{}", exc))
                        }
                        None => {}
                    }
                }
            }
        }

        // edit flow: caller opens NestedImgDialog on edit_work, feeds packed bytes back
        if clicked_edit && self.editable() && self.extractor.is_some() {
            let work = format!(
                "{}\\arcedit_{:x}",
                env_temp(),
                SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
            );
            let extract_ok = match self.extractor.as_ref() {
                Some(ex) => ex.extract(&work, None).map(|_| ()).map_err(|e| e.to_string()),
                None => Err("no extractor".into()),
            };
            match extract_ok {
                Ok(()) => {
                    self.edit_work = Some(work);
                    self.edit_requested = true;
                }
                Err(exc) => {
                    let _ = fs::remove_dir_all(&work);
                    msg_warning("IMG Manager", &format!("Extract failed:\n{}", exc));
                }
            }
        }

        // close + temp cleanup (Py closeEvent)
        if close {
            self.open = false;
        }
        if !self.open && !self.close_cleanup {
            self.close_cleanup = true;
            for p in self.temp_files.drain(..) {
                let _ = fs::remove_file(p);
            }
        }
        self.open
    }
}

// ---- NestedImgDialog (Py 5795-6297) ----

/// How the edited tree gets packed back into bytes (Py: `self._packer`
/// callable: `_pack_with_img_creater` or the bound `_rebuild_from_dir`).
pub enum Packer {
    /// bundled img-creater.exe (Py `self._pack_with_img_creater`)
    ImgCreater,
    /// archive rebuild recipe from ArchiveViewerDialog
    Spec(RebuildSpec),
}

/// One row of the extracted tree (QTreeWidgetItem data(0, Qt.UserRole)).
#[derive(Clone)]
struct NestedRow {
    name: String,
    rel: String,
    path: String,
    dir: bool,
    size: u64,
    depth: usize,
}

/// The child dialogs NestedImgDialog can open (Py: modal `exec()` calls).
enum ChildDialog {
    Script(Box<ScriptEditorDialog>),
    Archive(Box<ArchiveViewerDialog>),
}

/// Work queued behind a QMessageBox.question (Py: synchronous `_confirm`).
enum PendingConfirm {
    ReplaceFile { src: String, dest: String },
    ReplaceFolder { src: String, dest: String },
    Delete(Vec<NestedRow>),
}

/// Recursive copy of a directory tree (shutil.copytree, dirs_exist_ok=True).
fn copytree(src: &str, dest: &str) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let rd = fs::read_dir(src).map_err(|e| e.to_string())?;
    for entry in rd {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let name = entry.file_name();
        let to = Path::new(dest).join(&name);
        let meta = fs::symlink_metadata(&from).map_err(|e| e.to_string())?;
        if meta.is_dir() {
            copytree(&from.to_string_lossy(), &to.to_string_lossy())?;
        } else {
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub struct NestedImgDialog {
    pub title: String,
    arcname: String,
    error: Option<String>,
    packed: Option<Vec<u8>>,
    work: Option<String>,
    img: Option<String>,
    src: String,
    packer: Option<Packer>,
    tool_hint: String,
    header: String,
    // tree
    all_rows: Vec<NestedRow>,
    expanded: Vec<String>,
    selected: Vec<String>,
    scroll: f32,
    pub open: bool,
    pub accepted: bool,
    // async state machines (Py modal calls are polled here)
    extract_pending: Option<Option<Vec<NestedRow>>>,
    save_pending: Option<(String, Vec<u8>)>,
    open_file_pending: bool,
    add_folder_pending: bool,
    new_folder_pending: bool,
    confirm_pending: Option<PendingConfirm>,
    script_orig: Option<(String, Vec<u8>)>,
    // children
    child: Option<ChildDialog>,
    sub: Option<Box<NestedImgDialog>>,
    sub_work: Option<String>,
    close_cleanup: bool,
}

impl NestedImgDialog {
    /// Py `__init__(arcname, data, work_root, ...)` - unpack with img-checker.exe.
    pub fn new(arcname: &str, data: &[u8], work_root: &str) -> NestedImgDialog {
        let mut d = NestedImgDialog::base(arcname, "unpacked by img-checker.exe");
        match d.prepare(work_root, data) {
            Ok(()) => d.packer = Some(Packer::ImgCreater),
            Err(exc) => d.error = Some(exc),
        }
        if d.error.is_some() {
            d.header = d.error.clone().unwrap();
        } else {
            d._rebuild();
        }
        d
    }

    /// Py `__init__(..., extracted_dir=..., packer=..., tool_hint=...)` -
    /// reuse an already-unpacked tree instead of running img-checker.exe
    /// (used by the archive viewer's Edit...).
    pub fn new_extracted(
        arcname: &str,
        extracted_dir: &str,
        packer: Option<Packer>,
        tool_hint: &str,
    ) -> NestedImgDialog {
        let mut d = NestedImgDialog::base(arcname, tool_hint);
        if !Path::new(extracted_dir).is_dir() {
            d.error = Some(format!("not a folder: {}", extracted_dir));
        } else if packer.is_none() {
            d.error = Some("no packer was supplied for this folder.".into());
        } else {
            // the caller owns this folder and cleans it up
            d.src = extracted_dir.to_string();
            d.packer = packer;
        }
        if d.error.is_some() {
            d.header = d.error.clone().unwrap();
        } else {
            d._rebuild();
        }
        d
    }

    fn base(arcname: &str, tool_hint: &str) -> NestedImgDialog {
        NestedImgDialog {
            title: format!("System image \u{2014} {}", arcname),
            arcname: arcname.to_string(),
            error: None,
            packed: None,
            work: None,
            img: None,
            src: String::new(),
            packer: None,
            tool_hint: tool_hint.to_string(),
            header: String::new(),
            all_rows: Vec::new(),
            expanded: Vec::new(),
            selected: Vec::new(),
            scroll: 0.0,
            open: true,
            accepted: false,
            extract_pending: None,
            save_pending: None,
            open_file_pending: false,
            add_folder_pending: false,
            new_folder_pending: false,
            confirm_pending: None,
            script_orig: None,
            child: None,
            sub: None,
            sub_work: None,
            close_cleanup: false,
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn packed_bytes(&self) -> Option<Vec<u8>> {
        self.packed.clone()
    }

    // ----------------------------------------------------------- extraction

    fn prepare(&mut self, work_root: &str, data: &[u8]) -> Result<(), String> {
        let rt = Runtime::new();
        if !Path::new(&rt.img_extractor).exists() {
            return Err(
                "img-checker.exe is missing from assets/ \u{2014} this image \
                 cannot be unpacked."
                    .into(),
            );
        }
        fs::create_dir_all(work_root).map_err(|e| e.to_string())?;
        let work = mkdtemp(work_root, "sysimg_")?;
        self.work = Some(work.clone());
        let mut base = file_name_of(&self.arcname);
        if base.is_empty() {
            base = "image.img".into();
        }
        if !base.to_lowercase().ends_with(".img") {
            base += ".img";
        }
        let img = Path::new(&work).join(&base).to_string_lossy().into_owned();
        fs::write(&img, data).map_err(|e| e.to_string())?;
        self.img = Some(img.clone());
        let src = Path::new(&work).join("src").to_string_lossy().into_owned();
        fs::create_dir_all(&src).map_err(|e| e.to_string())?;
        self.src = src.clone();
        let argv = vec![
            rt.img_extractor,
            format!("--extract={}", src),
            "--force".into(),
            img,
        ];
        let r = run_capture(&argv, Some(300)).map_err(|e| e.to_string())?;
        if r.code != 0 {
            let detail = format!("{}{}", r.stderr, r.stdout);
            let detail: String = detail.trim().chars().take(500).collect();
            return Err(format!(
                "img-checker.exe could not unpack this image:\n{}",
                detail
            ));
        }
        Ok(())
    }

    // ----------------------------------------------------------------- tree

    fn _rebuild(&mut self) {
        self.all_rows.clear();
        let count = self.add_dir("", 0);
        // QTreeWidget: top-level items expanded after every fill
        self.expanded = self
            .all_rows
            .iter()
            .filter(|r| r.depth == 0 && r.dir)
            .map(|r| r.rel.clone())
            .collect();
        self.header = format!(
            "{}  \u{b7}  {} entries  \u{b7}  {}",
            self.arcname, count, self.tool_hint
        );
    }

    fn add_dir(&mut self, rel: &str, depth: usize) -> usize {
        let full = if rel.is_empty() {
            self.src.clone()
        } else {
            Path::new(&self.src)
                .join(rel)
                .to_string_lossy()
                .into_owned()
        };
        let mut names: Vec<String> = match fs::read_dir(&full) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => return 0,
        };
        names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
        struct Row {
            is_file: bool,
            name: String,
            child_rel: String,
            path: String,
            size: u64,
        }
        let mut rows: Vec<Row> = Vec::new();
        for name in names {
            let path = Path::new(&full).join(&name).to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{}/{}", rel, name)
            };
            let is_file = !Path::new(&path).is_dir();
            let size = if is_file {
                fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            rows.push(Row {
                is_file,
                name,
                child_rel,
                path,
                size,
            });
        }
        // Py: rows.sort(key=lambda row: (row[0], row[1].lower()))
        rows.sort_by(|a, b| (a.is_file, a.name.to_lowercase()).cmp(&(b.is_file, b.name.to_lowercase())));
        // setSortingEnabled(True) re-sorts the top level by column 0
        if depth == 0 {
            rows.sort_by(|a, b| a.name.cmp(&b.name));
        }
        let mut count = 0;
        for row in rows {
            let is_file = row.is_file;
            self.all_rows.push(NestedRow {
                name: row.name,
                rel: row.child_rel.clone(),
                path: row.path,
                dir: !is_file,
                size: row.size,
                depth,
            });
            count += 1;
            if !is_file {
                count += self.add_dir(&row.child_rel, depth + 1);
            }
        }
        count
    }

    fn selected_paths(&self) -> Vec<NestedRow> {
        self.all_rows
            .iter()
            .filter(|r| self.selected.contains(&r.rel))
            .cloned()
            .collect()
    }

    fn dest_dir(&self) -> String {
        let picked = self.selected_paths();
        if picked.is_empty() {
            return self.src.clone();
        }
        let first = &picked[0];
        if first.dir {
            first.path.clone()
        } else {
            Path::new(&first.path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.src.clone())
        }
    }

    fn path_of(&self, rel: &str) -> String {
        Path::new(&self.src)
            .join(rel)
            .to_string_lossy()
            .into_owned()
    }

    // ---------------------------------------------------------------- extract

    /// Py staticmethod `_count_files`
    fn count_files(root: &str) -> usize {
        let mut total = 0usize;
        let mut stack = vec![root.to_string()];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p.to_string_lossy().into_owned());
                    } else {
                        total += 1;
                    }
                }
            }
        }
        total
    }

    fn on_extract(&mut self, selected_only: bool, blocked: bool) {
        if blocked || self.error.is_some() {
            return;
        }
        let picked = if selected_only {
            let p = self.selected_paths();
            if p.is_empty() {
                msg_info(
                    "IMG Manager",
                    "Nothing selected.\n\nCtrl+Click or Shift+Click \
                     entries first (Ctrl+A selects everything).",
                );
                return;
            }
            Some(p)
        } else {
            None
        };
        ask_folder("Extract to folder");
        self.extract_pending = Some(picked);
    }

    // -------------------------------------------------------------- actions

    fn valid_name(name: &str) -> bool {
        if name.is_empty() || name == "." || name == ".." {
            return false;
        }
        !name.contains('/') && !name.contains('\\') && !name.contains('\0')
    }

    fn err(text: &str) {
        msg_warning("IMG Manager", text);
    }

    fn info(text: &str) {
        msg_info("IMG Manager", text);
    }

    fn on_open(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        let picked = self.selected_paths();
        if picked.len() != 1 {
            Self::info("Select exactly one file to open.");
            return;
        }
        let entry = picked[0].clone();
        if entry.dir {
            Self::info("Folders cannot be opened \u{2014} select a file.");
            return;
        }
        let data = match fs::read(&entry.path) {
            Ok(d) => d,
            Err(exc) => {
                Self::err(&format!("Cannot read {}:\n{}", entry.rel, exc));
                return;
            }
        };
        if _looks_like_text(&data) {
            self.script_orig = Some((entry.rel.clone(), data.clone()));
            self.child = Some(ChildDialog::Script(Box::new(ScriptEditorDialog::new(
                &entry.rel, &data,
            ))));
            return;
        }
        if ArchiveViewerDialog::sniff(&data, &entry.rel).is_some() {
            let viewer = ArchiveViewerDialog::new(&entry.rel, &data);
            if let Some(e) = viewer.error() {
                Self::err(e);
                return;
            }
            self.child = Some(ChildDialog::Archive(Box::new(viewer)));
            return;
        }
        let default_name = entry.rel.rsplit('/').next().unwrap_or("").to_string();
        ask_save_file(&format!("Save a copy of {}", entry.rel));
        shell().lock().unwrap().file_name = Some(default_name);
        self.save_pending = Some((entry.rel.clone(), data));
    }

    fn on_add_file(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        ask_open_file("Add file to image");
        self.open_file_pending = true;
    }

    fn add_file_after(&mut self, src: String) {
        let dest_dir = self.dest_dir();
        let base = file_name_of(&src);
        let dest = Path::new(&dest_dir)
            .join(&base)
            .to_string_lossy()
            .into_owned();
        if Path::new(&dest).exists() {
            ask_confirm(
                "IMG Manager",
                &format!("{} already exists here.\nReplace it?", base),
            );
            self.confirm_pending = Some(PendingConfirm::ReplaceFile { src, dest });
        } else {
            self.do_add_file(&src, &dest);
        }
    }

    fn do_add_file(&mut self, src: &str, dest: &str) {
        if let Err(exc) = fs::copy(src, dest) {
            Self::err(&format!("Add file failed:\n{}", exc));
            return;
        }
        self._rebuild();
    }

    fn on_add_folder(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        ask_folder("Add folder to image");
        self.add_folder_pending = true;
    }

    fn add_folder_after(&mut self, src: String) {
        let base = Path::new(&src.trim_end_matches(['/', '\\']))
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if base.is_empty() {
            Self::err("Cannot determine the folder name.");
            return;
        }
        let dest = Path::new(&self.dest_dir())
            .join(&base)
            .to_string_lossy()
            .into_owned();
        if Path::new(&dest).exists() {
            ask_confirm(
                "IMG Manager",
                &format!("/{} already exists here.\nReplace it?", base),
            );
            self.confirm_pending = Some(PendingConfirm::ReplaceFolder { src, dest });
        } else {
            self.do_add_folder(&src, &dest);
        }
    }

    fn do_add_folder(&mut self, src: &str, dest: &str) {
        if let Err(exc) = copytree(src, dest) {
            Self::err(&format!("Add folder failed:\n{}", exc));
            return;
        }
        self._rebuild();
    }

    fn on_new_folder(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        ask_text("IMG Manager", "New folder name:");
        self.new_folder_pending = true;
    }

    fn new_folder_after(&mut self, text: String) {
        let name = text.trim().trim_matches('/').to_string();
        if !Self::valid_name(&name) {
            if !name.is_empty() {
                Self::err("Invalid name: no slashes, backslashes or dots.");
            }
            return;
        }
        let dest = Path::new(&self.dest_dir())
            .join(&name)
            .to_string_lossy()
            .into_owned();
        if Path::new(&dest).exists() {
            Self::err(&format!("/{} already exists here.", name));
            return;
        }
        if let Err(exc) = fs::create_dir(&dest) {
            Self::err(&format!("Create failed:\n{}", exc));
            return;
        }
        self._rebuild();
    }

    fn on_delete(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        let picked = self.selected_paths();
        if picked.is_empty() {
            Self::info("Select one or more entries to delete.");
            return;
        }
        let word = if picked.len() == 1 { "entry" } else { "entries" };
        ask_confirm(
            "IMG Manager",
            &format!(
                "Delete {} selected {} from the extracted copy?",
                picked.len(),
                word
            ),
        );
        self.confirm_pending = Some(PendingConfirm::Delete(picked));
    }

    fn do_delete(&mut self, picked: Vec<NestedRow>) {
        for entry in picked {
            let res = if entry.dir {
                fs::remove_dir_all(&entry.path)
            } else {
                fs::remove_file(&entry.path)
            };
            if let Err(exc) = res {
                Self::err(&format!("Delete failed:\n{}", exc));
                break;
            }
        }
        self._rebuild();
    }

    fn on_refresh(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        self._rebuild();
    }

    fn on_pack(&mut self, blocked: bool) {
        if blocked {
            return;
        }
        let packed = match self.packer.as_ref() {
            None => {
                Self::err("There is nothing to pack.");
                return;
            }
            Some(Packer::ImgCreater) => {
                let src = self.src.clone();
                self.pack_with_img_creater(&src)
            }
            Some(Packer::Spec(spec)) => {
                let src = self.src.clone();
                spec.rebuild(&src)
            }
        };
        match packed {
            Err(exc) => Self::err(&format!("Pack failed:\n{}", exc)),
            Ok(bytes) => {
                if bytes.is_empty() {
                    Self::err("Packing produced no data.");
                    return;
                }
                self.packed = Some(bytes);
                self.accepted = true;
                self.open = false;
            }
        }
    }

    fn pack_with_img_creater(&self, src_dir: &str) -> Result<Vec<u8>, String> {
        let rt = Runtime::new();
        if !Path::new(&rt.img_creater).exists() {
            return Err("img-creater.exe is missing from assets/.".into());
        }
        let out = Path::new(self.work.as_deref().unwrap_or(""))
            .join("packed.img")
            .to_string_lossy()
            .into_owned();
        if Path::new(&out).exists() {
            let _ = fs::remove_file(&out);
        }
        let argv = vec![
            rt.img_creater,
            "-zlz4hc,9".into(),
            out.clone(),
            src_dir.to_string(),
        ];
        let r = run_capture(&argv, Some(600))
            .map_err(|e| format!("img-creater.exe failed:\n{}", e))?;
        if r.code != 0 || !Path::new(&out).is_file() {
            let detail = format!("{}{}", r.stderr, r.stdout);
            let detail: String = detail.trim().chars().take(500).collect();
            return Err(format!(
                "img-creater.exe could not pack this image:\n{}",
                detail
            ));
        }
        fs::read(&out).map_err(|e| format!("Cannot read the packed image:\n{}", e))
    }

    // ------------------------------------------------------------------ show

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let size = Vec2::new(880.0, 600.0);
        let blocked = has_modal() || self.child.is_some() || self.sub.is_some();
        let ops_on = self.error.is_none() && !blocked;

        let mut clicked_open = false;
        let mut clicked_extract: Option<bool> = None;
        let mut clicked_add_file = false;
        let mut clicked_add_folder = false;
        let mut clicked_new_folder = false;
        let mut clicked_delete = false;
        let mut clicked_refresh = false;
        let mut clicked_cancel = false;
        let mut clicked_pack = false;
        let mut pointer: Option<Pos2> = None;
        let mut primary_clicked = false;
        let mut ctrl = false;
        let mut shift = false;
        let mut double_clicked = false;
        let mut row_rects: Vec<(usize, Rect)> = Vec::new();

        egui::Area::new(egui::Id::new("nested_img"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                ui.input(|i| {
                    primary_clicked = i.pointer.button_pressed(egui::PointerButton::Primary);
                    pointer = i.pointer.latest_pos();
                    double_clicked = i.pointer.double_pressed();
                    ctrl = i.modifiers.command || i.modifiers.ctrl;
                    shift = i.modifiers.shift;
                });
                egui::Frame::none()
                    .fill(Color32::from_rgb(0x17, 0x1a, 0x21))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x2b, 0x32, 0x42)))
                    .rounding(6.0)
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.set_min_size(size - Vec2::new(24.0, 24.0));
                        // header (QLabel: error text or "<arcname> . N entries . hint")
                        ui.label(
                            egui::RichText::new(&self.header)
                                .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                                .size(11.0),
                        );
                        ui.add_space(8.0);

                        // tree: header row + rows
                        let tree_w = size.x - 40.0;
                        egui::ScrollArea::vertical()
                            .id_salt("nested_tree")
                            .max_height(330.0)
                            .show(ui, |ui| {
                                ui.set_min_width(tree_w);
                                // QHeaderView::section
                                let (hrect, _) = ui.allocate_exact_size(
                                    Vec2::new(tree_w, 22.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    hrect,
                                    0.0,
                                    Color32::from_rgb(0x1c, 0x21, 0x30),
                                );
                                ui.painter().line_segment(
                                    [
                                        hrect.left_bottom(),
                                        hrect.right_bottom(),
                                    ],
                                    Stroke::new(1.0, Color32::from_rgb(0x2b, 0x32, 0x42)),
                                );
                                gui_text(
                                    ui.painter(),
                                    Rect::from_min_size(
                                        hrect.min + Vec2::new(6.0, 0.0),
                                        Vec2::new(tree_w - 190.0, 22.0),
                                    ),
                                    "Name",
                                    Color32::from_rgb(0xaa, 0xb2, 0xc5),
                                    11.0,
                                    Align::Min,
                                    Align::Center,
                                );
                                gui_text(
                                    ui.painter(),
                                    Rect::from_min_size(
                                        hrect.min + Vec2::new(tree_w - 184.0, 0.0),
                                        Vec2::new(100.0, 22.0),
                                    ),
                                    "Size",
                                    Color32::from_rgb(0xaa, 0xb2, 0xc5),
                                    11.0,
                                    Align::Min,
                                    Align::Center,
                                );
                                gui_text(
                                    ui.painter(),
                                    Rect::from_min_size(
                                        hrect.min + Vec2::new(tree_w - 84.0, 0.0),
                                        Vec2::new(80.0, 22.0),
                                    ),
                                    "Type",
                                    Color32::from_rgb(0xaa, 0xb2, 0xc5),
                                    11.0,
                                    Align::Min,
                                    Align::Center,
                                );

                                // rows, flat walk with expansion stack
                                let mut show_stack: Vec<bool> = Vec::new();
                                let mut visible_idx: Vec<usize> = Vec::new();
                                for (i, r) in self.all_rows.iter().enumerate() {
                                    let visible =
                                        r.depth == 0 || *show_stack.get(r.depth - 1).unwrap_or(&false);
                                    show_stack.truncate(r.depth);
                                    if r.dir {
                                        show_stack.push(
                                            visible && self.expanded.contains(&r.rel),
                                        );
                                    }
                                    if visible {
                                        visible_idx.push(i);
                                    }
                                }
                                for i in visible_idx {
                                    let r = &self.all_rows[i];
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(tree_w, 20.0),
                                        egui::Sense::click(),
                                    );
                                    row_rects.push((i, rect));
                                    if i % 2 == 1 {
                                        ui.painter().rect_filled(
                                            rect,
                                            0.0,
                                            Color32::from_rgb(0x17, 0x1b, 0x24),
                                        );
                                    }
                                    let sel = self.selected.contains(&r.rel);
                                    if sel {
                                        ui.painter().rect_filled(
                                            rect,
                                            0.0,
                                            Color32::from_rgb(0x2f, 0x5f, 0x9e),
                                        );
                                    }
                                    let color = if sel {
                                        Color32::WHITE
                                    } else {
                                        Color32::from_rgb(0xe6, 0xe9, 0xef)
                                    };
                                    let indent = 6.0 + r.depth as f32 * 14.0;
                                    if r.dir {
                                        gui_text(
                                            ui.painter(),
                                            Rect::from_min_size(
                                                rect.min + Vec2::new(indent, 0.0),
                                                Vec2::new(12.0, 20.0),
                                            ),
                                            if self.expanded.contains(&r.rel) {
                                                "\u{25be}"
                                            } else {
                                                "\u{25b8}"
                                            },
                                            Color32::from_rgb(0x8a, 0x93, 0xa6),
                                            10.0,
                                            Align::Min,
                                            Align::Center,
                                        );
                                    }
                                    gui_text(
                                        ui.painter(),
                                        Rect::from_min_size(
                                            rect.min + Vec2::new(indent + 12.0, 0.0),
                                            Vec2::new(tree_w - indent - 210.0, 20.0),
                                        ),
                                        &r.name,
                                        color,
                                        12.0,
                                        Align::Min,
                                        Align::Center,
                                    );
                                    let size_str = if r.dir {
                                        String::new()
                                    } else {
                                        fmt_size(r.size)
                                    };
                                    gui_text(
                                        ui.painter(),
                                        Rect::from_min_size(
                                            rect.min + Vec2::new(tree_w - 184.0, 0.0),
                                            Vec2::new(100.0, 20.0),
                                        ),
                                        &size_str,
                                        color,
                                        12.0,
                                        Align::Min,
                                        Align::Center,
                                    );
                                    gui_text(
                                        ui.painter(),
                                        Rect::from_min_size(
                                            rect.min + Vec2::new(tree_w - 84.0, 0.0),
                                            Vec2::new(80.0, 20.0),
                                        ),
                                        if r.dir { "Folder" } else { "File" },
                                        color,
                                        12.0,
                                        Align::Min,
                                        Align::Center,
                                    );
                                    if resp.clicked() && !blocked {
                                        if ctrl {
                                            if sel {
                                                self.selected.retain(|s| s != &r.rel);
                                            } else {
                                                self.selected.push(r.rel.clone());
                                            }
                                        } else if shift {
                                            let first = self
                                                .selected
                                                .first()
                                                .cloned()
                                                .and_then(|f| {
                                                    visible_idx.iter().position(|&j| {
                                                        self.all_rows[j].rel == f
                                                    })
                                                });
                                            let (a, b) = match first {
                                                Some(p) => (
                                                    p.min(visible_idx.len() - 1),
                                                    p.max(visible_idx.len() - 1),
                                                ),
                                                None => {
                                                    let p = visible_idx
                                                        .iter()
                                                        .position(|&j| j == i)
                                                        .unwrap_or(0);
                                                    (p, p)
                                                }
                                            };
                                            self.selected.clear();
                                            for k in a..=b {
                                                let n = self.all_rows[visible_idx[k]].rel.clone();
                                                if !self.selected.contains(&n) {
                                                    self.selected.push(n);
                                                }
                                            }
                                        } else {
                                            self.selected.clear();
                                            self.selected.push(r.rel.clone());
                                        }
                                    }
                                    if resp.double_clicked() && r.dir && !blocked {
                                        let rel = r.rel.clone();
                                        if let Some(pos) = self.expanded.iter().position(|e| *e == rel)
                                        {
                                            self.expanded.remove(pos);
                                        } else {
                                            self.expanded.push(rel);
                                        }
                                    }
                                }
                            });

                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(
                                "Editing changes the extracted copy only \u{2014} the image \
                                 is rebuilt when you press Pack, then written to the staged \
                                 initrd.",
                            )
                            .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                            .size(11.0),
                        );
                        ui.add_space(8.0);

                        // row1: operation buttons
                        ui.horizontal(|ui| {
                            let labels = [
                                ("Open", 0),
                                ("Extract selected\u{2026}", 1),
                                ("Extract all\u{2026}", 2),
                                ("Add File\u{2026}", 3),
                                ("Add Folder\u{2026}", 4),
                                ("New Folder", 5),
                                ("Delete", 6),
                                ("Refresh", 7),
                            ];
                            for (label, id) in labels {
                                if ui
                                    .add_enabled(
                                        ops_on,
                                        egui::Button::new(egui::RichText::new(label).size(12.0)),
                                    )
                                    .clicked()
                                {
                                    match id {
                                        0 => clicked_open = true,
                                        1 => clicked_extract = Some(true),
                                        2 => clicked_extract = Some(false),
                                        3 => clicked_add_file = true,
                                        4 => clicked_add_folder = true,
                                        5 => clicked_new_folder = true,
                                        6 => clicked_delete = true,
                                        _ => clicked_refresh = true,
                                    }
                                }
                            }
                        });
                        ui.add_space(8.0);

                        // row2: Cancel + Pack && Save
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    ops_on && self.packer.is_some(),
                                    egui::Button::new(
                                        egui::RichText::new("Pack && Save").size(12.0).strong(),
                                    )
                                    .fill(Color32::from_rgb(0x15, 0x58, 0xb0))
                                    .stroke(Stroke::new(
                                        1.0,
                                        Color32::from_rgb(0x2f, 0x7a, 0xd6),
                                    )),
                                )
                                .clicked()
                            {
                                clicked_pack = true;
                            }
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(egui::RichText::new("Cancel").size(12.0)),
                                )
                                .clicked()
                            {
                                clicked_cancel = true;
                            }
                        });
                    });
            });

        // ---- actions ----
        if clicked_cancel {
            self.open = false;
        }
        self.on_open(blocked);
        if let Some(sel) = clicked_extract {
            self.on_extract(sel, blocked);
        }
        if clicked_add_file {
            self.on_add_file(blocked);
        }
        if clicked_add_folder {
            self.on_add_folder(blocked);
        }
        if clicked_new_folder {
            self.on_new_folder(blocked);
        }
        if clicked_delete {
            self.on_delete(blocked);
        }
        if clicked_refresh {
            self.on_refresh(blocked);
        }
        if clicked_pack {
            self.on_pack(blocked);
        }

        // ---- async results ----
        // extract -> folder picker
        if self.extract_pending.is_some() {
            if let Some(res) = take_folder_result() {
                let picked = self.extract_pending.take().flatten();
                if let Some(dest) = res {
                    self.finish_extract(picked, &dest);
                }
            }
        }
        // save a copy -> save file picker
        if self.save_pending.is_some() {
            if let Some(res) = take_file_result() {
                let (rel, data) = self.save_pending.take().unwrap();
                if let Some(dest) = res {
                    match fs::write(&dest, &data) {
                        Ok(()) => Self::info(&format!("Saved a copy to:\n{}", dest)),
                        Err(exc) => {
                            Self::err(&format!("Save failed:\n{}", exc));
                        }
                    }
                }
                let _ = rel;
            }
        }
        // add file -> open file picker
        if self.open_file_pending {
            if let Some(res) = take_file_result() {
                self.open_file_pending = false;
                if let Some(src) = res {
                    self.add_file_after(src);
                }
            }
        }
        // add folder -> folder picker
        if self.add_folder_pending {
            if let Some(res) = take_folder_result() {
                self.add_folder_pending = false;
                if let Some(src) = res {
                    self.add_folder_after(src);
                }
            }
        }
        // new folder -> text input
        if self.new_folder_pending {
            if let Some(res) = take_text_result() {
                self.new_folder_pending = false;
                if let Some(text) = res {
                    self.new_folder_after(text);
                }
            }
        }
        // confirm boxes
        if self.confirm_pending.is_some() {
            if let Some(yes) = take_confirm_result() {
                let pending = self.confirm_pending.take().unwrap();
                if yes {
                    match pending {
                        PendingConfirm::ReplaceFile { src, dest } => {
                            self.do_add_file(&src, &dest)
                        }
                        PendingConfirm::ReplaceFolder { src, dest } => {
                            if let Err(exc) = fs::remove_dir_all(&dest) {
                                Self::err(&format!("Replace failed:\n{}", exc));
                            } else {
                                self.do_add_folder(&src, &dest);
                            }
                        }
                        PendingConfirm::Delete(picked) => self.do_delete(picked),
                    }
                }
            }
        }

        // ---- child dialogs (Py modal exec) ----
        let mut closed: Option<ChildDialog> = None;
        if let Some(c) = self.child.as_mut() {
            let alive = match c {
                ChildDialog::Script(d) => d.show(ctx),
                ChildDialog::Archive(d) => d.show(ctx),
            };
            if !alive {
                closed = self.child.take();
            }
        }
        if let Some(c) = closed {
            match c {
                ChildDialog::Script(d) => {
                    if d.accepted == Some(true) {
                        if let Some((rel, orig)) = self.script_orig.take() {
                            let payload = d.result_bytes();
                            if payload != orig {
                                let path = self.path_of(&rel);
                                match fs::write(&path, &payload) {
                                    Ok(()) => {
                                        self._rebuild();
                                        Self::info(&format!("Saved:\n{}", rel));
                                    }
                                    Err(exc) => {
                                        Self::err(&format!("Save failed:\n{}", exc));
                                    }
                                }
                            }
                        }
                    }
                }
                // Py: viewer.exec(); return - viewer edits are not written back
                ChildDialog::Archive(_) => {}
            }
        }
        // archive viewer Edit... -> NestedImgDialog on its extracted work dir
        if let Some(ChildDialog::Archive(v)) = self.child.as_mut() {
            if v.edit_requested {
                let work = v.edit_work.take();
                v.edit_requested = false;
                if let Some(work) = work {
                    let spec = v.rebuild_spec();
                    let arcname = v.arcname().to_string();
                    let n = NestedImgDialog::new_extracted(
                        &arcname,
                        &work,
                        Some(Packer::Spec(spec)),
                        "rebuilt by IMG Manager",
                    );
                    self.sub = Some(Box::new(n));
                    self.sub_work = Some(work);
                }
            }
        }
        // the sub dialog on top of the viewer
        let mut closed_sub: Option<Box<NestedImgDialog>> = None;
        if let Some(s) = self.sub.as_mut() {
            if !s.show(ctx) {
                closed_sub = self.sub.take();
            }
        }
        if let Some(s) = closed_sub {
            // Py: dlg.exec(); packed = dlg.packed_bytes(); rmtree(work)
            let packed = s.packed_bytes();
            if let Some(work) = self.sub_work.take() {
                let _ = fs::remove_dir_all(&work);
            }
            if let (Some(packed), Some(ChildDialog::Archive(v))) =
                (packed, self.child.as_mut())
            {
                v.set_packed(packed);
            }
        }

        // close + work cleanup (Py done())
        if !self.open && !self.close_cleanup {
            self.close_cleanup = true;
            if let Some(work) = self.work.take() {
                let _ = fs::remove_dir_all(work);
            }
        }
        self.open
    }

    fn finish_extract(&mut self, picked: Option<Vec<NestedRow>>, dest: &str) {
        let mut count = 0usize;
        let result: Result<(), String> = (|| match &picked {
            None => {
                fs::create_dir_all(dest).map_err(|e| e.to_string())?;
                count = Self::count_files(&self.src);
                copytree(&self.src, dest)
            }
            Some(entries) => {
                for entry in entries {
                    let target = if entry.rel.is_empty() {
                        dest.to_string()
                    } else {
                        Path::new(dest)
                            .join(entry.rel.replace('/', "\\"))
                            .to_string_lossy()
                            .into_owned()
                    };
                    if entry.dir {
                        if Path::new(&entry.path).is_dir() {
                            count += Self::count_files(&entry.path);
                            copytree(&entry.path, &target)?;
                        }
                    } else {
                        let parent = Path::new(&target)
                            .parent()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| dest.to_string());
                        fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
                        fs::copy(&entry.path, &target).map_err(|e| e.to_string())?;
                        count += 1;
                    }
                }
                Ok(())
            }
        })();
        match result {
            Ok(()) => Self::info(&format!("Extracted {} entries to:\n{}", count, dest)),
            Err(exc) => Self::err(&format!("Extract failed:\n{}", exc)),
        }
    }
}

/// tempfile.mkdtemp(prefix, dir=...)
fn mkdtemp(dir: &str, prefix: &str) -> Result<String, String> {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for i in 0..1000u32 {
        let path = Path::new(dir)
            .join(format!("{}{:016x}{:02x}", prefix, n, i))
            .to_string_lossy()
            .into_owned();
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not create a temporary directory".into())
}

// ---- LogSignals / _LineTee / LogDialog / InfoDialog / PackageSelectDialog
//      (Py 6299-6664) ----

#[repr(C)]
struct SystemTimeWin {
    w_year: u16,
    w_month: u16,
    w_day_of_week: u16,
    w_day: u16,
    w_hour: u16,
    w_minute: u16,
    w_second: u16,
    w_milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
}

/// time.strftime("%H:%M:%S")
fn stamp_now() -> String {
    unsafe {
        let mut st = SystemTimeWin {
            w_year: 0,
            w_month: 0,
            w_day_of_week: 0,
            w_day: 0,
            w_hour: 0,
            w_minute: 0,
            w_second: 0,
            w_milliseconds: 0,
        };
        GetLocalTime(&mut st);
        format!("{:02}:{:02}:{:02}", st.w_hour, st.w_minute, st.w_second)
    }
}

/// stdout redirect target while a printing CLI function runs (Py: sys.stdout
/// replaced by _LineTee). None = writes go to the real terminal.
fn print_target() -> &'static Mutex<Option<std::sync::Arc<Mutex<Vec<(String, bool)>>>>> {
    static T: OnceLock<Mutex<Option<std::sync::Arc<Mutex<Vec<(String, bool)>>>>>> = OnceLock::new();
    T.get_or_init(|| Mutex::new(None))
}

/// print() replacement for the functions run through `run_printing`:
/// forwards completed lines to the active LogDialog (echo flag set, like
/// _LineTee -> sink -> LogDialog.log).
fn emit(msg: &str) {
    let t = print_target().lock().unwrap();
    match t.as_ref() {
        Some(q) => q.lock().unwrap().push((msg.to_string(), true)),
        None => println!("{}", msg),
    }
}

fn panic_message(e: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = e.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = e.downcast_ref::<&str>() {
        (*s).to_string()
    } else {
        "unknown error".into()
    }
}

/// The `window` handle handed to every _flow_* (thread-safe: queues only).
#[derive(Clone)]
pub struct FlowHost {
    queue: std::sync::Arc<Mutex<Vec<(String, bool)>>>,
    close: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl FlowHost {
    /// The `log` callable handed to every _flow_* (echoes to terminal too).
    pub fn log(&self, msg: &str) {
        self.queue.lock().unwrap().push((msg.to_string(), true));
    }
    /// window.update_log(msg) - transcript only, no terminal echo.
    pub fn update_log(&self, msg: &str) {
        self.queue.lock().unwrap().push((msg.to_string(), false));
    }
    pub fn request_close(&self) {
        self.close
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

pub struct LogDialog {
    title: String,
    head: String,
    lines: Vec<String>,
    // consecutive-duplicate collapse (repeats rewrite the last line with a
    // live xN counter)
    dup_msg: Option<String>,
    dup_count: u32,
    // terminal echo throttle: only re-print at x10 / x100 / x1000 / x10000
    echo_msg: Option<String>,
    echo_count: u32,
    finished: bool,
    info_mode: bool,
    queue: std::sync::Arc<Mutex<Vec<(String, bool)>>>,
    close_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub open: bool,
    save_pending: bool,
    head_override: Option<String>,
}

impl LogDialog {
    /// Py LogDialog(title="Working")
    pub fn new(title: &str) -> LogDialog {
        LogDialog {
            title: title.to_string(),
            head: title.to_string(),
            lines: Vec::new(),
            dup_msg: None,
            dup_count: 0,
            echo_msg: None,
            echo_count: 0,
            finished: false,
            info_mode: false,
            queue: std::sync::Arc::new(Mutex::new(Vec::new())),
            close_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            open: true,
            save_pending: false,
            head_override: None,
        }
    }

    /// Py InfoDialog(title, text): same shell, filled in one go.
    pub fn new_filled(title: &str, text: &str) -> LogDialog {
        let mut d = LogDialog::new(title);
        d.info_mode = true;
        d.lines = text.split('\n').map(|s| s.to_string()).collect();
        d
    }

    pub fn finished_run(&self) -> bool {
        self.finished
    }

    /// The handle flows run against (Py: the dialog itself + its `log`).
    pub fn host(&self) -> FlowHost {
        FlowHost {
            queue: self.queue.clone(),
            close: self.close_flag.clone(),
        }
    }

    /// window.update_log(msg) - thread-safe, queues for the UI thread.
    pub fn update_log(&self, msg: &str) {
        self.queue.lock().unwrap().push((msg.to_string(), false));
    }

    /// window.request_close() - thread-safe.
    pub fn request_close(&self) {
        self.close_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    // ---------------------------------------------------------------- runners

    /// Start a (log, window, **args) flow on a worker thread.
    pub fn run_flow<F>(&mut self, f: F)
    where
        F: FnOnce(&dyn Fn(&str), &FlowHost) + Send + 'static,
    {
        let host = self.host();
        let q = self.queue.clone();
        std::thread::spawn(move || {
            let logfn = |msg: &str| {
                q.lock().unwrap().push((msg.to_string(), true));
            };
            // Py worker: try: flow_func(self.log, self, ...) except: print
            // ERROR + update_log("Error: ...") finally: request_close
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&logfn, &host)));
            if let Err(exc) = result {
                let msg = panic_message(&exc);
                println!("  ERROR: {}", msg);
                host.update_log(&format!("Error: {}", msg));
            }
            host.request_close();
        });
    }

    /// Run a CLI function that only prints(); replay its output line by line
    /// into this dialog and the terminal.
    pub fn run_printing<F>(&mut self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let q = self.queue.clone();
        let close = self.close_flag.clone();
        *print_target().lock().unwrap() = Some(q.clone());
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            if let Err(exc) = result {
                let msg = panic_message(&exc);
                q.lock().unwrap().push((format!("Error: {}", msg), true));
            }
            // Py finally: flush, sys.stdout = previous, request_close
            *print_target().lock().unwrap() = None;
            close.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }

    // ------------------------------------------------------------------ slots

    /// Drain worker output into the transcript (Py signal -> _append).
    fn drain(&mut self) {
        loop {
            let item = {
                let mut q = self.queue.lock().unwrap();
                if q.is_empty() {
                    None
                } else {
                    Some(q.remove(0))
                }
            };
            match item {
                Some((msg, echo)) => {
                    if echo {
                        self.echo(&msg);
                    }
                    self._append(&msg);
                }
                None => break,
            }
        }
        if self
            .close_flag
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self._finish();
        }
    }

    /// The terminal half of LogDialog.log(): throttled echo of repeats.
    fn echo(&mut self, text: &str) {
        if !text.is_empty() && Some(text) == self.echo_msg.as_deref() {
            self.echo_count += 1;
            if matches!(self.echo_count, 10 | 100 | 1000 | 10000) {
                println!("  {}  (x{})", text, self.echo_count);
            }
        } else {
            self.echo_msg = Some(text.to_string());
            self.echo_count = 1;
            println!("  {}", text);
        }
    }

    fn _append(&mut self, msg: &str) {
        let mut text = msg.to_string();
        // rstrip() then clamp runaway leading whitespace to 4 spaces
        while text.ends_with(|c: char| c.is_whitespace()) {
            text.pop();
        }
        let lead = text.len() - text.trim_start_matches(' ').len();
        if lead > 4 {
            text = format!("    {}", &text[lead..]);
        }
        let stamp = stamp_now();
        if !text.is_empty() && Some(text.as_str()) == self.dup_msg.as_deref() {
            self.dup_count += 1;
            let line = format!("[{}] {}  \u{d7}{}", stamp, text, self.dup_count);
            match self.lines.last_mut() {
                Some(last) => *last = line,
                None => self.lines.push(line),
            }
        } else {
            self.dup_msg = Some(text.clone());
            self.dup_count = 1;
            if text.is_empty() {
                self.lines.push(String::new());
            } else {
                self.lines.push(format!("[{}] {}", stamp, text));
            }
        }
        // QPlainTextEdit maximumBlockCount(20000)
        if self.lines.len() > 20000 {
            let excess = self.lines.len() - 20000;
            self.lines.drain(0..excess);
        }
    }

    fn _finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.info_mode {
            // InfoDialog._finish: mark done, no appended lines
            return;
        }
        self.dup_msg = None;
        self.dup_count = 0;
        self.lines.push(String::new());
        self.lines.push(format!(
            "[{}] finished \u{2014} you can copy or \
             save this log, then close the window",
            stamp_now()
        ));
        self.head = format!("{}  \u{2014}  finished", self.title);
        // Py also renames the window title - one eframe window here
    }

    // ---------------------------------------------------------------- actions

    fn copy_all(&mut self, ctx: &egui::Context) {
        let text = self.lines.join("\n");
        ctx.output_mut(|o| o.copied_text = Some(text));
        self.head = format!("{}  \u{2014}  copied to clipboard", self.title);
    }

    fn save_log(&mut self) {
        ask_save_file("Save log");
        shell().lock().unwrap().file_name = Some("twrp-log.txt".into());
        self.save_pending = true;
    }

    // ------------------------------------------------------------------- show

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        self.drain();

        let size = Vec2::new(780.0, 470.0);
        let blocked = has_modal();
        let mut clicked_copy = false;
        let mut clicked_save = false;
        let mut clicked_close = false;

        egui::Area::new(egui::Id::new("log_dialog"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(Color32::from_rgb(0x17, 0x1a, 0x21))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x2b, 0x32, 0x42)))
                    .rounding(6.0)
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.set_min_size(size - Vec2::new(24.0, 24.0));
                        // head (QLabel, 13px bold)
                        ui.label(
                            egui::RichText::new(&self.head)
                                .color(Color32::from_rgb(0xe6, 0xe9, 0xef))
                                .size(13.0)
                                .strong(),
                        );
                        ui.add_space(8.0);
                        // transcript (QPlainTextEdit, read-only, NoWrap)
                        let (body, _rsp) = egui::ScrollArea::both()
                            .id_salt("log_text")
                            .stick_to_bottom(true)
                            .max_height(size.y - 110.0)
                            .show(ui, |ui| {
                                ui.set_min_width(size.x - 40.0);
                                for line in &self.lines {
                                    ui.label(
                                        egui::RichText::new(line)
                                            .color(Color32::from_rgb(0xd7, 0xdc, 0xe6))
                                            .monospace()
                                            .size(12.0),
                                    );
                                }
                            });
                        let _ = body;
                        ui.add_space(8.0);
                        // buttons: Copy all | Save log... | stretch | Close
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(
                                        egui::RichText::new("Close").size(12.0).strong(),
                                    )
                                    .fill(Color32::from_rgb(0x15, 0x58, 0xb0))
                                    .stroke(Stroke::new(
                                        1.0,
                                        Color32::from_rgb(0x2f, 0x7a, 0xd6),
                                    )),
                                )
                                .clicked()
                            {
                                clicked_close = true;
                            }
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(
                                        egui::RichText::new("Save log\u{2026}").size(12.0),
                                    ),
                                )
                                .clicked()
                            {
                                clicked_save = true;
                            }
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(
                                        egui::RichText::new("Copy all").size(12.0),
                                    ),
                                )
                                .clicked()
                            {
                                clicked_copy = true;
                            }
                        });
                    });
            });

        if clicked_copy && !blocked {
            self.copy_all(ctx);
        }
        if clicked_save && !blocked {
            self.save_log();
        }
        if clicked_close && !blocked {
            self.open = false;
        }

        // save-as result
        if self.save_pending {
            if let Some(res) = take_file_result() {
                self.save_pending = false;
                if let Some(path) = res {
                    let text = self.lines.join("\n");
                    match fs::write(&path, text) {
                        Ok(()) => {
                            self.head = format!("{}  \u{2014}  saved: {}", self.title, path);
                        }
                        Err(exc) => {
                            msg_warning("IMG Manager", &format!("Save failed:\n{}", exc));
                        }
                    }
                }
            }
        }
        self.open
    }
}

/// Checkbox picker for system app packages: multi-select (any combination),
/// select-all, or a manual comma-separated entry line (Py 6593-6664).
pub struct PackageSelectDialog {
    pub title: String,
    packages: Vec<String>,
    checked: Vec<bool>,
    manual: String,
    count: String,
    pub open: bool,
    pub accepted: bool,
}

impl PackageSelectDialog {
    pub fn new(title: &str, packages: &[String]) -> PackageSelectDialog {
        let mut d = PackageSelectDialog {
            title: title.to_string(),
            packages: packages.to_vec(),
            checked: vec![false; packages.len()],
            manual: String::new(),
            count: String::new(),
            open: true,
            accepted: false,
        };
        d.refresh_count();
        d
    }

    fn refresh_count(&mut self) {
        let n = self.checked.iter().filter(|c| **c).count();
        self.count = format!("{} checked / {} listed", n, self.packages.len());
    }

    pub fn selected_packages(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .packages
            .iter()
            .zip(&self.checked)
            .filter(|(_, c)| **c)
            .map(|(p, _)| p.clone())
            .collect();
        for t in split_comma_ws(&self.manual) {
            if !out.contains(&t) {
                out.push(t);
            }
        }
        out
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        let size = Vec2::new(440.0, 470.0);
        let blocked = has_modal();
        let mut select_all = false;
        let mut clear = false;
        let mut ok = false;
        let mut cancel = false;

        egui::Area::new(egui::Id::new("pkg_select"))
            .order(egui::Order::Foreground)
            .fixed_pos(ctx.screen_rect().center() - size / 2.0)
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(Color32::from_rgb(0x17, 0x1a, 0x21))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(0x2b, 0x32, 0x42)))
                    .rounding(6.0)
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.set_min_size(size - Vec2::new(24.0, 24.0));
                        ui.label(
                            egui::RichText::new(
                                "Select the package(s) to remove via checkbox, use \
                                 'Select all', or type package name(s) below:",
                            )
                            .color(Color32::from_rgb(0xe6, 0xe9, 0xef))
                            .size(12.0),
                        );
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("pkg_list")
                            .max_height(250.0)
                            .show(ui, |ui| {
                                for i in 0..self.packages.len() {
                                    let mut on = self.checked[i];
                                    if ui.checkbox(&mut on, &self.packages[i]).changed() {
                                        self.checked[i] = on;
                                        self.refresh_count();
                                    }
                                }
                            });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(
                                        egui::RichText::new("Select all").size(12.0),
                                    ),
                                )
                                .clicked()
                            {
                                select_all = true;
                            }
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(egui::RichText::new("Clear").size(12.0))
                                        .fill(Color32::from_rgb(0x23, 0x28, 0x38)),
                                )
                                .clicked()
                            {
                                clear = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    egui::RichText::new(&self.count)
                                        .color(Color32::from_rgb(0x8a, 0x93, 0xa6))
                                        .size(12.0),
                                );
                            });
                        });
                        ui.add_space(6.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.manual)
                                .hint_text(
                                    "Or type package name(s), comma-separated \
                                     (e.g. com.a, com.b)",
                                )
                                .font(FontId::monospace(12.0))
                                .desired_width(f32::INFINITY),
                        );
                        ui.add_space(10.0);
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(egui::RichText::new("Cancel").size(12.0)),
                                )
                                .clicked()
                            {
                                cancel = true;
                            }
                            if ui
                                .add_enabled(
                                    !blocked,
                                    egui::Button::new(
                                        egui::RichText::new("Uninstall").size(12.0).strong(),
                                    )
                                    .fill(Color32::from_rgb(0x15, 0x58, 0xb0))
                                    .stroke(Stroke::new(
                                        1.0,
                                        Color32::from_rgb(0x2f, 0x7a, 0xd6),
                                    )),
                                )
                                .clicked()
                            {
                                ok = true;
                            }
                        });
                    });
            });

        if select_all {
            for c in &mut self.checked {
                *c = true;
            }
            self.refresh_count();
        }
        if clear {
            for c in &mut self.checked {
                *c = false;
            }
            self.refresh_count();
        }
        if cancel && !blocked {
            self.open = false;
        }
        if ok && !blocked {
            self.accepted = true;
            self.open = false;
        }
        self.open
    }
}

// ---- ImgManagerWindow (Py 6667-8273) ----

pub const IMG_W: i32 = 1100;
pub const IMG_H: i32 = 700;
pub const IMG_HDR_H: i32 = 46;
pub const IMG_RADIUS: i32 = 14;
pub const IMG_CTL_SIZE: i32 = 26;
pub const IMG_MAX_HISTORY: usize = 40;

/// Toolbar + context-menu actions (Py ImgManagerWindow._ACTIONS).
pub const IMG_ACTIONS: [(&str, &str); 9] = [
    ("open", "Open"),
    ("extract", "Extract"),
    ("delete", "Delete"),
    ("rename", "Rename"),
    ("overwrite", "Overwrite"),
    ("add_file", "Add File"),
    ("add_folder", "Add Folder"),
    ("new_folder", "New Folder"),
    ("refresh", "Refresh"),
];

/// The CLI arguments shown in the three extra toolbar rows (Py _CLI_ACTIONS).
pub const IMG_CLI_ACTIONS: [(&str, &str); 17] = [
    ("info", "Info"),
    ("install_app", "Install as system app\u{2026}"),
    ("update_app", "Update as system app\u{2026}"),
    ("enable", "Enable TWRP"),
    ("disable", "Disable TWRP"),
    ("install_twrp", "Install TWRP"),
    ("repair_twrp", "Repair TWRP"),
    ("uninstall_twrp", "Uninstall TWRP"),
    ("install_hook", "Install hook"),
    ("repair_hook", "Repair hook"),
    ("uninstall_hook", "Uninstall hook"),
    ("cleanup_uninstall", "Uninstall temp cleanup"),
    ("status", "Status"),
    ("list_apps", "List system apps"),
    ("uninstall_app", "Uninstall system app\u{2026}"),
    ("register_img", "Register .img"),
    ("unregister_img", "Unregister .img"),
];

/// Extra hover text for individual CLI buttons (Py _BTN_TOOLTIPS).
const IMG_TIP_CLEANUP: &str = "Delete overlay.d/sbin/uninstall.txt (the pending uninstall list)\n\
                               from the image. Run it ONCE after the boot that applied an\n\
                               uninstall - otherwise the same list runs on every boot and\n\
                               would remove the app again if you reinstall it later.";

#[repr(C)]
struct FileTimeW {
    low: u32,
    high: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *mut std::ffi::c_void,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: isize,
    ) -> isize;
    fn GetFileTime(
        h_file: isize,
        lp_creation_time: *mut FileTimeW,
        lp_last_access_time: *mut FileTimeW,
        lp_last_write_time: *mut FileTimeW,
    ) -> i32;
    fn FileTimeToSystemTime(lp_file_time: *const FileTimeW, lp_system_time: *mut SystemTimeWin) -> i32;
    fn SystemTimeToTzSpecificLocalTime(
        lp_time_zone_information: *const std::ffi::c_void,
        lp_universal_time: *const SystemTimeWin,
        lp_local_time: *mut SystemTimeWin,
    ) -> i32;
    fn CloseHandle(h_object: isize) -> i32;
}

fn empty_sys_time() -> SystemTimeWin {
    SystemTimeWin {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    }
}

/// time.strftime("%Y%m%d-%H%M%S") - backup file names, "now" stamps.
fn stamp_full() -> String {
    unsafe {
        let mut st = empty_sys_time();
        GetLocalTime(&mut st);
        format!(
            "{}{:02}{:02}-{:02}{:02}{:02}",
            st.w_year, st.w_month, st.w_day, st.w_hour, st.w_minute, st.w_second
        )
    }
}

/// time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(os.path.getmtime(p)))
fn file_mtime_stamp(path: &str) -> Result<String, String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // FILE_READ_ATTRIBUTES, share everything, open existing (+dirs)
        let h = CreateFileW(wide.as_ptr(), 0x80, 0x7, std::ptr::null_mut(), 3, 0x0200_0000, 0);
        if h == -1isize {
            return Err(format!("cannot stat {}", path));
        }
        let mut ft = FileTimeW { low: 0, high: 0 };
        let ok = GetFileTime(h, std::ptr::null_mut(), std::ptr::null_mut(), &mut ft);
        CloseHandle(h);
        if ok == 0 {
            return Err(format!("cannot stat {}", path));
        }
        let mut utc = empty_sys_time();
        if FileTimeToSystemTime(&ft, &mut utc) == 0 {
            return Err(format!("cannot stat {}", path));
        }
        let mut local = utc;
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0 {
            local = utc;
        }
        Ok(format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            local.w_year,
            local.w_month,
            local.w_day,
            local.w_hour,
            local.w_minute,
            local.w_second
        ))
    }
}

/// os.path.normpath (the parts that matter for comparing two paths here).
fn norm_path(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_string()
}

/// One row of the IMG tree (built by _add_children).
struct ImgNode {
    full: String,
    name: String,
    mode: u32,
    size: usize,
    virt: bool,
    children: Vec<ImgNode>,
}

/// The continuation a passed _confirm_live() runs (Py: the rest of _cli_*).
#[derive(Clone)]
enum Cont {
    InstallApp { force: bool, mode: String },
    UninstallApp { mode: String, label: String, pkgs: Vec<String> },
    Enable,
    Disable,
    InstallHook { force: bool },
    InstallTwrp { force: bool },
    UninstallTwrp,
    UninstallHook,
    CleanupUninstall,
}

/// One outstanding synchronous Qt call, replayed as its async result lands.
#[derive(Clone)]
enum Pending {
    /// confirm "No selection - extract the whole image?" -> folder picker
    ExtractWhole,
    /// folder picker in flight (Py _act_extract tail)
    ExtractFolder(Option<Vec<String>>),
    Delete(Vec<String>),
    AddFile { src: String, dest: String },
    AddFolder { src: String, root: String },
    Rename(String),
    NewFolder(String),
    /// confirm: write staged over live
    ApplyWrite,
    /// confirm: no backup exists, create one first?
    ApplyBackup,
    UninstallTwrp,
    UninstallHook,
    UnregisterImg,
    /// confirm: remove N packages (before _confirm_live)
    UninstallApp { label: String, mode: String, pkgs: Vec<String> },
    /// _confirm_live's question; cont runs when the answer is Yes
    Live { what: String, cont: Cont },
    /// dirty-close question (Py closeEvent)
    CloseDirty,
    /// admin password prompt (Py _admin_gate loop)
    AdminAsk { attempt: u32, op: Cont },
    /// "Wrong password" box showing; next prompt once it is dismissed
    AdminNext { attempt: u32, op: Cont },
    /// "3 wrong passwords" box showing; run as user once dismissed
    AdminDisabled { op: Cont },
    /// QInputDialog.getItem - restore backup
    RestorePick,
    RestoreConfirm(String),
    OverwritePick { old: String, mode: u32 },
    AddFilePick { dest: String },
    AddFolderPick { dest: String },
    SaveCopy { name: String, data: Vec<u8> },
    /// _open_unknown's 3-way question
    ChooseUnknown {
        name: String,
        data: Vec<u8>,
        reason: String,
    },
    /// getOpenFileNames for install/update as system app
    InstallPick { force: bool, mode: String },
    /// "The live image changed on disk - reload?"
    ReloadConfirm { new_hash: String },
}

pub struct ImgManagerWindow {
    w: i32,
    h: i32,
    hdr_h: i32,
    radius: i32,
    ctl_size: i32,
    // staging: every edit lands in a temp copy; Apply writes the live file
    real_path: String,
    stage_dir: String,
    path: String,
    mgr: InitrdManager,
    twrp: WSATWRP,
    hist_dir: String,
    hist: Vec<String>,
    hist_seq: u32,
    hpos: i32,
    real_hash: Option<String>,
    // tree
    entries: BTreeMap<String, (u32, usize)>,
    roots: Vec<ImgNode>,
    expanded: Vec<String>,
    selected: Vec<String>,
    scroll_y: f32,
    sort_col: i32,
    sort_asc: bool,
    // status
    last_action: String,
    dirty: bool,
    // chrome (Qt paintEvent / mousePressEvent)
    hover: Option<&'static str>,
    drag_offset: Option<Vec2>,
    close_rect: (i32, i32, i32, i32),
    max_rect: (i32, i32, i32, i32),
    min_rect: (i32, i32, i32, i32),
    maximized: bool,
    base_title: String,
    title_text: String,
    offset: Vec2,
    // Admin tick
    admin_checked: bool,
    admin_enabled: bool,
    admin_tip: String,
    // async state machines
    pending: Option<Pending>,
    /// has the current pending already asked its question this round?
    pending_asked: bool,
    install_paths: Vec<String>,
    install_cont: Option<Cont>,
    uninstall_mode: Option<String>,
    // children (Py modal exec() windows)
    log_children: Vec<(LogDialog, bool)>, // bool: run _after_live_change on close
    info_child: Option<LogDialog>,
    pkg_child: Option<PackageSelectDialog>,
    perm_child: Option<PermissionManagerWindow>,
    perm_pkg: String,
    perm_queue: Vec<(String, String)>,
    perm_profiles: BTreeMap<String, PermManagerResult>,
    viewer_child: Option<ArchiveViewerDialog>,
    viewer_target: Option<String>,
    nested_child: Option<NestedImgDialog>,
    nested_target: Option<String>,
    nested_fallback: Option<(String, Vec<u8>, String)>,
    script_child: Option<ScriptEditorDialog>,
    script_target: Option<(String, Vec<u8>, u32)>,
    menu: Option<(String, Pos2)>,
    close_cleanup: bool,
    pub open: bool,
}

impl ImgManagerWindow {
    /// Py ImgManagerWindow(initrd_path, source_path=None): stage a temp copy,
    /// build the CLI/flow engine, take the first history snapshot, load tree.
    pub fn new(initrd_path: &str, source_path: Option<&str>) -> ImgManagerWindow {
        let stage_dir =
            mkdtemp(&env_temp(), "imgmgr_").expect("mkdtemp(imgmgr_) failed");
        let base = file_name_of(initrd_path);
        let base = if base.is_empty() { "initrd.img".to_string() } else { base };
        let path = Path::new(&stage_dir).join(&base).to_string_lossy().into_owned();
        let _ = fs::copy(source_path.unwrap_or(initrd_path), &path);
        let mgr = InitrdManager { path: path.clone() };
        let twrp = WSATWRP::new();
        let hist_dir = Path::new(&stage_dir).join("history").to_string_lossy().into_owned();
        let _ = fs::create_dir_all(&hist_dir);
        let real_hash = file_hash(initrd_path);
        let base_title = format!("IMG Manager  \u{2014}  {}", base);
        let mut w = ImgManagerWindow {
            w: IMG_W,
            h: IMG_H,
            hdr_h: IMG_HDR_H,
            radius: IMG_RADIUS,
            ctl_size: IMG_CTL_SIZE,
            real_path: initrd_path.to_string(),
            stage_dir,
            path,
            mgr,
            twrp,
            hist_dir,
            hist: Vec::new(),
            hist_seq: 0,
            hpos: -1,
            real_hash,
            entries: BTreeMap::new(),
            roots: Vec::new(),
            expanded: Vec::new(),
            selected: Vec::new(),
            scroll_y: 0.0,
            sort_col: 0,
            sort_asc: true,
            last_action: String::new(),
            dirty: false,
            hover: None,
            drag_offset: None,
            close_rect: (0, 0, 0, 0),
            max_rect: (0, 0, 0, 0),
            min_rect: (0, 0, 0, 0),
            maximized: false,
            title_text: base_title.clone(),
            base_title,
            offset: Vec2::ZERO,
            admin_checked: false,
            admin_enabled: true,
            admin_tip: format!(
                "Install / Update as system app into the ADMIN module.\n\
                 Needs the password; {} wrong tries disable the tick for this \
                 session and the operation then runs as the USER module.",
                ADMIN_PASSWORD_ATTEMPTS
            ),
            pending: None,
            pending_asked: false,
            install_paths: Vec::new(),
            install_cont: None,
            uninstall_mode: None,
            log_children: Vec::new(),
            info_child: None,
            pkg_child: None,
            perm_child: None,
            perm_pkg: String::new(),
            perm_queue: Vec::new(),
            perm_profiles: BTreeMap::new(),
            viewer_child: None,
            viewer_target: None,
            nested_child: None,
            nested_target: None,
            nested_fallback: None,
            script_child: None,
            script_target: None,
            menu: None,
            close_cleanup: false,
            open: true,
        };
        w.update_control_rects();
        w.push_snapshot();
        w.reload();
        w
    }

    // ------------------------------------------------------------ chrome

    fn update_control_rects(&mut self) {
        let size = self.ctl_size;
        let gap = 6;
        let margin = 12;
        let y = (self.hdr_h - size) / 2;
        let x_close = self.w - margin - size;
        let x_max = x_close - gap - size;
        let x_min = x_max - gap - size;
        self.close_rect = (x_close, y, size);
        self.max_rect = (x_max, y, size);
        self.min_rect = (x_min, y, size);
    }

    fn hit_control(&self, p: Pos2) -> Option<&'static str> {
        if gui_contains(self.close_rect, p.x, p.y) {
            return Some("close");
        }
        if gui_contains(self.max_rect, p.x, p.y) {
            return Some("max");
        }
        if gui_contains(self.min_rect, p.x, p.y) {
            return Some("min");
        }
        None
    }

    // ------------------------------------------------------------ helpers

    fn info(text: &str) {
        msg_info("IMG Manager", text);
    }

    fn err(text: &str) {
        msg_warning("IMG Manager", text);
    }

    fn valid_name(name: &str) -> bool {
        if name.is_empty() || name == "." || name == ".." {
            return false;
        }
        !name.contains('/') && !name.contains('\\') && !name.contains('\0')
    }

    fn selected(&self) -> Vec<String> {
        self.selected.clone()
    }

    /// Py _single_selection -> (name, mode, is_dir)
    fn single_selection(&self) -> Option<(String, u32, bool)> {
        let names = self.selected();
        if names.len() != 1 {
            return None;
        }
        let name = names[0].clone();
        let (mode, _size) = self.entries.get(&name).cloned().unwrap_or((0, 0));
        Some((name, mode, (mode & 0o170000) == 0o040000))
    }

    /// Folder the next Add/New Folder operation lands in (Py _dest_for_add).
    fn dest_for_add(&self) -> String {
        match self.single_selection() {
            None => String::new(),
            Some((name, _mode, true)) => name,
            Some((name, _mode, false)) => name
                .rsplit_once('/')
                .map(|(p, _)| p.to_string())
                .unwrap_or_default(),
        }
    }

    /// Backups of the LIVE image, named <file>.img.bak-YYYYMMDD-HHMMSS.
    fn backup_files(&self) -> Vec<String> {
        let folder = Path::new(&self.real_path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_string());
        let prefix = format!("{}.bak-", file_name_of(&self.real_path));
        let mut out: Vec<String> = Vec::new();
        if let Ok(rd) = fs::read_dir(&folder) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with(&prefix) {
                    out.push(n);
                }
            }
        }
        out.sort();
        out
    }

    fn backup_dir(&self) -> String {
        Path::new(&self.real_path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".".to_string())
    }

    fn status_text(&self) -> String {
        let mut text = format!(
            "{} entries \u{b7} {} selected",
            self.entries.len(),
            self.selected.len()
        );
        text += if self.dirty {
            "  \u{b7}  staged (not applied)"
        } else {
            "  \u{b7}  in sync"
        };
        if !self.last_action.is_empty() {
            text += &format!("  \u{b7}  {}", self.last_action);
        }
        text
    }

    fn refresh_title(&mut self) {
        self.title_text = format!(
            "{}{}",
            if self.dirty { "*" } else { "" },
            self.base_title
        );
    }

    // ------------------------------------------------- staging + history

    /// hashlib.sha256 over a whole file (Py _file_hash streams it).
    fn update_dirty(&mut self) {
        self.dirty = file_hash(&self.path) != self.real_hash;
    }

    /// Record the current staged image so Undo can come back to it.
    fn push_snapshot(&mut self) {
        if self.hpos < self.hist.len() as i32 - 1 {
            let keep = self.hpos as usize + 1;
            for stale in self.hist.iter().skip(keep) {
                let _ = fs::remove_file(stale);
            }
            self.hist.truncate(keep);
        }
        while self.hist.len() >= IMG_MAX_HISTORY {
            match self.hist.first().cloned() {
                Some(p) => {
                    let _ = fs::remove_file(p);
                    self.hist.remove(0);
                    self.hpos -= 1;
                }
                None => break,
            }
        }
        self.hist_seq += 1;
        let snap = format!("{}\\{:05}.img", self.hist_dir, self.hist_seq);
        if fs::copy(&self.path, &snap).is_err() {
            return;
        }
        self.hist.push(snap);
        self.hpos = self.hist.len() as i32 - 1;
        self.after_history_change();
    }

    fn after_history_change(&mut self) {
        self.update_dirty();
        self.refresh_title();
    }

    fn load_snapshot(&mut self, snap: &str) {
        if fs::copy(snap, &self.path).is_err() {
            return;
        }
        self.mgr = InitrdManager {
            path: self.path.clone(),
        };
        self.reload();
        self.after_history_change();
    }

    fn undo(&mut self) {
        if self.hpos <= 0 {
            return;
        }
        self.hpos -= 1;
        let snap = self.hist[self.hpos as usize].clone();
        self.load_snapshot(&snap);
        self.last_action = format!("undo ({}/{})", self.hpos + 1, self.hist.len());
    }

    fn redo(&mut self) {
        if self.hpos >= self.hist.len() as i32 - 1 {
            return;
        }
        self.hpos += 1;
        let snap = self.hist[self.hpos as usize].clone();
        self.load_snapshot(&snap);
        self.last_action = format!("redo ({}/{})", self.hpos + 1, self.hist.len());
    }

    fn reset_history(&mut self) {
        for p in self.hist.drain(..) {
            let _ = fs::remove_file(p);
        }
        self.hpos = -1;
        self.push_snapshot();
    }

    /// Run a mutating operation on the staged image, then remember it.
    fn commit_op<F>(&mut self, description: String, f: F) -> bool
    where
        F: FnOnce() -> Result<(), String>,
    {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let res = match res {
            Ok(r) => r,
            Err(exc) => Err(panic_message(&exc)),
        };
        if let Err(exc) = res {
            Self::err(&format!("{} failed:\n{}", description, exc));
            self.reload();
            return false;
        }
        self.push_snapshot();
        self.last_action = description;
        self.reload();
        true
    }

    // ------------------------------------------------------------ tree

    /// Py _reload: list the cpio, synthesise implied folders, rebuild rows.
    fn reload(&mut self) {
        // Py: raw = self._mgr.list_tree() inside try (any exception ->
        // "cannot read image: ..."), so guard the cpio walk too.
        if let Err(exc) = fs::File::open(&self.path) {
            self.entries.clear();
            self.roots.clear();
            self.expanded.clear();
            self.selected.clear();
            self.last_action = format!("cannot read image: {}", exc);
            self.refresh_title();
            return;
        }
        let raw = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            CpioUtils::list_entries(&self.path)
        })) {
            Ok(raw) => raw,
            Err(exc) => {
                self.entries.clear();
                self.roots.clear();
                self.expanded.clear();
                self.selected.clear();
                self.last_action = format!("cannot read image: {}", panic_message(&exc));
                self.refresh_title();
                return;
            }
        };
        let mut entries: BTreeMap<String, (u32, usize)> = BTreeMap::new();
        for (name, mode, size) in raw {
            let bare = name.trim_matches('/').to_string();
            if bare.is_empty() || bare == "TRAILER!!!" {
                continue;
            }
            entries.insert(bare, (mode, size));
        }
        self.entries = entries;

        let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for bare in self.entries.keys() {
            let parent = bare
                .rsplit_once('/')
                .map(|(p, _)| p.to_string())
                .unwrap_or_default();
            children.entry(parent).or_default().push(bare.clone());
        }

        // a folder can be implied only by its children; synthesise a node
        let snapshot: Vec<String> = self.entries.keys().cloned().collect();
        let mut virtuals: BTreeSet<String> = BTreeSet::new();
        for bare in snapshot {
            let parts: Vec<&str> = bare.split('/').collect();
            for i in 1..parts.len() {
                let parent = parts[..i].join("/");
                if !self.entries.contains_key(&parent) {
                    self.entries.insert(parent.clone(), (0o040755, 0));
                    virtuals.insert(parent.clone());
                    let gp = parent
                        .rsplit_once('/')
                        .map(|(p, _)| p.to_string())
                        .unwrap_or_default();
                    children.entry(gp).or_default().push(parent.clone());
                }
            }
        }

        self.roots = Self::build_nodes("", &children, &virtuals, &self.entries);
        // setSortingEnabled(True) re-sorts the top level by column 0
        self.sort_roots();
        // QTreeWidget: top-level items expanded after every fill
        self.expanded = self
            .roots
            .iter()
            .filter(|n| (n.mode & 0o170000) == 0o040000)
            .map(|n| n.full.clone())
            .collect();
        // Py _reload ends with _update_status()
        self.refresh_title();
    }

    /// Py _add_children: dirs first, then name (case-insensitive).
    fn build_nodes(
        parent: &str,
        children: &BTreeMap<String, Vec<String>>,
        virtuals: &BTreeSet<String>,
        entries: &BTreeMap<String, (u32, usize)>,
    ) -> Vec<ImgNode> {
        let empty: Vec<String> = Vec::new();
        let list = children.get(parent).unwrap_or(&empty);
        let mut list = list.clone();
        list.sort_by(|a, b| {
            let ka = Self::sort_key(a, entries);
            let kb = Self::sort_key(b, entries);
            ka.cmp(&kb)
        });
        let mut nodes = Vec::new();
        for full in list {
            let (mode, size) = entries.get(&full).cloned().unwrap_or((0, 0));
            let is_dir = (mode & 0o170000) == 0o040000;
            let name = full.rsplit_once('/').map(|(_, b)| b.to_string()).unwrap_or_else(|| full.clone());
            let node = ImgNode {
                full: full.clone(),
                name,
                mode,
                size,
                virt: virtuals.contains(&full),
                children: if is_dir {
                    Self::build_nodes(&full, children, virtuals, entries)
                } else {
                    Vec::new()
                },
            };
            nodes.push(node);
        }
        nodes
    }

    fn sort_key(name: &str, entries: &BTreeMap<String, (u32, usize)>) -> (u8, String) {
        let mode = entries.get(name).map(|(m, _)| *m).unwrap_or(0);
        let dir = if (mode & 0o170000) == 0o040000 { 0 } else { 1 };
        let base = name.rsplit_once('/').map(|(_, b)| b).unwrap_or(name);
        (dir, base.to_lowercase())
    }

    /// The active header sort over one level of nodes (default: top level,
    /// Name ascending, case-sensitive - setSortingEnabled(True)).
    fn sort_nodes(nodes: &mut Vec<ImgNode>, col: i32, asc: bool) {
        nodes.sort_by(|a, b| {
            let ord = match col {
                1 => a.size.cmp(&b.size),
                2 => kind_label(a.mode).cmp(&kind_label(b.mode)),
                3 => mode_label(a.mode).cmp(&mode_label(b.mode)),
                4 => a.full.cmp(&b.full),
                _ => a.name.cmp(&b.name),
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
    }

    fn sort_roots(&mut self) {
        let col = self.sort_col;
        let asc = self.sort_asc;
        Self::sort_nodes(&mut self.roots, col, asc);
    }

    fn selected_for_extract(&self) -> Option<Vec<String>> {
        let names = self.selected();
        if names.is_empty() {
            None
        } else {
            Some(names)
        }
    }

    // ------------------------------------------------------- Py _info/_err

    fn _info(&self, text: &str) {
        Self::info(text);
    }

    fn _err(&self, text: &str) {
        Self::err(text);
    }
}

/// hashlib.sha256 over a whole file (Py _file_hash; OSError -> None).
fn file_hash(path: &str) -> Option<String> {
    match fs::read(path) {
        Ok(data) => Some(sha256_hex(&data)),
        Err(_) => None,
    }
}

/// f"{mode & 0o7777:04o}" (Py ImgManagerWindow._mode_label)
fn mode_label(mode: u32) -> String {
    format!("{:04o}", mode & 0o7777)
}

/// f"{n:,}" - thousands separators in the Info text (Py uses str.count etc).
fn commas(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    let bytes = s.as_bytes();
    for (i, c) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*c as char);
    }
    out
}

/// json.dumps(v) for display in the Info text: strings render raw (Py's
/// f-string prints the str, not repr), bools as True/False, ints as ints.
fn json_display(v: &Json) -> String {
    match v {
        Json::Str(s) => s.clone(),
        Json::Bool(true) => "True".to_string(),
        Json::Bool(false) => "False".to_string(),
        Json::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                json_dump(v, 0)
            }
        }
        other => json_dump(other, 0),
    }
}

impl ImgManagerWindow {
    // ------------------------------------------------------- gates/flows

    /// Switch to a new pending question (Py: the next synchronous call
    /// this window blocks on) and forget any earlier ask.
    fn goto(&mut self, p: Pending) {
        self.pending = Some(p);
        self.pending_asked = false;
    }

    /// The current pending has been answered (or cancelled) - drop it.
    fn clear_pending(&mut self) {
        self.pending = None;
        self.pending_asked = false;
    }

    /// Py _confirm_live(what): the rest of the CLI action runs when the
    /// user says Yes to the "unapplied staged edits" warning (always when
    /// nothing is staged).
    fn confirm_live(&mut self, what: &str, cont: Cont) {
        self.goto(Pending::Live {
            what: what.to_string(),
            cont,
        });
    }

    /// Py: the LogDialog body each _cli_* opens once its checks passed.
    fn run_cont(&mut self, cont: Cont) {
        match cont {
            Cont::InstallApp { force, mode } => {
                // gate + confirm_live passed -> pick the APK files
                self.goto(Pending::InstallPick { force, mode });
            }
            Cont::UninstallApp { mode, label, pkgs } => {
                let title = format!(
                    "Uninstall system app \u{2014} {} ({} module)",
                    label, mode
                );
                let mut dlg = LogDialog::new(&title);
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_printing(move || {
                    twrp.uninstall_boltware(&pkgs, &real, &mode);
                });
                self.log_children.push((dlg, true));
            }
            Cont::Enable => {
                let mut dlg = LogDialog::new("Enable TWRP recovery");
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_enable(log, window, &real);
                });
                self.log_children.push((dlg, true));
            }
            Cont::Disable => {
                let mut dlg = LogDialog::new("Disable TWRP recovery");
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_disable(log, window, &real);
                });
                self.log_children.push((dlg, true));
            }
            Cont::InstallHook { force } => {
                let title = if force {
                    "Repair Magisk hook"
                } else {
                    "Install Magisk hook"
                };
                let mut dlg = LogDialog::new(title);
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_install_magisk_hook(log, window, &real, force);
                });
                self.log_children.push((dlg, true));
            }
            Cont::InstallTwrp { force } => {
                let title = if force {
                    "Repair TWRP recovery"
                } else {
                    "Install TWRP recovery"
                };
                let mut dlg = LogDialog::new(title);
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_install_twrp(log, window, &real, force);
                });
                self.log_children.push((dlg, true));
            }
            Cont::UninstallTwrp => {
                let mut dlg = LogDialog::new("Uninstall TWRP recovery");
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_uninstall_twrp(log, window, &real);
                });
                self.log_children.push((dlg, true));
            }
            Cont::UninstallHook => {
                let mut dlg = LogDialog::new("Uninstall Magisk hook");
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_uninstall_magisk_hook(log, window, &real);
                });
                self.log_children.push((dlg, true));
            }
            Cont::CleanupUninstall => {
                let mut dlg = LogDialog::new("Uninstall temp cleanup");
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_cleanup_uninstall(log, window, &real);
                });
                self.log_children.push((dlg, true));
            }
        }
    }

    /// Py _admin_gate: "admin" (tick + right password), "user" (tick off, or
    /// ADMIN_PASSWORD_ATTEMPTS misses disabled the tick) / cancelled = nothing.
    fn start_gated(&mut self, op: Cont) {
        if !self.admin_checked {
            self.after_gate("user", op);
            return;
        }
        let env = std::env::var("WSA_ADMIN_PASSWORD").unwrap_or_default();
        if !env.is_empty() && sha256_hex(env.as_bytes()) == ADMIN_PASSWORD_SHA256 {
            self.last_action = "admin password accepted (WSA_ADMIN_PASSWORD)".into();
            self.after_gate("admin", op);
            return;
        }
        self.goto(Pending::AdminAsk { attempt: 1, op });
    }

    /// The gate passed (or the tick was off): continue the gated operation.
    fn after_gate(&mut self, mode: &str, op: Cont) {
        match op {
            Cont::InstallApp { force, .. } => {
                let what = if force {
                    "update system apps"
                } else {
                    "install system apps"
                };
                self.confirm_live(
                    what,
                    Cont::InstallApp {
                        force,
                        mode: mode.to_string(),
                    },
                );
            }
            Cont::UninstallApp { .. } => {
                // Py: packages = self._twrp.list_lsp_packages(...); except -> []
                self.uninstall_mode = Some(mode.to_string());
                let real = self.real_path.clone();
                let m = mode.to_string();
                let packages = match std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| {
                        WSATWRP::new().list_lsp_packages(&real, &m)
                    }),
                ) {
                    Ok(v) => v,
                    Err(_) => Vec::new(),
                };
                self.pkg_child = Some(PackageSelectDialog::new(
                    &format!("Uninstall system app ({} module)", mode),
                    &packages,
                ));
            }
            _ => {}
        }
    }

    // ------------------------------------------------- profiles/info text

    fn default_profile() -> PermManagerResult {
        let mut privapp: Vec<String> = PRIVILEGED_PERMS.iter().map(|s| s.to_string()).collect();
        privapp.sort();
        let mut runtime: Vec<String> = Vec::new();
        let mut fixed: Vec<String> = Vec::new();
        for p in DANGEROUS_PERMS.iter() {
            runtime.push(p.to_string());
        }
        for p in SPECIAL_PERMS.iter() {
            runtime.push(p.to_string());
            fixed.push(p.to_string());
        }
        PermManagerResult {
            hide_uninstall: true,
            hide_disable: true,
            privapp_perms: privapp,
            runtime_perms: runtime,
            fixed_runtime_perms: fixed,
        }
    }

    /// Py _collect_profiles: one PermissionManagerWindow per APK, in order.
    fn open_next_profile(&mut self) {
        if self.perm_queue.is_empty() {
            // every APK answered -> start the install/update flow
            let profiles = std::mem::take(&mut self.perm_profiles);
            let paths = std::mem::take(&mut self.install_paths);
            if let Some(Cont::InstallApp { force, mode }) = self.install_cont.take() {
                let label = if force {
                    "Update system app"
                } else {
                    "Install system app"
                };
                let mut dlg = LogDialog::new(&format!("{} ({} module)", label, mode));
                let real = self.real_path.clone();
                let twrp = WSATWRP::new();
                dlg.run_flow(move |log, window| {
                    twrp.flow_install_system_app(
                        log, window, &paths, &real, &profiles, force, &mode,
                    );
                });
                self.log_children.push((dlg, true));
            }
            return;
        }
        let (pkg, label) = self.perm_queue.remove(0);
        self.perm_pkg = pkg.clone();
        self.perm_child = Some(PermissionManagerWindow::new(&pkg, &label));
    }

    /// Py _after_live_change: a CLI run may have rewritten the live image
    /// behind our back; offer a reload (the confirm lives in resolve_pending).
    fn after_live_change(&mut self) {
        let new_hash = match file_hash(&self.real_path) {
            Some(h) if Some(&h) != self.real_hash.as_ref() => h,
            _ => return,
        };
        self.goto(Pending::ReloadConfirm { new_hash });
    }

    /// Py _build_info_text: full report for the live image: file facts, cpio
    /// census, recovery state, hook state, module images and WSA detection.
    fn build_info_text(&self) -> String {
        let path = &self.real_path;
        let mut lines: Vec<String> = Vec::new();

        lines.push(format!("File: {}", path));
        match fs::metadata(path) {
            Ok(md) => {
                let size = md.len();
                lines.push(format!(
                    "Size: {} bytes ({})",
                    commas(size as usize),
                    fmt_size(size)
                ));
                match file_mtime_stamp(path) {
                    Ok(stamp) => lines.push(format!("Modified: {}", stamp)),
                    Err(exc) => lines.push(format!("Stat failed: {}", exc)),
                }
            }
            Err(exc) => lines.push(format!("Stat failed: {}", exc)),
        }
        lines.push(format!(
            "SHA-256: {}",
            file_hash(path).unwrap_or_else(|| "unavailable".to_string())
        ));
        lines.push(format!(
            "Staged copy: {}",
            if self.dirty {
                "differs (not applied)"
            } else {
                "in sync"
            }
        ));
        let backups = self.backup_files();
        lines.push(format!(
            "Backups: {}{}",
            backups.len(),
            match backups.last() {
                Some(last) => format!(" (latest {})", last),
                None => String::new(),
            }
        ));
        lines.push(String::new());

        // Py: rows = CpioUtils.list_entries(path) inside try
        let rows = match fs::File::open(path) {
            Ok(_) => CpioUtils::list_entries(path),
            Err(exc) => {
                lines.push(format!("Format: not a readable cpio image ({})", exc));
                return lines.join("\n");
            }
        };
        let (mut n_dirs, mut n_files, mut n_links, mut unpacked) =
            (0usize, 0usize, 0usize, 0usize);
        for (_name, mode, size) in &rows {
            let kind = mode & 0o170000;
            if kind == 0o040000 {
                n_dirs += 1;
            } else if kind == 0o120000 {
                n_links += 1;
            } else {
                n_files += 1;
                unpacked += size;
            }
        }
        lines.push("Format: cpio (newc)".into());
        lines.push(format!(
            "Entries: {} ({} folders \u{b7} {} files \u{b7} {} symlinks)",
            commas(rows.len()),
            commas(n_dirs),
            commas(n_files),
            commas(n_links)
        ));
        lines.push(format!(
            "Unpacked size: {} bytes ({})",
            commas(unpacked),
            fmt_size(unpacked as u64)
        ));
        lines.push(String::new());

        let initrd = InitrdManager {
            path: path.clone(),
        };
        if initrd.is_stock() {
            lines.push("Recovery system: STOCK (no TWRP)".into());
        } else {
            lines.push("Recovery system: PRESENT".into());
            match initrd.read_info() {
                Some(info) => {
                    for key in [
                        "twrp_support",
                        "gapp_support",
                        "root_support",
                        "root_method",
                        "amazon_support",
                        "recovery_flag",
                        "build_version",
                        "wsa_version",
                    ] {
                        if let Some(v) = info.get(key) {
                            lines.push(format!("  {}: {}", key, json_display(v)));
                        }
                    }
                    let missing = initrd.twrp_missing();
                    lines.push(format!(
                        "  missing TWRP files: {}",
                        if missing.is_empty() {
                            "none".to_string()
                        } else {
                            missing.join(", ")
                        }
                    ));
                    let note = info
                        .get("note")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !note.is_empty() {
                        lines.push(format!("  note: {}", note));
                    }
                }
                None => lines.push("  (no info.json)".into()),
            }
        }
        lines.push(String::new());

        if CpioUtils::has_file(path, POSTFSDATA_ARCNAME) {
            let issues = initrd.hook_issues();
            if issues.is_empty() {
                lines.push("Magisk hook: installed, OK".into());
            } else {
                lines.push(format!(
                    "Magisk hook: installed, {} problem(s)",
                    issues.len()
                ));
                for issue in &issues {
                    lines.push(format!("  - {}", issue));
                }
            }
        } else {
            lines.push("Magisk hook: not installed".into());
        }
        lines.push(String::new());

        lines.push(
            "Module images (spec of the stock image \u{2014} extract to see the \
             live copy):"
                .into(),
        );
        for spec in [admin_spec(), user_spec()] {
            let arc = format!("overlay.d/sbin/{}", spec.image);
            let present = CpioUtils::has_file(path, &arc);
            lines.push(format!(
                "  {}: {} \u{2014} {}",
                spec.label,
                spec.image,
                if present { "present" } else { "not present" }
            ));
            if present {
                lines.push(format!(
                    "    id={}  name={}",
                    spec.mod_id, spec.mod_name
                ));
            }
        }
        lines.push(String::new());

        let wsa = WSADetector::find_path();
        lines.push(format!(
            "WSA: {}",
            wsa.clone().unwrap_or_else(|| "not detected".into())
        ));
        if let Some(wsa) = wsa {
            lines.push(format!("WSA running: {}", WSADetector::is_running()));
            let wsa_initrd = WSADetector::initrd_path(&wsa);
            let same = norm_path(&wsa_initrd) == norm_path(path);
            lines.push(format!(
                "WSA initrd: {}{}",
                wsa_initrd,
                if same { "  (this file)" } else { "" }
            ));
        }
        lines.join("\n")
    }
}



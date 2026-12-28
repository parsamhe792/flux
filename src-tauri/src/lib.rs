// Flux native side.
//
// Responsibilities (kept deliberately small for the MVP spike):
//   1. Launch aria2c as a bundled sidecar, falling back to `aria2c` on PATH
//      for development.
//   2. Bind its JSON-RPC interface to 127.0.0.1 only, on a free port, with a
//      fresh random secret per launch.
//   3. Persist aria2's session in the app-data directory so unfinished
//      downloads survive the app being closed and reopened — but restored
//      downloads come up PAUSED and only continue when the user presses
//      Resume (no auto-resume on reopen).
//   4. Hand the RPC URL + secret to the frontend via one Tauri command.
//   5. System tray icon: closing the window while downloads are active asks
//      (via a frontend modal) whether to minimize to tray (downloads keep
//      running) or quit completely (downloads stop, session is saved).
//   6. Windows toast when a download completes while the main window is
//      hidden in the tray, minimized, or simply not focused. Detection runs
//      natively (polling aria2) so it works even if the hidden WebView's
//      timers are throttled; clicking the toast restores the window.
//   7. Shut aria2 down cleanly (RPC shutdown, then kill) on every quit path.
//   8. Persist the global download speed limit in settings.json (app-data)
//      and pass it to aria2 at launch; the UI retunes it live over RPC.
//
// Windows sidecar placement:
//   Put the official aria2 Windows binary at
//       src-tauri/binaries/aria2c-x86_64-pc-windows-msvc.exe
//   `bundle.externalBin: ["binaries/aria2c"]` in tauri.conf.json makes Tauri
//   bundle it next to Flux.exe, and `shell().sidecar("aria2c")` below finds
//   it at runtime. The binary itself is NOT committed to the repo.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, RunEvent, State, WindowEvent};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_shell::process::{CommandChild, CommandEvent};
use tauri_plugin_shell::ShellExt;

/// Must match `identifier` in tauri.conf.json: the notification plugin sends
/// Windows toasts under this AppUserModelID.
const APP_ID: &str = "ir.parsamhe.flux";

/// Localhost-only HTTP bridge port used by the Flux browser extension
/// (Chrome / Edge / Brave) to hand off downloads directly to aria2.
const EXTENSION_BRIDGE_PORT: u16 = 46890;

/// Fixed Chrome/Edge/Brave extension ID derived from the public key in
/// `extension/manifest.json`, used for Native Messaging auto-wake.
const EXTENSION_ID: &str = "diamedljlpciigngmdlddkkbohecmegi";

#[cfg(windows)]
mod win_reg {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            h_key: isize,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut isize,
        ) -> i32;
        fn RegCreateKeyExW(
            h_key: isize,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *const u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *const std::ffi::c_void,
            phk_result: *mut isize,
            lpdw_disposition: *mut u32,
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
        fn RegCloseKey(h_key: isize) -> i32;
    }

    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;
    const REG_DWORD: u32 = 4;

    pub fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn set_hkcu_sz(subkey: &str, name: &str, data: &str) -> bool {
        let sk = to_wide(subkey);
        let mut hkey: isize = 0;
        let st = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                sk.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if st != 0 || hkey == 0 {
            return false;
        }
        let n_wide = if name.is_empty() {
            None
        } else {
            Some(to_wide(name))
        };
        let d_wide = to_wide(data);
        let ok = unsafe {
            let res = RegSetValueExW(
                hkey,
                n_wide.as_ref().map_or(std::ptr::null(), |v| v.as_ptr()),
                0,
                REG_SZ,
                d_wide.as_ptr() as *const u8,
                (d_wide.len() * 2) as u32,
            );
            let _ = RegCloseKey(hkey);
            res == 0
        };
        ok
    }

    pub fn delete_hkcu_value(subkey: &str, name: &str) -> bool {
        let sk = to_wide(subkey);
        let mut hkey: isize = 0;
        let st = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, sk.as_ptr(), 0, KEY_SET_VALUE, &mut hkey)
        };
        if st != 0 || hkey == 0 {
            return true;
        }
        let n_wide = to_wide(name);
        let ok = unsafe {
            let res = RegDeleteValueW(hkey, n_wide.as_ptr());
            let _ = RegCloseKey(hkey);
            res == 0 || res == 2 // ERROR_FILE_NOT_FOUND
        };
        ok
    }

    pub fn read_hkcu_dword(subkey: &str, name: &str) -> Option<u32> {
        let sk = to_wide(subkey);
        let mut hkey: isize = 0;
        let st = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, sk.as_ptr(), 0, KEY_QUERY_VALUE, &mut hkey)
        };
        if st != 0 || hkey == 0 {
            return None;
        }
        let n_wide = to_wide(name);
        let mut val: u32 = 0;
        let mut val_type: u32 = 0;
        let mut size: u32 = 4;
        let res = unsafe {
            let r = RegQueryValueExW(
                hkey,
                n_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                (&mut val as *mut u32) as *mut u8,
                &mut size,
            );
            let _ = RegCloseKey(hkey);
            r
        };
        if res == 0 && val_type == REG_DWORD {
            Some(val)
        } else {
            None
        }
    }

    pub fn read_hkcu_sz(subkey: &str, name: &str) -> Option<String> {
        let sk = to_wide(subkey);
        let mut hkey: isize = 0;
        let st = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, sk.as_ptr(), 0, KEY_QUERY_VALUE, &mut hkey)
        };
        if st != 0 || hkey == 0 {
            return None;
        }
        let n_wide = to_wide(name);
        let mut val_type: u32 = 0;
        let mut size: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                n_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if q1 != 0 || size == 0 || size > 16384 || (val_type != REG_SZ && val_type != 2) {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let mut byte_len = (buf.len() * 2) as u32;
        let q2 = unsafe {
            let r = RegQueryValueExW(
                hkey,
                n_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                buf.as_mut_ptr() as *mut u8,
                &mut byte_len,
            );
            let _ = RegCloseKey(hkey);
            r
        };
        if q2 != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Parse Windows `ProxyServer` value (either `host:port` or
/// `http=host:port;https=host:port;socks=...`) into an HTTP proxy URL for aria2.
fn parse_windows_proxy(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains('=') {
        let mut http_entry = None;
        let mut https_entry = None;
        for part in trimmed.split(';') {
            if let Some((proto, addr)) = part.split_once('=') {
                let p = proto.trim().to_ascii_lowercase();
                let a = addr.trim();
                if a.is_empty() {
                    continue;
                }
                if p == "https" {
                    https_entry = Some(a);
                } else if p == "http" {
                    http_entry = Some(a);
                }
            }
        }
        https_entry.or(http_entry)?
    } else {
        trimmed
    };
    let lower = candidate.to_ascii_lowercase();
    if lower.starts_with("socks") {
        return None;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Some(candidate.to_string())
    } else {
        Some(format!("http://{candidate}"))
    }
}

/// Read the active Windows System Proxy (set by v2rayN, Hiddify, Clash, etc.)
/// so aria2 automatically works when a VPN is connected.
#[cfg(windows)]
fn read_windows_system_proxy() -> Option<String> {
    const INET_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let enabled = win_reg::read_hkcu_dword(INET_KEY, "ProxyEnable").unwrap_or(0);
    if enabled == 0 {
        return None;
    }
    let server = win_reg::read_hkcu_sz(INET_KEY, "ProxyServer")?;
    parse_windows_proxy(&server)
}

#[cfg(not(windows))]
fn read_windows_system_proxy() -> Option<String> {
    None
}

struct Aria2State {
    child: Mutex<Option<CommandChild>>,
    port: u16,
    rpc_url: String,
    secret: String,
    /// Set when aria2 could not be started; the UI then shows demo mode.
    error: Option<String>,
    /// Guards against running the RPC shutdown twice (quit command +
    /// ExitRequested both fire on a full quit).
    shutdown_done: AtomicBool,
}

/// Window/tray coordination state, updated by the frontend & extension bridge.
struct AppState {
    /// True while at least one download is active or waiting. The frontend
    /// keeps this current so the close handler knows whether to ask.
    downloads_active: AtomicBool,
    /// True once a full quit is in progress, so the close handler lets the
    /// window close instead of intercepting it again.
    quitting: AtomicBool,
    /// True once the browser extension has talked to our localhost bridge in
    /// this session (powers the live "Extension connected ✓" indicator).
    extension_connected: AtomicBool,
}

#[derive(Serialize)]
struct ExtensionStatus {
    connected: bool,
    path: Option<String>,
}

#[derive(Serialize)]
struct RpcInfo {
    rpc_url: String,
    secret: String,
    error: Option<String>,
}

#[tauri::command]
fn get_aria2_rpc(state: State<'_, Aria2State>) -> RpcInfo {
    RpcInfo {
        rpc_url: state.rpc_url.clone(),
        secret: state.secret.clone(),
        error: state.error.clone(),
    }
}

/// Persisted user settings live in `settings.json` in the app-data
/// directory (next to the aria2 session), so they survive restarts and
/// replacing the portable folder.
const MAX_SPEED_LIMIT_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB/s sanity cap

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    #[serde(default)]
    speed_limit_bytes: u64,
    #[serde(default)]
    download_dir: Option<String>,
    #[serde(default = "default_true")]
    sort_by_category: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            speed_limit_bytes: 0,
            download_dir: None,
            sort_by_category: true,
        }
    }
}

fn settings_file(app: &tauri::AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from(".flux-data"))
        .join("settings.json")
}

fn read_settings(path: &PathBuf) -> Settings {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Settings::default();
    };
    let mut settings = serde_json::from_str::<Settings>(&content).unwrap_or_default();
    if settings.speed_limit_bytes > MAX_SPEED_LIMIT_BYTES {
        settings.speed_limit_bytes = 0;
    }
    settings
}

fn write_settings(path: &PathBuf, settings: &Settings) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let content = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &content).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(path, content).map_err(|e| e.to_string())
}

fn default_download_dir(app: &tauri::AppHandle) -> PathBuf {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from(".flux-data"));
    app.path()
        .download_dir()
        .unwrap_or_else(|_| app_data_dir.join("downloads"))
}

fn effective_download_dir(app: &tauri::AppHandle) -> PathBuf {
    let settings = read_settings(&settings_file(app));
    if let Some(custom) = settings.download_dir {
        let p = PathBuf::from(custom.trim());
        if !custom.trim().is_empty() && std::fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }
    let fallback = default_download_dir(app);
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// The saved global speed limit (bytes/sec, 0 = unlimited) for the UI.
#[tauri::command]
fn get_speed_limit(app: tauri::AppHandle) -> u64 {
    read_settings(&settings_file(&app)).speed_limit_bytes
}

/// Save the global speed limit. The frontend applies it to the running
/// engine immediately over RPC; on the next launch it is also passed to
/// aria2 as a startup argument, so restored downloads respect it as soon
/// as the user resumes them.
#[tauri::command]
fn set_speed_limit(limit_bytes: u64, app: tauri::AppHandle) -> Result<(), String> {
    if limit_bytes > MAX_SPEED_LIMIT_BYTES {
        return Err("Speed limit is too large.".into());
    }
    let path = settings_file(&app);
    let mut settings = read_settings(&path);
    settings.speed_limit_bytes = limit_bytes;
    write_settings(&path, &settings)
}

fn category_subfolder_for_name(raw: &str) -> Option<&'static str> {
    let no_query = raw.split(['?', '#']).next().unwrap_or(raw);
    let base = no_query.rsplit(['/', '\\']).next().unwrap_or(no_query);
    let ext = base.rsplit_once('.')?.1.trim().to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "wmv" | "flv" => Some("Video"),
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" => Some("Compressed"),
        "exe" | "msi" | "dmg" | "iso" | "apk" | "deb" | "rpm" | "bin" => Some("Programs"),
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" => Some("Music"),
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "epub" => {
            Some("Documents")
        }
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "ico" => Some("Images"),
        _ => None,
    }
}

fn target_dir_for_download(app: &tauri::AppHandle, filename_or_url: &str) -> PathBuf {
    let base = effective_download_dir(app);
    let settings = read_settings(&settings_file(app));
    if settings.sort_by_category {
        if let Some(sub) = category_subfolder_for_name(filename_or_url) {
            let sub_dir = base.join(sub);
            if std::fs::create_dir_all(&sub_dir).is_ok() {
                return sub_dir;
            }
        }
    }
    base
}

#[cfg(windows)]
fn normalize_win_path(p: &PathBuf) -> String {
    let s = p.to_string_lossy().replace('/', "\\").replace('"', "");
    if let Some(rest) = s.strip_prefix(r"\\") {
        let mut cleaned = String::from(r"\\");
        let mut prev_sep = false;
        for ch in rest.chars() {
            if ch == '\\' {
                if !prev_sep {
                    cleaned.push(ch);
                }
                prev_sep = true;
            } else {
                cleaned.push(ch);
                prev_sep = false;
            }
        }
        cleaned
    } else {
        let mut cleaned = String::with_capacity(s.len());
        let mut prev_sep = false;
        for ch in s.chars() {
            if ch == '\\' {
                if !prev_sep {
                    cleaned.push(ch);
                }
                prev_sep = true;
            } else {
                cleaned.push(ch);
                prev_sep = false;
            }
        }
        cleaned
    }
}

/// Persisted completed/failed download history lives in `history.json` in
/// app-data because aria2's `--save-session` only keeps incomplete downloads.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryItem {
    gid: String,
    status: String,
    file_name: String,
    file_path: String,
    uri: String,
    dir: String,
    total_length: u64,
    completed_length: u64,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    finished_at: u64,
}

const MAX_HISTORY_ITEMS: usize = 200;

fn history_file(app: &tauri::AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from(".flux-data"))
        .join("history.json")
}

fn read_history(path: &PathBuf) -> Vec<HistoryItem> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<HistoryItem>>(&content).unwrap_or_default()
}

fn write_history(path: &PathBuf, items: &[HistoryItem]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let content = serde_json::to_string_pretty(items).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &content).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(path, content).map_err(|e| e.to_string())
}

fn upsert_history_item(app: &tauri::AppHandle, item: HistoryItem) {
    let path = history_file(app);
    let mut list = read_history(&path);
    list.retain(|existing| {
        existing.gid != item.gid
            && (item.file_path.is_empty() || existing.file_path != item.file_path)
    });
    list.insert(0, item);
    list.truncate(MAX_HISTORY_ITEMS);
    let _ = write_history(&path, &list);
}

fn history_item_from_aria2(entry: &serde_json::Value) -> Option<HistoryItem> {
    let gid = entry.get("gid")?.as_str()?.to_string();
    let status = entry.get("status")?.as_str()?.to_string();
    if status != "complete" && status != "error" {
        return None;
    }
    let dir = entry
        .get("dir")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let file = entry
        .get("files")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());
    let file_path = file
        .and_then(|f| f.get("path"))
        .and_then(|p| p.as_str())
        .unwrap_or("")
        .to_string();
    let uri = file
        .and_then(|f| f.get("uris"))
        .and_then(|u| u.as_array())
        .and_then(|a| a.first())
        .and_then(|u| u.get("uri"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let file_name = if !file_path.is_empty() {
        file_path
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("download")
            .to_string()
    } else if !uri.is_empty() {
        uri.split(['?', '#'])
            .next()
            .unwrap_or(&uri)
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("download")
            .to_string()
    } else {
        "download".to_string()
    };
    let parse_u64 = |k: &str| -> u64 {
        entry
            .get(k)
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    };
    let error_message = entry
        .get("errorMessage")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let finished_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(HistoryItem {
        gid,
        status,
        file_name,
        file_path,
        uri,
        dir,
        total_length: parse_u64("totalLength"),
        completed_length: parse_u64("completedLength"),
        error_message,
        finished_at,
    })
}

#[tauri::command]
fn get_download_history(app: tauri::AppHandle) -> Vec<HistoryItem> {
    read_history(&history_file(&app))
}

#[tauri::command]
fn remove_history_item(gid: String, app: tauri::AppHandle) -> Result<(), String> {
    let path = history_file(&app);
    let mut list = read_history(&path);
    let before = list.len();
    list.retain(|it| it.gid != gid);
    if list.len() != before {
        write_history(&path, &list)?;
    }
    Ok(())
}

#[tauri::command]
fn get_sort_by_category(app: tauri::AppHandle) -> bool {
    read_settings(&settings_file(&app)).sort_by_category
}

#[tauri::command]
fn set_sort_by_category(enabled: bool, app: tauri::AppHandle) -> Result<bool, String> {
    let path = settings_file(&app);
    let mut settings = read_settings(&path);
    settings.sort_by_category = enabled;
    write_settings(&path, &settings)?;
    Ok(enabled)
}

#[tauri::command]
fn resolve_download_dir_for_url(url: String, app: tauri::AppHandle) -> String {
    target_dir_for_download(&app, &url)
        .to_string_lossy()
        .into_owned()
}

#[tauri::command]
fn get_download_dir(app: tauri::AppHandle) -> String {
    effective_download_dir(&app).to_string_lossy().into_owned()
}

#[tauri::command]
fn set_download_dir(dir: String, app: tauri::AppHandle) -> Result<String, String> {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return Err("Download folder path cannot be empty.".into());
    }
    let candidate = PathBuf::from(trimmed);
    std::fs::create_dir_all(&candidate)
        .map_err(|e| format!("Could not use that folder: {e}"))?;
    let path = settings_file(&app);
    let mut settings = read_settings(&path);
    let normalized = candidate.to_string_lossy().into_owned();
    settings.download_dir = Some(normalized.clone());
    write_settings(&path, &settings)?;
    Ok(normalized)
}

#[cfg(windows)]
fn open_windows_folder_picker(initial_dir: String) -> Result<Option<String>, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = concat!(
        "Add-Type -AssemblyName System.Windows.Forms; ",
        "$d = New-Object System.Windows.Forms.FolderBrowserDialog; ",
        "$d.Description = 'Choose download folder'; ",
        "$d.ShowNewFolderButton = $true; ",
        "if ($env:FLUX_INIT_DIR -and (Test-Path -LiteralPath $env:FLUX_INIT_DIR)) { $d.SelectedPath = $env:FLUX_INIT_DIR }; ",
        "if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { ",
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; ",
        "[Console]::Write($d.SelectedPath) }"
    );
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", script])
        .env("FLUX_INIT_DIR", initial_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not open folder picker: {e}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if selected.is_empty() {
        Ok(None)
    } else {
        Ok(Some(selected))
    }
}

#[cfg(not(windows))]
fn open_windows_folder_picker(_initial_dir: String) -> Result<Option<String>, String> {
    Ok(None)
}

#[tauri::command]
async fn pick_download_dir(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let initial = effective_download_dir(&app).to_string_lossy().into_owned();
    tauri::async_runtime::spawn_blocking(move || open_windows_folder_picker(initial))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_file(path: String) -> Result<(), String> {
    #[cfg(windows)]
    let normalized = normalize_win_path(&PathBuf::from(path.trim()));
    #[cfg(not(windows))]
    let normalized = path.trim().to_string();
    let target = PathBuf::from(&normalized);
    if !target.exists() {
        return Err("File no longer exists on disk.".into());
    }
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }
        let op = win_reg::to_wide("open");
        let file = win_reg::to_wide(&normalized);
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if res <= 32 {
            return Err(format!("Could not open file (Windows code {res})."));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        Err("Opening files is only supported on Windows.".into())
    }
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("http://") {
        return Err("Only HTTP/HTTPS links can be opened.".into());
    }
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }
        let op = win_reg::to_wide("open");
        let target = win_reg::to_wide(trimmed);
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if res <= 32 {
            return Err(format!("Could not open URL (Windows code {res})."));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = trimmed;
        Err("Opening URLs is only supported on Windows.".into())
    }
}

#[tauri::command]
fn get_launch_at_startup() -> bool {
    #[cfg(windows)]
    {
        win_reg::read_hkcu_sz(r"Software\Microsoft\Windows\CurrentVersion\Run", "Flux").is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[tauri::command]
fn set_launch_at_startup(enabled: bool) -> Result<bool, String> {
    #[cfg(windows)]
    {
        const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\" --minimized", exe.to_string_lossy());
            if !win_reg::set_hkcu_sz(RUN_KEY, "Flux", &cmd) {
                return Err("Could not enable launch at startup.".into());
            }
            Ok(true)
        } else {
            let _ = win_reg::delete_hkcu_value(RUN_KEY, "Flux");
            Ok(false)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(false)
    }
}

fn resolve_extension_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(res_dir) = app.path().resource_dir() {
        candidates.push(res_dir.join("extension"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("extension"));
        }
    }
    candidates.push(PathBuf::from("extension"));
    candidates.push(PathBuf::from("../extension"));

    for c in candidates {
        if c.join("manifest.json").exists() {
            return Some(c);
        }
    }
    None
}

#[tauri::command]
fn get_extension_status(app: tauri::AppHandle, state: State<'_, AppState>) -> ExtensionStatus {
    ExtensionStatus {
        connected: state.extension_connected.load(Ordering::SeqCst),
        path: resolve_extension_dir(&app).map(|p| p.to_string_lossy().into_owned()),
    }
}

/// Opens Windows Explorer with the bundled `extension` folder highlighted,
/// ready for 1-step Drag & Drop onto `chrome://extensions`.
#[tauri::command]
fn open_extension_folder(app: tauri::AppHandle) -> Result<(), String> {
    let Some(dir) = resolve_extension_dir(&app) else {
        return Err("Extension folder was not found next to Flux.".into());
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let win_path = normalize_win_path(&dir);
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{win_path}\""))
            .spawn()
            .map_err(|e| format!("Could not open Explorer: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        Err("Opening Explorer is only supported on Windows.".into())
    }
}

#[cfg(windows)]
fn compute_file_sha256(path: &PathBuf) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-FileHash -LiteralPath $env:FLUX_HASH_FILE -Algorithm SHA256).Hash",
        ])
        .env("FLUX_HASH_FILE", path.as_os_str())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let hex = String::from_utf8_lossy(&output.stdout).trim().to_ascii_lowercase();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn compute_file_sha256(_path: &PathBuf) -> Option<String> {
    None
}

/// Download a verified `Flux-Setup.exe` from the official GitHub Release using
/// Flux's own aria2 engine (so it respects VPN / Windows System Proxy and runs
/// in 8 streams), optionally verify its SHA256, then launch the installer and
/// cleanly exit Flux. Never interrupts active user downloads.
#[tauri::command]
async fn download_and_install_update(
    url: String,
    expected_sha256: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    const ALLOWED_PREFIX: &str = "https://github.com/parsamhe792/flux/releases/download/";
    let trimmed = url.trim().to_string();
    if !trimmed.starts_with(ALLOWED_PREFIX) || !trimmed.ends_with(".exe") {
        return Err("Update URL is not from the official Flux release.".into());
    }
    if has_active_downloads_now(&app) {
        return Err(
            "Please pause or finish active downloads before installing an update.".into(),
        );
    }

    let (port, secret) = {
        let Some(aria) = app.try_state::<Aria2State>() else {
            return Err("Download engine is not available.".into());
        };
        if aria.error.is_some() {
            return Err("Download engine is not running.".into());
        }
        (aria.port, aria.secret.clone())
    };

    let app_clone = app.clone();
    let installer_path = tauri::async_runtime::spawn_blocking(move || -> Result<PathBuf, String> {
        let update_dir = std::env::temp_dir().join("flux-update");
        std::fs::create_dir_all(&update_dir).map_err(|e| e.to_string())?;
        let dest = update_dir.join("Flux-Setup.exe");
        let _ = std::fs::remove_file(&dest);
        let _ = std::fs::remove_file(update_dir.join("Flux-Setup.exe.aria2"));

        let emit_progress = |pct: u32, stage: &str| {
            if let Some(w) = app_clone.get_webview_window("main") {
                let _ = w.emit(
                    "flux://update-progress",
                    serde_json::json!({ "percent": pct, "stage": stage }),
                );
            }
        };

        emit_progress(0, "Downloading update…");

        let opts = serde_json::json!({
            "dir": update_dir.to_string_lossy(),
            "out": "Flux-Setup.exe",
            "allow-overwrite": "true",
            "auto-file-renaming": "false",
            "split": "8",
            "max-connection-per-server": "8",
            "min-split-size": "1M",
            "pause": "false"
        });
        let Some(gid_val) = aria2_rpc(
            port,
            &secret,
            "aria2.addUri",
            serde_json::json!([[trimmed], opts]),
        ) else {
            return Err("Could not start update download.".into());
        };
        let gid = gid_val
            .as_str()
            .ok_or_else(|| "Invalid download GID.".to_string())?
            .to_string();

        // Poll aria2 until the installer finishes (timeout 5 min).
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            if Instant::now() >= deadline {
                let _ = aria2_rpc(port, &secret, "aria2.remove", serde_json::json!([&gid]));
                let _ = aria2_rpc(
                    port,
                    &secret,
                    "aria2.removeDownloadResult",
                    serde_json::json!([&gid]),
                );
                return Err("Update download timed out.".into());
            }
            std::thread::sleep(Duration::from_millis(350));
            let Some(st) = aria2_rpc(
                port,
                &secret,
                "aria2.tellStatus",
                serde_json::json!([
                    &gid,
                    ["status", "completedLength", "totalLength", "errorMessage"]
                ]),
            ) else {
                continue;
            };
            let status = st.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let completed: u64 = st
                .get("completedLength")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let total: u64 = st
                .get("totalLength")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if total > 0 {
                let pct = ((completed.saturating_mul(100)) / total).min(100) as u32;
                emit_progress(pct, "Downloading update…");
            }
            if status == "complete" {
                let _ = aria2_rpc(
                    port,
                    &secret,
                    "aria2.removeDownloadResult",
                    serde_json::json!([&gid]),
                );
                break;
            }
            if status == "error" || status == "removed" {
                let msg = st
                    .get("errorMessage")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Update download failed.");
                let _ = aria2_rpc(
                    port,
                    &secret,
                    "aria2.removeDownloadResult",
                    serde_json::json!([&gid]),
                );
                return Err(msg.to_string());
            }
        }

        // Basic sanity check: valid Windows PE executable > 500 KB.
        let meta = std::fs::metadata(&dest)
            .map_err(|_| "Downloaded installer is missing.".to_string())?;
        if meta.len() < 512 * 1024 {
            let _ = std::fs::remove_file(&dest);
            return Err("Downloaded update file is incomplete.".into());
        }
        let mut magic = [0u8; 2];
        if let Ok(mut f) = std::fs::File::open(&dest) {
            let _ = f.read_exact(&mut magic);
        }
        if &magic != b"MZ" {
            let _ = std::fs::remove_file(&dest);
            return Err("Downloaded file is not a valid Windows installer.".into());
        }

        if let Some(expected) = expected_sha256
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64)
        {
            emit_progress(100, "Verifying integrity…");
            let actual = compute_file_sha256(&dest)
                .ok_or_else(|| "Could not verify installer SHA256 checksum.".to_string())?;
            if actual != expected {
                let _ = std::fs::remove_file(&dest);
                return Err("Update checksum mismatch — aborted for safety.".into());
            }
        }

        emit_progress(100, "Launching installer…");
        Ok(dest)
    })
    .await
    .map_err(|e| e.to_string())??;

    // Launch the verified NSIS installer and cleanly quit Flux so files can be updated.
    open_file(installer_path.to_string_lossy().into_owned())?;
    quit_completely(&app);
    Ok(())
}

#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    #[cfg(windows)]
    let normalized = normalize_win_path(&PathBuf::from(path.trim()));
    #[cfg(not(windows))]
    let normalized = path.trim().to_string();
    let target = PathBuf::from(&normalized);
    if !target.exists() {
        // If the exact file was moved/renamed, try opening its parent folder.
        if let Some(parent) = target.parent() {
            if parent.exists() {
                #[cfg(windows)]
                {
                    let parent_win = normalize_win_path(&parent.to_path_buf());
                    std::process::Command::new("explorer.exe")
                        .arg(&parent_win)
                        .spawn()
                        .map_err(|e| format!("Could not open Explorer: {e}"))?;
                    return Ok(());
                }
            }
        }
        return Err("Folder or file no longer exists on disk.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("explorer.exe");
        if target.is_file() {
            // explorer.exe requires pure backslashes and NO space after /select,
            // otherwise it silently falls back to opening Desktop/Documents.
            cmd.raw_arg(format!("/select,\"{normalized}\""));
        } else {
            cmd.arg(&normalized);
        }
        cmd.spawn()
            .map_err(|e| format!("Could not open Explorer: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        Err("Opening folders is only supported on Windows.".into())
    }
}

/// Called by the frontend whenever the set of active/waiting downloads
/// changes, so the native close handler knows whether to ask first.
#[tauri::command]
fn set_downloads_active(active: bool, state: State<'_, AppState>) {
    state.downloads_active.store(active, Ordering::SeqCst);
}

/// Hide the main window to the system tray; aria2 keeps downloading.
#[tauri::command]
fn hide_to_tray(window: tauri::WebviewWindow) {
    let _ = window.hide();
}

/// Quit completely: stop aria2 (saving its session) and exit the app.
/// Used by the close modal, the tray menu, and a plain window close when
/// nothing is downloading.
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    quit_completely(&app);
}

/// Ask aria2 directly whether any download is active or waiting, falling back
/// to the frontend-reported flag if RPC is unavailable.
fn has_active_downloads_now(app: &tauri::AppHandle) -> bool {
    if let Some(aria) = app.try_state::<Aria2State>() {
        if aria.error.is_none() {
            if let Some(stat) = aria2_rpc(
                aria.port,
                &aria.secret,
                "aria2.getGlobalStat",
                serde_json::json!([]),
            ) {
                let active = stat
                    .get("numActive")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let waiting = stat
                    .get("numWaiting")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                return active > 0 || waiting > 0;
            }
        }
    }
    app.try_state::<AppState>()
        .map(|s| s.downloads_active.load(Ordering::SeqCst))
        .unwrap_or(false)
}

/// The red macOS traffic-light button. Runs the exact same close flow as
/// Alt+F4 / taskbar close (the CloseRequested handler below): while
/// downloads are active the frontend modal asks minimize-to-tray vs close
/// completely; otherwise the app quits cleanly right away.
#[tauri::command]
fn request_close(window: tauri::WebviewWindow) {
    let app = window.app_handle();
    let quitting = app
        .try_state::<AppState>()
        .map(|s| s.quitting.load(Ordering::SeqCst))
        .unwrap_or(false);
    if quitting {
        return;
    }
    if has_active_downloads_now(app) {
        let _ = window.show();
        let _ = window.set_focus();
        let _ = window.emit("flux://close-requested", ());
    } else {
        quit_completely(app);
    }
}

fn flush_stopped_to_history(app: &tauri::AppHandle, port: u16, secret: &str) {
    let Some(stopped) = aria2_rpc(
        port,
        secret,
        "aria2.tellStopped",
        serde_json::json!([
            -1,
            100,
            [
                "gid",
                "status",
                "totalLength",
                "completedLength",
                "dir",
                "errorMessage",
                "files"
            ]
        ]),
    ) else {
        return;
    };
    let Some(entries) = stopped.as_array() else {
        return;
    };
    for entry in entries.iter().rev() {
        if let Some(hist) = history_item_from_aria2(entry) {
            upsert_history_item(app, hist);
        }
    }
}

/// Quit instantaneously from the user's perspective: hide the window and tray
/// icon immediately (0ms), then flush completed history + aria2's session and
/// exit cleanly off the UI thread so nothing is ever lost on Close.
fn quit_completely(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        if state.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    if let Some(tray) = app.tray_by_id("flux-tray") {
        let _ = tray.set_visible(false);
    }
    let handle = app.clone();
    std::thread::spawn(move || {
        if let Some(state) = handle.try_state::<Aria2State>() {
            flush_stopped_to_history(&handle, state.port, &state.secret);
            shutdown_aria2(&state);
        }
        handle.exit(0);
    });
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        // Let the frontend refresh immediately; its 1s poll may have been
        // throttled while the window was hidden in the tray.
        let _ = window.emit("flux://window-shown", ());
    }
}

/// Ask the OS for a free localhost port. There is a tiny race between
/// releasing it here and aria2 binding it; acceptable for a local spike,
/// and the RPC secret still protects the endpoint if something else wins.
fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .unwrap_or(6800)
}

fn random_secret() -> String {
    let mut buf = [0u8; 24];
    if getrandom::getrandom(&mut buf).is_err() {
        // Extremely unlikely; fall back to pid + time so we never run
        // with an empty secret.
        let seed = format!(
            "{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        );
        for (i, b) in seed.bytes().enumerate() {
            buf[i % buf.len()] ^= b;
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn aria2_args(
    port: u16,
    secret: &str,
    session_file: &PathBuf,
    download_dir: &PathBuf,
    speed_limit_bytes: u64,
    system_proxy: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "--enable-rpc=true".into(),
        // RPC is localhost-only, never exposed to the LAN/internet.
        "--rpc-listen-all=false".into(),
        format!("--rpc-listen-port={port}"),
        format!("--rpc-secret={secret}"),
        // The WebView origin (http://tauri.localhost) is cross-origin to
        // 127.0.0.1, so aria2 must answer CORS preflights. The per-launch
        // secret is what actually authenticates requests.
        "--rpc-allow-origin-all=true".into(),
        // Session save/restore => unfinished downloads survive restarts.
        format!("--input-file={}", session_file.display()),
        format!("--save-session={}", session_file.display()),
        "--save-session-interval=10".into(),
        "--auto-save-interval=10".into(),
        format!("--dir={}", download_dir.display()),
        // Segmented downloading (the IDM-style part): 8 connections per
        // file by default. Servers without HTTP Range support simply fall
        // back to a single connection inside aria2.
        "--split=8".into(),
        "--max-connection-per-server=8".into(),
        "--min-split-size=1M".into(),
        "--continue=true".into(),
        // Avoid IPv6 stalls on TUN-mode VPNs that drop IPv6 packets.
        "--disable-ipv6=true".into(),
        // No auto-resume: downloads restored from the session file start
        // paused and only continue when the user presses Resume. New
        // downloads added from the UI pass pause=false explicitly in
        // addUri, so they still start immediately.
        "--pause=true".into(),
        // Saved global speed limit (bytes/sec, 0 = unlimited), applied from
        // engine start so resumed downloads respect it immediately. The UI
        // changes it live via aria2.changeGlobalOption.
        format!("--max-overall-download-limit={speed_limit_bytes}"),
        "--max-concurrent-downloads=3".into(),
        "--max-download-result=100".into(),
        "--file-allocation=none".into(),
        "--console-log-level=warn".into(),
        "--summary-interval=0".into(),
    ];
    if let Some(proxy) = system_proxy {
        args.push(format!("--all-proxy={proxy}"));
    }
    args
}

/// Force every download in a saved aria2 session to restore as paused.
///
/// The session file is a list of entries: a URI line followed by indented
/// `option=value` lines. aria2 saves manually-paused downloads with
/// `pause=true`, but downloads that were active when the app closed are
/// saved without it and would auto-resume on the next launch. Parsa wants
/// restored downloads to stay stopped until he presses Resume, so before
/// launching aria2 we rewrite each entry to carry `pause=true`. Combined
/// with the global `--pause=true` flag (and explicit `pause=false` on new
/// addUri calls), nothing downloads on reopen by itself.
fn pause_restored_session(session_file: &PathBuf) {
    let Ok(content) = std::fs::read_to_string(session_file) else {
        return;
    };
    if content.trim().is_empty() {
        return;
    }

    let mut out: Vec<String> = Vec::new();
    // Index in `out` where the current entry's option lines start, and
    // whether that entry already has a pause option.
    let mut entry_start: Option<usize> = None;
    let mut entry_has_pause = false;

    let finish_entry = |out: &mut Vec<String>, start: Option<usize>, has_pause: bool| {
        if let Some(start) = start {
            if !has_pause {
                out.insert(start, " pause=true".to_string());
            }
        }
    };

    for line in content.lines() {
        let is_option = line.starts_with(|c: char| c == ' ' || c == '\t');
        if line.trim_start().starts_with('#') {
            out.push(line.to_string());
        } else if !line.trim().is_empty() && !is_option {
            // New entry (URI line): close out the previous one first.
            finish_entry(&mut out, entry_start, entry_has_pause);
            out.push(line.to_string());
            entry_start = Some(out.len());
            entry_has_pause = false;
        } else if is_option && line.trim_start().starts_with("pause=") {
            entry_has_pause = true;
            out.push(" pause=true".to_string());
        } else {
            out.push(line.to_string());
        }
    }
    finish_entry(&mut out, entry_start, entry_has_pause);

    let payload = out.join("\n") + "\n";
    let tmp = session_file.with_extension("session.tmp");
    if std::fs::write(&tmp, &payload).is_ok() && std::fs::rename(&tmp, session_file).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(session_file, payload);
}

fn drain_events(mut rx: tauri::async_runtime::Receiver<CommandEvent>) {
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            if let CommandEvent::Stderr(line) = event {
                eprintln!("[aria2] {}", String::from_utf8_lossy(&line).trim_end());
            }
        }
    });
}

/// Prefer the bundled sidecar; fall back to `aria2c` on PATH for development.
fn start_aria2(app: &tauri::AppHandle, args: &[String]) -> Result<CommandChild, String> {
    let sidecar_result = app
        .shell()
        .sidecar("aria2c")
        .map_err(|e| e.to_string())
        .and_then(|cmd| cmd.args(args).spawn().map_err(|e| e.to_string()));

    match sidecar_result {
        Ok((rx, child)) => {
            drain_events(rx);
            Ok(child)
        }
        Err(sidecar_err) => {
            let (rx, child) = app
                .shell()
                .command("aria2c")
                .args(args)
                .spawn()
                .map_err(|e| {
                    format!(
                        "aria2 was not found. The bundled binary failed to start ({sidecar_err}) \
                         and aria2c is not on PATH either ({e}). Place \
                         aria2c-x86_64-pc-windows-msvc.exe in src-tauri/binaries."
                    )
                })?;
            drain_events(rx);
            Ok(child)
        }
    }
}

/// Ask aria2 to save its session and shut down cleanly over RPC, wait until
/// its RPC port closes (up to ~2.5s), then kill the process only if still alive.
fn shutdown_aria2(state: &Aria2State) {
    if state.shutdown_done.swap(true, Ordering::SeqCst) {
        return;
    }
    let has_child = state
        .child
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    if !has_child {
        return;
    }
    // Explicitly flush aria2.session before shutting down so newly added
    // downloads are never lost.
    let _ = aria2_rpc(state.port, &state.secret, "aria2.saveSession", serde_json::json!([]));
    let _ = aria2_rpc(state.port, &state.secret, "aria2.shutdown", serde_json::json!([]));

    // Poll until aria2 closes its RPC port (exited cleanly) or timeout.
    if let Ok(addr) = format!("127.0.0.1:{}", state.port).parse() {
        let deadline = Instant::now() + Duration::from_millis(2000);
        while Instant::now() < deadline {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(40)).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    if let Ok(mut guard) = state.child.lock() {
        if let Some(child) = guard.take() {
            let _ = child.kill();
        }
    }
}

/// Ensure only one instance of Flux runs at a time on Windows so a second
/// launch never spawns a duplicate aria2c or corrupts aria2.session. If an
/// instance is already running (even hidden in the tray), bring its window
/// to the front and return false.
#[cfg(windows)]
fn ensure_single_instance() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const std::ffi::c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(
            lp_class_name: *const u16,
            lp_window_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn ShowWindow(h_wnd: *mut std::ffi::c_void, n_cmd_show: i32) -> i32;
        fn SetForegroundWindow(h_wnd: *mut std::ffi::c_void) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;

    let name: Vec<u16> = "Local\\ir.parsamhe.flux.single-instance"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if !handle.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            let title: Vec<u16> = "Flux \u{2014} Download Manager"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_SHOW);
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
fn ensure_single_instance() -> bool {
    true
}

/// Register Flux's notification identity on Windows via the Win32 Registry API
/// (no child `reg.exe` processes) so toasts work from the portable build too.
#[cfg(windows)]
fn register_windows_notification_identity() {
    #[link(name = "shell32")]
    extern "system" {
        fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
    }

    let app_id_wide = win_reg::to_wide(APP_ID);
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(app_id_wide.as_ptr());
    }

    let subkey = format!(r"Software\Classes\AppUserModelId\{APP_ID}");
    win_reg::set_hkcu_sz(&subkey, "DisplayName", "Flux");
    if let Ok(exe) = std::env::current_exe() {
        if let Some(icon) = exe.parent().map(|dir| dir.join("Flux.ico")) {
            if icon.exists() {
                win_reg::set_hkcu_sz(&subkey, "IconUri", &icon.to_string_lossy());
            }
        }
    }
}

#[cfg(not(windows))]
fn register_windows_notification_identity() {}

/// Register Flux as a Chrome / Edge / Brave Native Messaging Host so the
/// browser extension can wake Flux silently in the tray even when Flux is
/// closed (and bypass any VPN proxy interfering with 127.0.0.1).
#[cfg(windows)]
fn register_native_messaging_host(app_data_dir: &PathBuf) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let manifest_path = app_data_dir.join("native-host.json");
    let manifest = serde_json::json!({
        "name": APP_ID,
        "description": "Flux Download Manager Native Messaging Host",
        "path": exe.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [
            format!("chrome-extension://{EXTENSION_ID}/")
        ]
    });
    if let Ok(content) = serde_json::to_string_pretty(&manifest) {
        let _ = std::fs::write(&manifest_path, content);
    }
    let manifest_str = manifest_path.to_string_lossy().into_owned();
    let reg_paths = [
        format!(r"Software\Google\Chrome\NativeMessagingHosts\{APP_ID}"),
        format!(r"Software\Microsoft\Edge\NativeMessagingHosts\{APP_ID}"),
        format!(r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\{APP_ID}"),
        format!(r"Software\Chromium\NativeMessagingHosts\{APP_ID}"),
    ];
    for key in reg_paths {
        win_reg::set_hkcu_sz(&key, "", &manifest_str);
    }
}

#[cfg(not(windows))]
fn register_native_messaging_host(_app_data_dir: &PathBuf) {}

/// True when Chrome/Edge launched Flux.exe as a Native Messaging host.
fn is_native_host_invocation() -> bool {
    std::env::args().skip(1).any(|arg| {
        arg.starts_with("chrome-extension://")
            || arg.starts_with("moz-extension://")
            || arg == "--native-host"
    })
}

fn bridge_local_call(method: &str, path: &str, body: Option<&str>) -> Option<String> {
    let payload = body.unwrap_or("");
    let content_type_hdr = if body.is_some() {
        "Content-Type: application/json\r\n"
    } else {
        ""
    };
    let req = format!(
        "{method} {path} HTTP/1.0\r\n\
         Host: 127.0.0.1\r\n\
         Origin: chrome-extension://{EXTENSION_ID}\r\n\
         X-Flux-Client: flux-ext\r\n\
         {content_type_hdr}\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {payload}",
        payload.len()
    );
    let addr = format!("127.0.0.1:{EXTENSION_BRIDGE_PORT}").parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(req.as_bytes()).ok()?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok()?;
    let idx = raw.find("\r\n\r\n")? + 4;
    Some(raw[idx..].trim().to_string())
}

fn write_native_message(json: &str) {
    let bytes = json.as_bytes();
    let len = (bytes.len() as u32).to_le_bytes();
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(&len);
    let _ = stdout.write_all(bytes);
    let _ = stdout.flush();
}

/// Handle one Chrome Native Messaging request over stdin/stdout:
/// if Flux is not running yet, launch Flux silently in the tray (`--minimized`),
/// wait until its bridge is ready, forward the command, and reply cleanly.
fn run_native_host_mode() {
    let mut stdin = std::io::stdin();
    let mut len_buf = [0u8; 4];
    if stdin.read_exact(&mut len_buf).is_err() {
        return;
    }
    let msg_len = u32::from_le_bytes(len_buf) as usize;
    if msg_len == 0 || msg_len > 128 * 1024 {
        write_native_message(r#"{"ok":false,"error":"Invalid message size"}"#);
        return;
    }
    let mut payload = vec![0u8; msg_len];
    if stdin.read_exact(&mut payload).is_err() {
        return;
    }
    let Ok(req) = serde_json::from_slice::<serde_json::Value>(&payload) else {
        write_native_message(r#"{"ok":false,"error":"Invalid JSON"}"#);
        return;
    };

    let action = req
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("health");
    let auto_wake = req.get("autoWake").and_then(|v| v.as_bool()).unwrap_or(true);

    // Ensure Flux is awake in the tray if requested (e.g., on download handoff).
    if bridge_local_call("GET", "/api/health", None).is_none() {
        if !auto_wake {
            write_native_message(r#"{"ok":false,"connected":false}"#);
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            cmd.arg("--minimized")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
            }
            let _ = cmd.spawn();
        }
        let deadline = Instant::now() + Duration::from_secs(7);
        while Instant::now() < deadline {
            if bridge_local_call("GET", "/api/health", None).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    let body_str = req.to_string();
    let response = match action {
        "health" => bridge_local_call("GET", "/api/health", None),
        "list" => bridge_local_call("GET", "/api/list", None),
        "download" => bridge_local_call("POST", "/api/download", Some(&body_str)),
        "itemAction" => bridge_local_call("POST", "/api/action", Some(&body_str)),
        _ => Some(r#"{"ok":false,"error":"Unknown action"}"#.to_string()),
    };

    match response {
        Some(json) if !json.is_empty() => write_native_message(&json),
        _ => write_native_message(r#"{"ok":false,"error":"Flux did not respond in time"}"#),
    }
}

/// One aria2 JSON-RPC call over a short-lived localhost connection.
/// Uses HTTP/1.0 so aria2 never uses chunked transfer encoding.
/// Returns the `result` value, or None on any transport/parse failure.
fn aria2_rpc(port: u16, secret: &str, method: &str, params: serde_json::Value) -> Option<serde_json::Value> {
    let mut all_params = vec![serde_json::Value::String(format!("token:{secret}"))];
    if let serde_json::Value::Array(extra) = params {
        all_params.extend(extra);
    }
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "flux-notify-watch",
        "method": method,
        "params": all_params,
    })
    .to_string();
    let request = format!(
        "POST /jsonrpc HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let mut stream = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().ok()?,
        Duration::from_millis(500),
    )
    .ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).ok()?;
    let json_start = raw.find("\r\n\r\n")? + 4;
    let value: serde_json::Value = serde_json::from_str(raw[json_start..].trim()).ok()?;
    value.get("result").cloned()
}

/// True only while the user is actually looking at Flux: window shown, not
/// minimized, and focused. In the tray, minimized, or behind another app
/// (unfocused) all count as "not watching", so a completion toast is due.
fn user_is_watching(app: &tauri::AppHandle) -> bool {
    match app.get_webview_window("main") {
        Some(window) => {
            window.is_visible().unwrap_or(false)
                && !window.is_minimized().unwrap_or(false)
                && window.is_focused().unwrap_or(false)
        }
        None => false,
    }
}

/// Background watcher: poll aria2's stopped list and toast once per download
/// that newly reaches `complete` while the window is not being watched.
///
/// Native polling (instead of the frontend's 1s timer) matters because a
/// hidden WebView's timers get throttled, which would delay or drop the
/// toast exactly in the tray case it exists for. The first successful poll
/// only seeds the seen-set, so downloads that were already complete before
/// launch never toast. Each gid is recorded before notifying, so a download
/// can never toast twice, and one that completes while the user is watching
/// is marked seen silently (no late toast after minimizing).
fn spawn_completion_watcher(
    app: tauri::AppHandle,
    port: u16,
    secret: String,
    initial_proxy: Option<String>,
) {
    std::thread::spawn(move || {
        let mut seen: HashSet<String> = HashSet::new();
        let mut seeded = false;
        let mut last_proxy = initial_proxy;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let quitting = app
                .try_state::<AppState>()
                .map(|s| s.quitting.load(Ordering::SeqCst))
                .unwrap_or(false);
            if quitting {
                return;
            }
            // Live-sync Windows System Proxy so toggling VPN ON/OFF works
            // immediately without restarting Flux.
            let current_proxy = read_windows_system_proxy();
            if current_proxy != last_proxy {
                let proxy_val = current_proxy.as_deref().unwrap_or("");
                if aria2_rpc(
                    port,
                    &secret,
                    "aria2.changeGlobalOption",
                    serde_json::json!([{ "all-proxy": proxy_val }]),
                )
                .is_some()
                {
                    last_proxy = current_proxy;
                }
            }
            let Some(stopped) = aria2_rpc(
                port,
                &secret,
                "aria2.tellStopped",
                serde_json::json!([
                    -1,
                    100,
                    [
                        "gid",
                        "status",
                        "totalLength",
                        "completedLength",
                        "dir",
                        "errorMessage",
                        "files"
                    ]
                ]),
            ) else {
                continue; // aria2 not up yet (or gone); try again.
            };
            let Some(entries) = stopped.as_array() else {
                continue;
            };
            // Bound the seen-set on very long runs: gids aria2 has already
            // dropped from its result list can never reappear.
            if seen.len() > 500 {
                let current: HashSet<String> = entries
                    .iter()
                    .filter_map(|e| e.get("gid")?.as_str().map(str::to_owned))
                    .collect();
                seen.retain(|gid| current.contains(gid));
            }
            for entry in entries {
                let Some(gid) = entry.get("gid").and_then(|g| g.as_str()) else {
                    continue;
                };
                if !seen.insert(gid.to_owned()) {
                    continue; // Already handled: exactly-once per download.
                }
                // Always persist newly completed/failed downloads to history.json
                // so they survive closing and reopening Flux (aria2.session only
                // retains incomplete downloads).
                if let Some(hist) = history_item_from_aria2(entry) {
                    upsert_history_item(&app, hist);
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.emit("flux://history-updated", ());
                    }
                }
                if !seeded {
                    continue; // Pre-existing result from before launch: don't toast.
                }
                if entry.get("status").and_then(|s| s.as_str()) != Some("complete") {
                    continue;
                }
                if user_is_watching(&app) {
                    continue;
                }
                let file_name = entry
                    .get("files")
                    .and_then(|f| f.as_array())
                    .and_then(|files| files.first())
                    .and_then(|file| file.get("path"))
                    .and_then(|p| p.as_str())
                    .and_then(|path| path.rsplit(['/', '\\']).next())
                    .filter(|name| !name.is_empty())
                    .unwrap_or("file");
                let _ = app
                    .notification()
                    .builder()
                    .title("Flux — Download complete")
                    .body(format!("\"{file_name}\" has finished downloading."))
                    .show();
            }
            seeded = true;
        }
    });
}

// --- Browser extension localhost bridge (127.0.0.1:46890) --------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeDownloadRequest {
    url: String,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    referer: Option<String>,
    #[serde(default)]
    user_agent: Option<String>,
    #[serde(default)]
    cookies: Option<String>,
    #[serde(default)]
    show_window: Option<bool>,
    #[serde(default)]
    paused: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BridgeActionRequest {
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    gid: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

fn summarize_aria2_item(entry: &serde_json::Value) -> serde_json::Value {
    let gid = entry.get("gid").and_then(|v| v.as_str()).unwrap_or("");
    let status = entry.get("status").and_then(|v| v.as_str()).unwrap_or("waiting");
    let dir = entry.get("dir").and_then(|v| v.as_str()).unwrap_or("");
    let file = entry
        .get("files")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());
    let file_path = file
        .and_then(|f| f.get("path"))
        .and_then(|p| p.as_str())
        .unwrap_or("");
    let uri = file
        .and_then(|f| f.get("uris"))
        .and_then(|u| u.as_array())
        .and_then(|a| a.first())
        .and_then(|u| u.get("uri"))
        .and_then(|s| s.as_str())
        .unwrap_or("");
    let file_name = if !file_path.is_empty() {
        file_path
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("download")
    } else if !uri.is_empty() {
        uri.split('?')
            .next()
            .unwrap_or(uri)
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("download")
    } else {
        "download"
    };
    let parse_u64 = |k: &str| -> u64 {
        entry
            .get(k)
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    };
    serde_json::json!({
        "gid": gid,
        "status": status,
        "fileName": file_name,
        "filePath": file_path,
        "dir": dir,
        "totalLength": parse_u64("totalLength"),
        "completedLength": parse_u64("completedLength"),
        "downloadSpeed": parse_u64("downloadSpeed"),
    })
}

fn build_bridge_list(app: &tauri::AppHandle, aria_port: u16, aria_secret: &str) -> serde_json::Value {
    let keys = serde_json::json!([
        "gid",
        "status",
        "totalLength",
        "completedLength",
        "downloadSpeed",
        "dir",
        "files"
    ]);
    let active = aria2_rpc(aria_port, aria_secret, "aria2.tellActive", serde_json::json!([keys]))
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let waiting = aria2_rpc(
        aria_port,
        aria_secret,
        "aria2.tellWaiting",
        serde_json::json!([0, 30, keys]),
    )
    .and_then(|v| v.as_array().cloned())
    .unwrap_or_default();
    let stopped = aria2_rpc(
        aria_port,
        aria_secret,
        "aria2.tellStopped",
        serde_json::json!([-1, 15, keys]),
    )
    .and_then(|v| v.as_array().cloned())
    .unwrap_or_default();
    let stat = aria2_rpc(aria_port, aria_secret, "aria2.getGlobalStat", serde_json::json!([]))
        .unwrap_or_else(|| serde_json::json!({}));

    let total_speed: u64 = stat
        .get("downloadSpeed")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let num_active: u64 = stat
        .get("numActive")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let mut items = Vec::new();
    let mut seen_gids = HashSet::new();
    let mut seen_paths = HashSet::new();
    for entry in active.iter().chain(waiting.iter()).chain(stopped.iter()) {
        let item = summarize_aria2_item(entry);
        if let Some(g) = item.get("gid").and_then(|v| v.as_str()) {
            seen_gids.insert(g.to_string());
        }
        if let Some(p) = item.get("filePath").and_then(|v| v.as_str()) {
            if !p.is_empty() {
                seen_paths.insert(p.to_string());
            }
        }
        items.push(item);
    }
    // Append recent persisted history so completed downloads remain visible in
    // the Chrome popup even after restarting Flux.
    for h in read_history(&history_file(app)).into_iter().take(15) {
        if seen_gids.contains(&h.gid)
            || (!h.file_path.is_empty() && seen_paths.contains(&h.file_path))
        {
            continue;
        }
        items.push(serde_json::json!({
            "gid": h.gid,
            "status": h.status,
            "fileName": h.file_name,
            "filePath": h.file_path,
            "dir": h.dir,
            "totalLength": h.total_length,
            "completedLength": h.completed_length,
            "downloadSpeed": 0,
        }));
    }

    serde_json::json!({
        "ok": true,
        "totalSpeed": total_speed,
        "activeCount": num_active,
        "items": items
    })
}

fn is_allowed_extension_origin(origin: Option<&str>) -> bool {
    match origin {
        Some(o) => {
            o.starts_with("chrome-extension://")
                || o.starts_with("moz-extension://")
                || o.starts_with("extension://")
        }
        None => true,
    }
}

fn sanitize_extension_filename(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next()?.trim();
    if base.is_empty() || base == "." || base == ".." {
        return None;
    }
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn sanitize_header_value(raw: &str, max_len: usize) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .take(max_len)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn read_bridge_request(
    stream: &mut TcpStream,
) -> Option<(String, String, HashMap<String, String>, Vec<u8>)> {
    const MAX_HEADER_BYTES: usize = 32 * 1024;
    const MAX_BODY_BYTES: usize = 64 * 1024;

    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .min(MAX_BODY_BYTES);

    let mut body = buf[(header_end + 4)..].to_vec();
    while body.len() < content_len {
        let remaining = content_len - body.len();
        let to_read = remaining.min(chunk.len());
        let n = stream.read(&mut chunk[..to_read]).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);

    Some((method, path, headers, body))
}

fn write_bridge_response(
    stream: &mut TcpStream,
    status: &str,
    origin: Option<&str>,
    body: &str,
) {
    let mut cors = String::new();
    if let Some(o) = origin {
        if is_allowed_extension_origin(Some(o)) {
            cors = format!(
                "Access-Control-Allow-Origin: {o}\r\n\
                 Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
                 Access-Control-Allow-Headers: Content-Type, X-Flux-Client\r\n\
                 Vary: Origin\r\n"
            );
        }
    }
    let resp = format!(
        "HTTP/1.1 {status}\r\n\
         {cors}\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n\
         {body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn handle_bridge_connection(
    mut stream: TcpStream,
    app: &tauri::AppHandle,
    aria_port: u16,
    aria_secret: &str,
) {
    let Some((method, path, headers, body)) = read_bridge_request(&mut stream) else {
        return;
    };
    let origin = headers.get("origin").map(|s| s.as_str());

    if method == "OPTIONS" {
        if origin.is_some() && is_allowed_extension_origin(origin) {
            write_bridge_response(&mut stream, "204 No Content", origin, "");
        } else {
            write_bridge_response(&mut stream, "403 Forbidden", None, r#"{"ok":false}"#);
        }
        return;
    }

    let is_ext_client = headers
        .get("x-flux-client")
        .map(|v| v == "flux-ext")
        .unwrap_or(false);
    if !is_ext_client || !is_allowed_extension_origin(origin) {
        write_bridge_response(
            &mut stream,
            "403 Forbidden",
            None,
            r#"{"ok":false,"error":"Forbidden"}"#,
        );
        return;
    }

    // Mark the browser extension as connected and notify the UI immediately.
    if let Some(state) = app.try_state::<AppState>() {
        if !state.extension_connected.swap(true, Ordering::SeqCst) {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.emit("flux://extension-connected", ());
            }
        }
    }

    if method == "GET" && path == "/api/health" {
        write_bridge_response(
            &mut stream,
            "200 OK",
            origin,
            r#"{"ok":true,"app":"Flux","version":"0.1.2"}"#,
        );
        return;
    }

    if method == "GET" && path == "/api/list" {
        let payload = build_bridge_list(app, aria_port, aria_secret).to_string();
        write_bridge_response(&mut stream, "200 OK", origin, &payload);
        return;
    }

    if method == "POST" && path == "/api/action" {
        let Ok(req) = serde_json::from_slice::<BridgeActionRequest>(&body) else {
            write_bridge_response(
                &mut stream,
                "400 Bad Request",
                origin,
                r#"{"ok":false,"error":"Invalid JSON payload"}"#,
            );
            return;
        };
        let cmd = req.command.as_deref().unwrap_or("");
        let result: Result<(), String> = match cmd {
            "pause" => match req.gid {
                Some(g) => aria2_rpc(aria_port, aria_secret, "aria2.pause", serde_json::json!([g]))
                    .map(|_| ())
                    .ok_or_else(|| "Could not pause download".into()),
                None => Err("Missing gid".into()),
            },
            "resume" => match req.gid {
                Some(g) => aria2_rpc(aria_port, aria_secret, "aria2.unpause", serde_json::json!([g]))
                    .map(|_| ())
                    .ok_or_else(|| "Could not resume download".into()),
                None => Err("Missing gid".into()),
            },
            "remove" => match req.gid {
                Some(g) => aria2_rpc(aria_port, aria_secret, "aria2.remove", serde_json::json!([g]))
                    .map(|_| ())
                    .ok_or_else(|| "Could not cancel download".into()),
                None => Err("Missing gid".into()),
            },
            "removeResult" => match req.gid {
                Some(g) => {
                    let _ = aria2_rpc(
                        aria_port,
                        aria_secret,
                        "aria2.removeDownloadResult",
                        serde_json::json!([&g]),
                    );
                    let _ = remove_history_item(g, app.clone());
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.emit("flux://history-updated", ());
                    }
                    Ok(())
                }
                None => Err("Missing gid".into()),
            },
            "openFile" => match req.path {
                Some(p) => open_file(p),
                None => Err("Missing file path".into()),
            },
            "openFolder" => match req.path {
                Some(p) => open_folder(p),
                None => Err("Missing folder path".into()),
            },
            "showApp" => {
                show_main_window(app);
                Ok(())
            }
            _ => Err("Unknown command".into()),
        };
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.emit("flux://download-added", ());
        }
        match result {
            Ok(()) => write_bridge_response(&mut stream, "200 OK", origin, r#"{"ok":true}"#),
            Err(e) => {
                let payload = serde_json::json!({ "ok": false, "error": e }).to_string();
                write_bridge_response(&mut stream, "400 Bad Request", origin, &payload);
            }
        }
        return;
    }

    if method == "POST" && path == "/api/download" {
        let is_json = headers
            .get("content-type")
            .map(|ct| ct.to_ascii_lowercase().contains("application/json"))
            .unwrap_or(false);
        if !is_json {
            write_bridge_response(
                &mut stream,
                "415 Unsupported Media Type",
                origin,
                r#"{"ok":false,"error":"Expected application/json"}"#,
            );
            return;
        }
        let Ok(req) = serde_json::from_slice::<BridgeDownloadRequest>(&body) else {
            write_bridge_response(
                &mut stream,
                "400 Bad Request",
                origin,
                r#"{"ok":false,"error":"Invalid JSON payload"}"#,
            );
            return;
        };
        let url = req.url.trim();
        let lower = url.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            write_bridge_response(
                &mut stream,
                "400 Bad Request",
                origin,
                r#"{"ok":false,"error":"Only HTTP and HTTPS URLs are supported"}"#,
            );
            return;
        }

        let mut opts = serde_json::Map::new();
        opts.insert("split".into(), serde_json::Value::String("8".into()));
        opts.insert(
            "max-connection-per-server".into(),
            serde_json::Value::String("8".into()),
        );
        opts.insert(
            "min-split-size".into(),
            serde_json::Value::String("1M".into()),
        );
        opts.insert("continue".into(), serde_json::Value::String("true".into()));
        opts.insert(
            "pause".into(),
            serde_json::Value::String(if req.paused.unwrap_or(false) {
                "true".into()
            } else {
                "false".into()
            }),
        );

        let clean_name = req
            .filename
            .as_deref()
            .and_then(sanitize_extension_filename);
        let dir_hint = clean_name.as_deref().unwrap_or(url);
        let target_dir = target_dir_for_download(app, dir_hint);
        opts.insert(
            "dir".into(),
            serde_json::Value::String(target_dir.to_string_lossy().into_owned()),
        );

        if let Some(name) = clean_name {
            opts.insert("out".into(), serde_json::Value::String(name));
        }
        if let Some(referer) = req
            .referer
            .as_deref()
            .and_then(|r| sanitize_header_value(r, 2048))
        {
            opts.insert("referer".into(), serde_json::Value::String(referer));
        }
        if let Some(ua) = req
            .user_agent
            .as_deref()
            .and_then(|u| sanitize_header_value(u, 512))
        {
            opts.insert("user-agent".into(), serde_json::Value::String(ua));
        }
        if let Some(cookies) = req
            .cookies
            .as_deref()
            .and_then(|c| sanitize_header_value(c, 16 * 1024))
        {
            opts.insert(
                "header".into(),
                serde_json::Value::Array(vec![serde_json::Value::String(format!(
                    "Cookie: {cookies}"
                ))]),
            );
        }

        let params = serde_json::json!([[url], serde_json::Value::Object(opts)]);
        // Retry briefly in case Flux was just cold-woken by Chrome and aria2c
        // is still finishing binding its localhost RPC port.
        let mut added_gid = None;
        for attempt in 0..6 {
            if let Some(gid) = aria2_rpc(aria_port, aria_secret, "aria2.addUri", params.clone()) {
                added_gid = Some(gid);
                break;
            }
            if attempt < 5 {
                std::thread::sleep(Duration::from_millis(180));
            }
        }
        match added_gid {
            Some(gid) => {
                // Flush aria2.session immediately so newly queued or "Download Later"
                // items survive closing Flux right away.
                let _ = aria2_rpc(aria_port, aria_secret, "aria2.saveSession", serde_json::json!([]));
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.emit("flux://download-added", ());
                }
                if req.show_window.unwrap_or(false) {
                    show_main_window(app);
                }
                let payload = serde_json::json!({ "ok": true, "gid": gid }).to_string();
                write_bridge_response(&mut stream, "200 OK", origin, &payload);
            }
            None => {
                write_bridge_response(
                    &mut stream,
                    "502 Bad Gateway",
                    origin,
                    r#"{"ok":false,"error":"aria2 did not accept the download"}"#,
                );
            }
        }
        return;
    }

    write_bridge_response(
        &mut stream,
        "404 Not Found",
        origin,
        r#"{"ok":false,"error":"Not found"}"#,
    );
}

fn spawn_extension_bridge(app: tauri::AppHandle, aria_port: u16, aria_secret: String) {
    std::thread::spawn(move || {
        let Ok(listener) = TcpListener::bind(("127.0.0.1", EXTENSION_BRIDGE_PORT)) else {
            eprintln!("[flux-bridge] port {EXTENSION_BRIDGE_PORT} already in use");
            return;
        };
        for incoming in listener.incoming() {
            let quitting = app
                .try_state::<AppState>()
                .map(|s| s.quitting.load(Ordering::SeqCst))
                .unwrap_or(false);
            if quitting {
                break;
            }
            if let Ok(stream) = incoming {
                let app_clone = app.clone();
                let secret_clone = aria_secret.clone();
                std::thread::spawn(move || {
                    handle_bridge_connection(stream, &app_clone, aria_port, &secret_clone);
                });
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    if is_native_host_invocation() {
        run_native_host_mode();
        return;
    }
    if !ensure_single_instance() {
        return;
    }
    let start_minimized = std::env::args().any(|arg| arg == "--minimized");
    // Before any window exists, so Windows groups the process (and its
    // toasts) under Flux's AppUserModelID even in the portable build.
    register_windows_notification_identity();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            get_aria2_rpc,
            get_speed_limit,
            set_speed_limit,
            get_download_dir,
            set_download_dir,
            pick_download_dir,
            get_sort_by_category,
            set_sort_by_category,
            resolve_download_dir_for_url,
            get_download_history,
            remove_history_item,
            open_file,
            open_url,
            open_folder,
            get_extension_status,
            open_extension_folder,
            download_and_install_update,
            get_launch_at_startup,
            set_launch_at_startup,
            set_downloads_active,
            hide_to_tray,
            quit_app,
            request_close
        ])
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let quitting = app
                    .try_state::<AppState>()
                    .map(|s| s.quitting.load(Ordering::SeqCst))
                    .unwrap_or(false);
                if quitting {
                    return;
                }
                // Never let the window close on its own: either the
                // frontend modal decides (downloads running), or we quit
                // completely right away (nothing downloading). This also
                // guarantees aria2 is shut down and no orphan is left.
                api.prevent_close();
                if has_active_downloads_now(app) {
                    let _ = window.show();
                    let _ = window.set_focus();
                    let _ = window.emit("flux://close-requested", ());
                } else {
                    quit_completely(app);
                }
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();

            let app_data_dir = handle
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from(".flux-data"));
            let _ = std::fs::create_dir_all(&app_data_dir);

            // Register Chrome / Edge / Brave Native Messaging host manifest so
            // the browser extension can wake Flux silently in the tray.
            register_native_messaging_host(&app_data_dir);

            // aria2 expects the input session file to exist on first run.
            let session_file = app_data_dir.join("aria2.session");
            if !session_file.exists() {
                let _ = std::fs::File::create(&session_file);
            }

            let download_dir = effective_download_dir(&handle);

            // Restored downloads must not auto-resume: force pause=true on
            // every saved session entry before aria2 reads it.
            pause_restored_session(&session_file);

            let port = free_port();
            let secret = random_secret();
            let speed_limit = read_settings(&app_data_dir.join("settings.json")).speed_limit_bytes;
            let system_proxy = read_windows_system_proxy();
            let args = aria2_args(
                port,
                &secret,
                &session_file,
                &download_dir,
                speed_limit,
                system_proxy.as_deref(),
            );

            let (child, error) = match start_aria2(&handle, &args) {
                Ok(child) => (Some(child), None),
                Err(e) => (None, Some(e)),
            };

            handle.manage(Aria2State {
                child: Mutex::new(child),
                port,
                rpc_url: format!("http://127.0.0.1:{port}/jsonrpc"),
                secret: secret.clone(),
                error,
                shutdown_done: AtomicBool::new(false),
            });
            handle.manage(AppState {
                downloads_active: AtomicBool::new(false),
                quitting: AtomicBool::new(false),
                extension_connected: AtomicBool::new(false),
            });

            // Clicking a completion toast brings Flux back from the tray.
            {
                let handle_for_action = handle.clone();
                let _ = handle.notification().on_action(move |_| {
                    show_main_window(&handle_for_action);
                });
            }
            spawn_completion_watcher(handle.clone(), port, secret.clone(), system_proxy);
            spawn_extension_bridge(handle.clone(), port, secret.clone());

            // Only show the window on normal launch; `--minimized` starts
            // silently in the tray with zero flicker.
            if !start_minimized {
                if let Some(window) = handle.get_webview_window("main") {
                    let _ = window.show();
                }
            }

            // System tray icon (bottom-right, near the clock on Windows).
            // Left-click restores the window; right-click opens the menu.
            // Note: Windows may initially tuck new tray icons into the
            // overflow (^) area; the user can drag it out.
            let show_item =
                MenuItem::with_id(app, "show", "Show Flux", true, None::<&str>)?;
            let quit_item =
                MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_item, &quit_item])?;
            let mut tray_builder = TrayIconBuilder::with_id("flux-tray")
                .tooltip("Flux")
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => show_main_window(app),
                    // Explicit menu choice: quit directly. Downloads stop
                    // and the session is saved for manual resume later.
                    "quit" => quit_completely(app),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            // Keep the handle alive for the app's lifetime via Tauri's
            // internal tray registry (dropping it here is fine in Tauri 2).
            let _tray = tray_builder.build(app)?;

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Flux");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { .. } = event {
            if let Some(state) = app_handle.try_state::<Aria2State>() {
                shutdown_aria2(&state);
            }
        }
    });
}

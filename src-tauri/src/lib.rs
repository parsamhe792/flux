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

/// Window/tray coordination state, updated by the frontend.
struct AppState {
    /// True while at least one download is active or waiting. The frontend
    /// keeps this current so the close handler knows whether to ask.
    downloads_active: AtomicBool,
    /// True once a full quit is in progress, so the close handler lets the
    /// window close instead of intercepting it again.
    quitting: AtomicBool,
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

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    #[serde(default)]
    speed_limit_bytes: u64,
    #[serde(default)]
    download_dir: Option<String>,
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
    let target = PathBuf::from(path.trim());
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
        let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
        let file: Vec<u16> = target
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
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
fn open_folder(path: String) -> Result<(), String> {
    let target = PathBuf::from(path.trim());
    if !target.exists() {
        return Err("Folder or file no longer exists on disk.".into());
    }
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if target.is_file() {
            cmd.arg("/select,").arg(&target);
        } else {
            cmd.arg(&target);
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

fn quit_completely(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.quitting.store(true, Ordering::SeqCst);
    }
    if let Some(state) = app.try_state::<Aria2State>() {
        shutdown_aria2(&state);
    }
    app.exit(0);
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
) -> Vec<String> {
    vec![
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
    ]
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
        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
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
    #[link(name = "advapi32")]
    extern "system" {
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
        fn RegCloseKey(h_key: isize) -> i32;
    }

    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;

    let to_wide = |s: &str| -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    };

    let app_id_wide = to_wide(APP_ID);
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(app_id_wide.as_ptr());
    }

    let subkey = to_wide(&format!(r"Software\Classes\AppUserModelId\{APP_ID}"));
    let mut hkey: isize = 0;
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || hkey == 0 {
        return;
    }

    let set_sz = |name: &str, data: &str| {
        let n = to_wide(name);
        let d = to_wide(data);
        unsafe {
            let _ = RegSetValueExW(
                hkey,
                n.as_ptr(),
                0,
                REG_SZ,
                d.as_ptr() as *const u8,
                (d.len() * 2) as u32,
            );
        }
    };

    set_sz("DisplayName", "Flux");
    if let Ok(exe) = std::env::current_exe() {
        if let Some(icon) = exe.parent().map(|dir| dir.join("Flux.ico")) {
            if icon.exists() {
                set_sz("IconUri", &icon.to_string_lossy());
            }
        }
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(not(windows))]
fn register_windows_notification_identity() {}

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
fn spawn_completion_watcher(app: tauri::AppHandle, port: u16, secret: String) {
    std::thread::spawn(move || {
        let mut seen: HashSet<String> = HashSet::new();
        let mut seeded = false;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let quitting = app
                .try_state::<AppState>()
                .map(|s| s.quitting.load(Ordering::SeqCst))
                .unwrap_or(false);
            if quitting {
                return;
            }
            let Some(stopped) = aria2_rpc(
                port,
                &secret,
                "aria2.tellStopped",
                serde_json::json!([0, 100, ["gid", "status", "files"]]),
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
                if !seeded {
                    continue; // Pre-existing result from before launch.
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

    if method == "GET" && path == "/api/health" {
        write_bridge_response(
            &mut stream,
            "200 OK",
            origin,
            r#"{"ok":true,"app":"Flux","version":"0.1.0"}"#,
        );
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
        opts.insert("pause".into(), serde_json::Value::String("false".into()));

        if let Some(name) = req
            .filename
            .as_deref()
            .and_then(sanitize_extension_filename)
        {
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
        match aria2_rpc(aria_port, aria_secret, "aria2.addUri", params) {
            Some(gid) => {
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
    if !ensure_single_instance() {
        return;
    }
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
            open_file,
            open_folder,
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
        .setup(|app| {
            let handle = app.handle().clone();

            let app_data_dir = handle
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from(".flux-data"));
            let _ = std::fs::create_dir_all(&app_data_dir);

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
            let args = aria2_args(port, &secret, &session_file, &download_dir, speed_limit);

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
            });

            // Clicking a completion toast brings Flux back from the tray.
            // (Windows only reports the click while the toast is on screen;
            // once it sits in the Action Center, the tray icon is the way
            // back.)
            {
                let handle_for_action = handle.clone();
                let _ = handle.notification().on_action(move |_| {
                    show_main_window(&handle_for_action);
                });
            }
            spawn_completion_watcher(handle.clone(), port, secret.clone());
            spawn_extension_bridge(handle.clone(), port, secret.clone());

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

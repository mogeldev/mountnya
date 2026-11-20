#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, PhysicalPosition, State, WebviewWindow, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt;

const CRED_SERVICE: &str = "de.mountnya.app";

/* ------------------------------------------------------------------ */
/* Data model                                                         */
/* ------------------------------------------------------------------ */

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct Server {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    host: String,
    #[serde(default = "default_port")]
    port: u16,
    #[serde(default)]
    user: String,
    #[serde(default = "default_auth")]
    auth: String,
    #[serde(default)]
    remote: String,
    #[serde(default)]
    drive: String,
}

fn default_port() -> u16 {
    22
}

fn default_auth() -> String {
    "password".to_string()
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Deps {
    winfsp: bool,
    sshfs: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Bootstrap {
    servers: Vec<Server>,
    used_drives: Vec<String>,
    mounted_drives: Vec<String>,
    deps: Deps,
    autostart: bool,
}

struct AppState {
    servers: Mutex<Vec<Server>>,
    config_path: PathBuf,
}

/* ------------------------------------------------------------------ */
/* Configuration                                                      */
/* ------------------------------------------------------------------ */

fn load_servers(path: &Path) -> Vec<Server> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_else(|_| {
        // Keep the unreadable file so the next save cannot destroy it.
        let _ = fs::rename(path, path.with_extension("json.bad"));
        Vec::new()
    })
}

fn new_id() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("s{ms}-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn persist(state: &AppState, servers: &[Server]) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(servers).map_err(|e| e.to_string())?;
    if let Some(parent) = state.config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // Write to a temp file first so a crash cannot leave a truncated config.
    let tmp = state.config_path.with_extension("json.tmp");
    fs::write(&tmp, raw)
        .and_then(|_| fs::rename(&tmp, &state.config_path))
        .map_err(|e| format!("Saving configuration: {e}"))
}

/* ------------------------------------------------------------------ */
/* Credential storage (Windows Credential Manager)                    */
/* ------------------------------------------------------------------ */

fn cred_set(id: &str, secret: &str) -> Result<(), String> {
    keyring::Entry::new(CRED_SERVICE, id)
        .map_err(|e| e.to_string())?
        .set_password(secret)
        .map_err(|e| format!("Credential Manager: {e}"))
}

fn cred_get(id: &str) -> Option<String> {
    keyring::Entry::new(CRED_SERVICE, id)
        .ok()?
        .get_password()
        .ok()
}

fn cred_delete(id: &str) {
    if let Ok(entry) = keyring::Entry::new(CRED_SERVICE, id) {
        let _ = entry.delete_credential();
    }
}

/* ------------------------------------------------------------------ */
/* System checks                                                     */
/* ------------------------------------------------------------------ */

fn sshfs_win() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("SSHFS-Win").join("bin").join("sshfs-win.exe"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(pf).join("SSHFS-Win").join("bin").join("sshfs-win.exe"));
    }
    candidates.push(PathBuf::from(r"C:\Program Files\SSHFS-Win\bin\sshfs-win.exe"));
    candidates.into_iter().find(|p| p.exists())
}

fn winfsp_installed() -> bool {
    [
        r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll",
        r"C:\Program Files\WinFsp\bin\winfsp-x64.dll",
        r"C:\Program Files (x86)\WinFsp\bin\winfsp-a64.dll",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
}

fn deps() -> Deps {
    Deps {
        winfsp: winfsp_installed(),
        sshfs: sshfs_win().is_some(),
    }
}

fn used_drives() -> Vec<String> {
    (b'A'..=b'Z')
        .filter_map(|c| {
            let letter = c as char;
            if Path::new(&format!("{letter}:\\")).exists() {
                Some(letter.to_string())
            } else {
                None
            }
        })
        .collect()
}

fn drive_in_use(letter: &str) -> bool {
    Path::new(&format!("{letter}:\\")).exists()
}

/* ------------------------------------------------------------------ */
/* Processes                                                           */
/* ------------------------------------------------------------------ */

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_cmd: &mut Command) {}

fn run_net(args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("net");
    cmd.args(args);
    hide_console(&mut cmd);
    let out = cmd
        .output()
        .map_err(|e| format!("Could not start net.exe: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        let msg = [stderr, stdout]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Err(if msg.is_empty() {
            format!("net use failed ({:?})", out.status.code())
        } else {
            msg
        })
    }
}

fn unc_for(server: &Server) -> String {
    let remote = server.remote.trim();
    let key = server.auth == "key";
    // "" and "~..." are relative to the home directory, "/..." to the server root.
    let (home, rest) = match remote.strip_prefix('~') {
        Some(r) => (true, r),
        None => (!remote.starts_with('/'), remote),
    };
    let prefix = match (home, key) {
        (true, false) => "sshfs",
        (true, true) => "sshfs.k",
        (false, false) => "sshfs.r",
        (false, true) => "sshfs.kr",
    };
    let path = rest.trim_matches('/').replace('/', "\\");
    let host = format!("{}@{}!{}", server.user, server.host, server.port);
    if path.is_empty() {
        format!(r"\\{prefix}\{host}")
    } else {
        format!(r"\\{prefix}\{host}\{path}")
    }
}

/// Drive letters in `net use` output that point at `\\sshfs...`. Parsed by
/// position, not by words, so it works on any Windows language.
fn sshfs_letters(net_use: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in net_use.lines() {
        let mut toks = line.split_whitespace();
        while let Some(t) = toks.next() {
            if t.len() == 2 && t.ends_with(':') && t.as_bytes()[0].is_ascii_alphabetic() {
                if toks.next().is_some_and(|r| r.to_lowercase().starts_with(r"\\sshfs")) {
                    out.push(t[..1].to_uppercase());
                }
                break;
            }
        }
    }
    out
}

fn mounted_drives() -> Vec<String> {
    run_net(&["use"]).map(|o| sshfs_letters(&o)).unwrap_or_default()
}

/* ------------------------------------------------------------------ */
/* Window and tray                                                    */
/* ------------------------------------------------------------------ */

fn position_bottom_right(win: &WebviewWindow) {
    let size = win
        .outer_size()
        .unwrap_or(tauri::PhysicalSize::new(380, 588));
    let monitor = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let ms = m.size();
        let mp = m.position();
        let x = mp.x + ms.width as i32 - size.width as i32 - 12;
        let y = mp.y + ms.height as i32 - size.height as i32 - 64;
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

fn show_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        position_bottom_right(&win);
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn toggle_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
        } else {
            show_window(app);
        }
    }
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &sep, &quit])?;

    let mut builder = TrayIconBuilder::with_id("mountnya-tray")
        .tooltip("MountNya — SSH drives")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn setup_window(win: WebviewWindow) {
    if std::env::var_os("MOUNTNYA_NO_AUTOHIDE").is_some() {
        return;
    }
    let handle = win.clone();
    win.on_window_event(move |event| {
        if let WindowEvent::Focused(false) = event {
            let _ = handle.hide();
        }
    });
}

/* ------------------------------------------------------------------ */
/* Commands                                                            */
/* ------------------------------------------------------------------ */

fn snapshot(app: &AppHandle, state: &AppState) -> Bootstrap {
    Bootstrap {
        servers: state.servers.lock().map(|s| s.clone()).unwrap_or_default(),
        used_drives: used_drives(),
        mounted_drives: mounted_drives(),
        deps: deps(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

// `(async)` runs these on a worker thread; plain commands run on the UI thread
// and would freeze the window while `net use` waits on an unreachable host.
#[tauri::command(async)]
fn bootstrap(app: AppHandle, state: State<'_, AppState>) -> Bootstrap {
    snapshot(&app, &state)
}

#[tauri::command(async)]
fn save_server(
    app: AppHandle,
    state: State<'_, AppState>,
    mut server: Server,
    secret: Option<String>,
) -> Result<Bootstrap, String> {
    let host = server.host.trim().to_string();
    let user = server.user.trim().to_string();
    if host.is_empty() || user.is_empty() {
        return Err("Host and user are required.".into());
    }
    server.host = host;
    server.user = user;
    server.drive = server
        .drive
        .trim()
        .trim_end_matches(':')
        .to_uppercase();
    if server.drive.len() != 1 || !server.drive.as_bytes()[0].is_ascii_alphabetic() {
        return Err("Choose a drive letter.".into());
    }
    if server.port == 0 {
        server.port = 22;
    }
    if server.name.trim().is_empty() {
        server.name = format!("{}@{}", server.user, server.host);
    }
    if server.id.trim().is_empty() {
        server.id = new_id();
    }

    {
        let mut list = state.servers.lock().map_err(|e| e.to_string())?;
        if let Some(slot) = list.iter_mut().find(|s| s.id == server.id) {
            *slot = server.clone();
        } else {
            list.push(server.clone());
        }
        persist(&state, &list)?;
    }

    if let Some(secret) = secret {
        if secret.is_empty() {
            cred_delete(&server.id);
        } else {
            cred_set(&server.id, &secret)?;
        }
    }

    Ok(snapshot(&app, &state))
}

#[tauri::command(async)]
fn delete_server(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Bootstrap, String> {
    {
        let mut list = state.servers.lock().map_err(|e| e.to_string())?;
        if let Some(server) = list.iter().find(|s| s.id == id).cloned() {
            if mounted_drives().contains(&server.drive) {
                let _ = run_net(&[
                    "use",
                    &format!("{}:", server.drive),
                    "/delete",
                    "/y",
                ]);
            }
        }
        list.retain(|s| s.id != id);
        persist(&state, &list)?;
    }
    cred_delete(&id);
    Ok(snapshot(&app, &state))
}

#[tauri::command(async)]
fn mount_server(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Bootstrap, String> {
    let server = {
        let list = state.servers.lock().map_err(|e| e.to_string())?;
        list.iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| "Server not found.".to_string())?
    };

    if server.drive.trim().is_empty() {
        return Err("No drive letter selected.".into());
    }
    if drive_in_use(&server.drive) {
        return Err(format!(
            "Drive {}: is already in use. Please choose another letter.",
            server.drive
        ));
    }
    if !winfsp_installed() {
        return Err("WinFsp is not installed.".into());
    }
    if sshfs_win().is_none() {
        return Err("SSHFS-Win is not installed.".into());
    }

    let drive = format!("{}:", server.drive);
    let unc = unc_for(&server);
    let user_arg = format!("/user:{}", server.user);
    let secret = if server.auth == "password" { cred_get(&server.id) } else { None };
    // The password goes straight to `net use`: a stored credential did not match
    // the port-suffixed server name (`user@host!22`) and failed with error 1223.
    // It is visible on the command line of net.exe for a moment.
    let mut args = vec!["use", &drive, &unc];
    if let Some(secret) = &secret {
        args.push(secret);
        args.push(&user_arg);
    }
    args.push("/persistent:no");
    run_net(&args)?;

    Ok(snapshot(&app, &state))
}

#[tauri::command(async)]
fn unmount_server(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Bootstrap, String> {
    let server = {
        let list = state.servers.lock().map_err(|e| e.to_string())?;
        list.iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| "Server not found.".to_string())?
    };
    if mounted_drives().contains(&server.drive) {
        let drive = format!("{}:", server.drive);
        let _ = run_net(&["use", &drive, "/delete", "/y"]);
    }
    Ok(snapshot(&app, &state))
}

#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<bool, String> {
    let manager = app.autolaunch();
    if enabled {
        manager.enable().map_err(|e| e.to_string())?;
    } else {
        manager.disable().map_err(|e| e.to_string())?;
    }
    Ok(manager.is_enabled().unwrap_or(enabled))
}

#[tauri::command(async)]
fn install_deps(app: AppHandle) -> Result<(), String> {
    let base = app.path().resource_dir().map_err(|e| e.to_string())?;
    let mut msis: Vec<PathBuf> = Vec::new();
    for dir in [base.clone(), base.join("deps")] {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path
                    .extension()
                    .map(|e| e.eq_ignore_ascii_case("msi"))
                    .unwrap_or(false)
                {
                    msis.push(path);
                }
            }
        }
    }
    if msis.is_empty() {
        return Err(
            "No installer files found. Please install WinFsp and SSHFS-Win manually."
                .into(),
        );
    }
    // WinFsp first, then SSHFS-Win.
    msis.sort_by_key(|p| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if name.contains("winfsp") { 0 } else { 1 }
    });

    for msi in msis {
        let script = format!(
            "Start-Process -FilePath msiexec.exe -ArgumentList '/i \"{}\" /qn /norestart' -Verb RunAs -Wait",
            msi.display()
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script]);
        hide_console(&mut cmd);
        let status = cmd
            .status()
            .map_err(|e| format!("Starting installation: {e}"))?;
        if !status.success() {
            return Err(format!(
                "Installation of {} was cancelled.",
                msi.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }
    Ok(())
}

#[tauri::command]
fn hide_window(app: AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    app.exit(0);
}

/* ------------------------------------------------------------------ */
/* Startup                                                             */
/* ------------------------------------------------------------------ */

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![]),
        ))
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            save_server,
            delete_server,
            mount_server,
            unmount_server,
            set_autostart,
            install_deps,
            hide_window,
            quit_app
        ])
        .setup(|app| {
            // The config directory can be overridden for tests.
            let config_dir = match std::env::var_os("MOUNTNYA_CONFIG_DIR") {
                Some(dir) => PathBuf::from(dir),
                None => app.path().app_config_dir()?,
            };
            // If the profile is not writable, fall back to temp
            // rather than not starting at all.
            let config_dir = match fs::create_dir_all(&config_dir) {
                Ok(()) => config_dir,
                Err(_) => {
                    let fallback = std::env::temp_dir().join("MountNya");
                    fs::create_dir_all(&fallback)?;
                    fallback
                }
            };
            let config_path = config_dir.join("servers.json");
            let first_run = !config_path.exists();
            let servers = load_servers(&config_path);
            let empty = servers.is_empty();

            app.manage(AppState {
                servers: Mutex::new(servers),
                config_path,
            });

            // WebView2 gets its own data directory, created beforehand.
            // Without it, environment creation fails with "Access denied"
            // in some profiles.
            let data_dir = match std::env::var_os("MOUNTNYA_WEBVIEW_DIR") {
                Some(dir) => PathBuf::from(dir),
                None => {
                    let preferred = app.path().app_local_data_dir()?.join("EBWebView");
                    match fs::create_dir_all(&preferred) {
                        Ok(()) => preferred,
                        Err(_) => {
                            let fallback = std::env::temp_dir().join("MountNya").join("WebView2");
                            fs::create_dir_all(&fallback)?;
                            fallback
                        }
                    }
                }
            };

            build_tray(app.handle()).map_err(|e| format!("Tray: {e}"))?;

            let win = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("MountNya")
            .inner_size(420.0, 660.0)
            .decorations(false)
            .resizable(false)
            .visible(false)
            .always_on_top(true)
            .transparent(true)
            .shadow(false)
            .data_directory(data_dir)
            .build()
            .map_err(|e| format!("Window: {e}"))?;

            setup_window(win);

            if first_run || empty || std::env::var_os("MOUNTNYA_SHOW_ON_START").is_some() {
                show_window(app.handle());
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("MountNya failed to start");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(auth: &str, remote: &str) -> Server {
        Server {
            id: "t".into(),
            name: "T".into(),
            host: "example.com".into(),
            port: 2222,
            user: "u".into(),
            auth: auth.into(),
            remote: remote.into(),
            drive: "W".into(),
        }
    }

    #[test]
    fn unc_home_relative_password() {
        assert_eq!(unc_for(&server("password", "")), r"\\sshfs\u@example.com!2222");
        assert_eq!(
            unc_for(&server("password", "web")),
            r"\\sshfs\u@example.com!2222\web"
        );
    }

    #[test]
    fn unc_root_relative() {
        assert_eq!(
            unc_for(&server("password", "/var/www")),
            r"\\sshfs.r\u@example.com!2222\var\www"
        );
        assert_eq!(
            unc_for(&server("key", "/srv")),
            r"\\sshfs.kr\u@example.com!2222\srv"
        );
    }

    #[test]
    fn unc_root_and_home_shortcuts() {
        assert_eq!(unc_for(&server("password", "/")), r"\\sshfs.r\u@example.com!2222");
        assert_eq!(unc_for(&server("key", "/")), r"\\sshfs.kr\u@example.com!2222");
        assert_eq!(unc_for(&server("password", "~")), r"\\sshfs\u@example.com!2222");
        assert_eq!(unc_for(&server("password", "~/docs/")), r"\\sshfs\u@example.com!2222\docs");
    }

    #[test]
    fn unc_key_home_relative() {
        assert_eq!(
            unc_for(&server("key", "projekte/x")),
            r"\\sshfs.k\u@example.com!2222\projekte\x"
        );
    }

    #[test]
    fn broken_config_is_kept_not_overwritten() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("test-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("servers.json");
        fs::write(&path, "{broken").unwrap();
        assert!(load_servers(&path).is_empty());
        assert!(!path.exists());
        assert!(dir.join("servers.json.bad").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ids_are_unique() {
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn finds_only_sshfs_drives_in_net_use() {
        let out = "New connections will be remembered.\n\n\
Status       Local     Remote                    Network\n\
-------------------------------------------------------------------\n\
OK           W:        \\\\sshfs.r\\u@example.com!22\\var\\www  Microsoft Windows Network\n\
OK           Z:        \\\\nas\\share             Microsoft Windows Network\n\
Nicht verf.  S:        \\\\SSHFS\\u@h!22\\x  Microsoft Windows Network\n";
        assert_eq!(sshfs_letters(out), vec!["W".to_string(), "S".to_string()]);
    }
}

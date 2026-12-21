#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, LogicalSize, Manager, PhysicalPosition, PhysicalRect, PhysicalSize, State,
    WebviewWindow, WindowEvent,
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
    /// Ids of the connected servers.
    mounted: Vec<String>,
    deps: Deps,
    autostart: bool,
}

/// Asks the user to confirm a server's host key before anything is sent to it.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct HostKeyPrompt {
    id: String,
    host: String,
    fingerprints: Vec<String>,
    /// The server was trusted before and now presents a different key.
    changed: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum MountOutcome {
    Done(Bootstrap),
    Trust(HostKeyPrompt),
}

struct Mount {
    drive: String,
    /// The running sshfs; killing it unmounts the drive. None while still connecting.
    child: Option<Child>,
}

struct AppState {
    servers: Mutex<Vec<Server>>,
    config_path: PathBuf,
    /// servers.json exists but could not be read or set aside, so it must not be overwritten.
    config_locked: bool,
    /// Connected and connecting servers by id.
    mounts: Mutex<HashMap<String, Mount>>,
    /// Scanned host keys awaiting confirmation: server id -> (known_hosts name, lines).
    pending_keys: Mutex<HashMap<String, (String, String)>>,
}

/* ------------------------------------------------------------------ */
/* Configuration                                                      */
/* ------------------------------------------------------------------ */

/// Returns the servers and whether the file is unreadable but still in place.
fn load_servers(path: &Path) -> (Vec<Server>, bool) {
    let raw = match fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return (Vec::new(), false),
        raw => raw,
    };
    match raw.ok().and_then(|r| serde_json::from_slice(&r).ok()) {
        Some(servers) => (servers, false),
        // Keep the unreadable file so the next save cannot destroy it.
        None => (Vec::new(), fs::rename(path, path.with_extension("json.bad")).is_err()),
    }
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
    if state.config_locked {
        return Err("servers.json could not be read, so it is not overwritten. Please restart MountNya.".into());
    }
    let raw = serde_json::to_string_pretty(servers).map_err(|e| e.to_string())?;
    write_atomic(&state.config_path, &raw)
}

fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // Write to a temp file first so a crash cannot leave a truncated file.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, content)
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|e| format!("Saving {}: {e}", path.display()))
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

/// One bit per drive letter in use, A first. Unlike opening `X:\`, this never
/// waits for a hanging network drive and also counts empty card readers.
#[cfg(windows)]
fn drive_mask() -> u32 {
    unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() }
}

#[cfg(not(windows))]
fn drive_mask() -> u32 {
    0
}

fn used_drives() -> Vec<String> {
    let mask = drive_mask();
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, letter)| letter.to_string())
        .collect()
}

fn drive_in_use(letter: &str) -> bool {
    drive_index(letter).is_some_and(|i| drive_mask() & (1 << i) != 0)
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

/// Puts a process in a job that Windows kills as soon as MountNya's process ends,
/// even when it is killed (installer update, crash, Task Manager). Without it an
/// sshfs would keep its drive mounted with no app left to disconnect it.
#[cfg(windows)]
fn end_with_app(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    // Never closed on purpose: Windows closes it when this process ends,
    // and that is what kills the job's processes. Stored as usize to be Sync.
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&info) as u32,
        );
        if ok == 0 {
            return 0;
        }
        job as usize
    });
    if job != 0 {
        // On failure the drive still mounts; it just is not cleaned up after a crash.
        unsafe { AssignProcessToJobObject(job as _, child.as_raw_handle() as _) };
    }
}

#[cfg(not(windows))]
fn end_with_app(_child: &Child) {}

/// Quotes one argument for a Cygwin program. Cygwin parses the command line
/// itself: `"` and `'` quote anywhere in a word, and inside `"..."` both `""`
/// and `\"` stand for a literal quote. Trailing backslashes stay outside.
fn cyg_quote(arg: &str) -> String {
    let body = arg.trim_end_matches('\\');
    format!("\"{}\"{}", body.replace('"', "\"\""), &arg[body.len()..])
}

/// Adds arguments to a Cygwin program (SSHFS-Win's sshfs and OpenSSH tools).
#[cfg(windows)]
fn cyg_args<S: AsRef<str>>(cmd: &mut Command, args: impl IntoIterator<Item = S>) {
    use std::os::windows::process::CommandExt;
    for arg in args {
        cmd.raw_arg(cyg_quote(arg.as_ref()));
    }
}

#[cfg(not(windows))]
fn cyg_args<S: AsRef<str>>(cmd: &mut Command, args: impl IntoIterator<Item = S>) {
    cmd.args(args.into_iter().map(|a| a.as_ref().to_string()));
}

/// "" and "~..." are relative to the home directory, "/..." to the server root.
/// Returns (home-relative, path without leading/trailing slashes).
fn split_remote(server: &Server) -> (bool, String) {
    let remote = server.remote.trim();
    let (home, rest) = match remote.strip_prefix('~') {
        Some(r) => (true, r),
        None => (!remote.starts_with('/'), remote),
    };
    (home, rest.trim_matches('/').to_string())
}

/// The UNC name the drive shows in Explorer, as SSHFS-Win's own mounts do.
fn unc_for(server: &Server) -> String {
    let (home, path) = split_remote(server);
    let prefix = match (home, server.auth == "key") {
        (true, false) => "sshfs",
        (true, true) => "sshfs.k",
        (false, false) => "sshfs.r",
        (false, true) => "sshfs.kr",
    };
    let path = path.replace('/', "\\");
    let host = format!("{}@{}!{}", server.user, server.host, server.port);
    if path.is_empty() {
        format!(r"\\{prefix}\{host}")
    } else {
        format!(r"\\{prefix}\{host}\{path}")
    }
}

/// `user@host:path` for sshfs.
fn remote_for(server: &Server) -> String {
    let (home, path) = split_remote(server);
    let root = if home { "" } else { "/" };
    format!("{}@{}:{root}{path}", server.user, server.host)
}

/* ------------------------------------------------------------------ */
/* Host keys                                                           */
/* ------------------------------------------------------------------ */

/// The server's name in known_hosts: `host`, or `[host]:port` off port 22.
fn host_pattern(server: &Server) -> String {
    let host = server.host.to_lowercase();
    if server.port == 22 {
        host
    } else {
        format!("[{host}]:{}", server.port)
    }
}

fn known_hosts_path(state: &AppState) -> PathBuf {
    state.config_path.with_file_name("known_hosts")
}

/// `known_hosts` with the entries for the hosts named in `lines` replaced by `lines`.
fn replace_known(known_hosts: &str, lines: &str) -> String {
    let name = |l: &str| l.split_whitespace().next().map(str::to_string);
    let names: Vec<String> = lines.lines().filter_map(name).collect();
    let mut out: String = known_hosts
        .lines()
        .filter(|l| !matches!(name(l), Some(n) if names.contains(&n)))
        .map(|l| format!("{l}\n"))
        .collect();
    out.push_str(lines);
    out
}

/// `debug1: Server host key: ssh-ed25519 SHA256:abc` -> `ssh-ed25519 SHA256:abc`
fn fingerprint(ssh_log: &str) -> Option<String> {
    let line = ssh_log.lines().find_map(|l| l.split_once("Server host key: "))?.1;
    let mut t = line.split_whitespace();
    Some(format!("{} {}", t.next()?, t.next().filter(|f| f.starts_with("SHA256:"))?))
}

/// A Windows path as Cygwin's ssh reads it in an option: forward slashes,
/// `%` escaped (ssh expands it), quoted for spaces.
fn ssh_file_opt(name: &str, path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/").replace('%', "%%");
    format!("-o{name}=\"{p}\"")
}

/// Connects once with SSHFS-Win's own ssh, which records the server's host key
/// in a scratch file and stops before sending any credential.
/// Returns the known_hosts line(s) and the key's fingerprint. The lines keep
/// the host name ssh itself chose: with a `HostName` in ~/.ssh/config that is
/// the real address, not the name entered in MountNya.
fn scan_host_key(server: &Server, scratch: &Path) -> Result<(String, String), String> {
    let bin = sshfs_win()
        .ok_or_else(|| "SSHFS-Win is not installed.".to_string())?
        .with_file_name("ssh.exe");
    let _ = fs::remove_file(scratch);
    let mut cmd = Command::new(bin);
    cyg_args(
        &mut cmd,
        [
            "-v".to_string(),
            "-oBatchMode=yes".into(),
            "-oStrictHostKeyChecking=accept-new".into(),
            "-oHashKnownHosts=no".into(),
            "-oCheckHostIP=no".into(),
            ssh_file_opt("UserKnownHostsFile", scratch),
            "-oPreferredAuthentications=none".into(),
            "-oConnectTimeout=10".into(),
            "-p".into(),
            server.port.to_string(),
            "--".into(),
            format!("{}@{}", server.user, server.host),
            "exit".into(),
        ],
    );
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    hide_console(&mut cmd);
    let out = cmd
        .output()
        .map_err(|e| format!("Could not start ssh.exe: {e}"))?;
    let log = String::from_utf8_lossy(&out.stderr);
    let recorded = fs::read_to_string(scratch).unwrap_or_default();
    let _ = fs::remove_file(scratch);
    let lines: String = recorded
        .lines()
        .filter(|l| !l.starts_with('#') && l.split_whitespace().count() >= 3)
        .map(|l| format!("{l}\n"))
        .collect();
    match (lines.is_empty(), fingerprint(&log)) {
        (false, Some(fp)) => Ok((lines, fp)),
        _ => {
            let reason = log.lines().rfind(|l| !l.starts_with("debug")).unwrap_or("").trim();
            Err(format!("Could not read the host key of {}. {reason}", server.host))
        }
    }
}

fn host_key_prompt(
    state: &AppState,
    server: &Server,
    changed: bool,
) -> Result<HostKeyPrompt, String> {
    let scratch = state
        .config_path
        .with_file_name(format!("known_hosts.{}.scan", server.id));
    let (lines, fingerprint) = scan_host_key(server, &scratch)?;
    let pattern = host_pattern(server);
    state
        .pending_keys
        .lock()
        .map_err(|e| e.to_string())?
        .insert(server.id.clone(), (pattern.clone(), lines));
    Ok(HostKeyPrompt {
        id: server.id.clone(),
        host: pattern,
        fingerprints: vec![fingerprint],
        changed,
    })
}

/* ------------------------------------------------------------------ */
/* Mounting                                                            */
/* ------------------------------------------------------------------ */

enum MountError {
    /// ssh refused the server's key; `changed` unless the host was simply unknown.
    HostKey { changed: bool },
    Other(String),
}

/// fuse option values treat `,` and `\` as special.
fn opt_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace(',', "\\,")
}

/// The arguments SSHFS-Win's `svc` mode uses, but with host key checking on.
fn sshfs_args(server: &Server, known_hosts: &Path) -> Vec<String> {
    let auth = if server.auth == "key" {
        "-oPreferredAuthentications=publickey"
    } else {
        "-opassword_stdin"
    };
    vec![
        "-f".into(),
        "-orellinks".into(),
        "-ofstypename=SSHFS".into(),
        "-ouid=-1,gid=-1".into(),
        "-ossh_command=/usr/bin/ssh.exe".into(),
        "-oStrictHostKeyChecking=yes".into(),
        "-oCheckHostIP=no".into(),
        // Ends sshfs about a minute after the server stops answering (sleep, Wi-Fi change).
        "-oServerAliveInterval=15".into(),
        "-oServerAliveCountMax=3".into(),
        opt_escape(&ssh_file_opt("UserKnownHostsFile", known_hosts)),
        "-oNumberOfPasswordPrompts=1".into(),
        format!("-oPort={}", server.port),
        auth.into(),
        format!("--VolumePrefix={}", &unc_for(server)[1..]),
        remote_for(server),
        format!("{}:", server.drive),
    ]
}

fn mount_error(stderr: &str) -> MountError {
    if stderr.contains("Host key verification failed") {
        // ssh: "No ECDSA host key is known for h and you have requested strict checking."
        let unknown = stderr.contains("host key is known for");
        return MountError::HostKey { changed: !unknown };
    }
    let msg = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    MountError::Other(if msg.is_empty() {
        "sshfs stopped without an error message.".into()
    } else {
        msg
    })
}

/// Starts sshfs and waits until the drive appears or sshfs gives up.
fn spawn_sshfs(
    server: &Server,
    known_hosts: &Path,
    secret: Option<&str>,
) -> Result<Child, MountError> {
    let bin = sshfs_win()
        .ok_or_else(|| MountError::Other("SSHFS-Win is not installed.".into()))?
        .with_file_name("sshfs.exe");
    let mut cmd = Command::new(bin);
    cyg_args(&mut cmd, sshfs_args(server, known_hosts));
    cmd.stdin(if secret.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| MountError::Other(format!("Could not start sshfs.exe: {e}")))?;
    end_with_app(&child);
    // The password goes through stdin, never onto a command line.
    if let (Some(secret), Some(mut stdin)) = (secret, child.stdin.take()) {
        let _ = stdin.write_all(format!("{secret}\n").as_bytes());
    }
    // Drain stderr on a thread so a chatty sshfs can never block on a full pipe.
    let stderr = child.stderr.take();
    let errors = thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Err(mount_error(&errors.join().unwrap_or_default())),
            Ok(None) if drive_in_use(&server.drive) => return Ok(child),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(200)),
            other => {
                stop(&mut child);
                return Err(MountError::Other(match other {
                    Err(e) => e.to_string(),
                    _ => format!("Timed out connecting to {}.", server.host),
                }));
            }
        }
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Disconnects a server. One that is still connecting is stopped by `finish_mount`.
fn unmount(state: &AppState, id: &str) {
    let mount = state.mounts.lock().ok().and_then(|mut m| m.remove(id));
    if let Some(Mount { drive, child: Some(mut child) }) = mount {
        stop(&mut child);
        announce_removed(&drive);
    }
}

/// Servers whose sshfs is still running; one that died (connection lost) is dropped.
fn mounted(state: &AppState) -> Vec<String> {
    let Ok(mut mounts) = state.mounts.lock() else {
        return Vec::new();
    };
    let mut gone = Vec::new();
    mounts.retain(|_, m| {
        let alive = match &mut m.child {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => true,
        };
        if !alive {
            gone.push(m.drive.clone());
        }
        alive
    });
    let ids = mounts
        .iter()
        .filter(|(_, m)| m.child.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    // The broadcast can wait for other apps, so not while holding the lock.
    drop(mounts);
    gone.iter().for_each(|drive| announce_removed(drive));
    ids
}

/// Tells Explorer a drive letter is gone, as `DefineDosDevice` does on a clean
/// unmount. A killed sshfs never unmounts cleanly, so without this Explorer keeps
/// showing the drive crossed out under "Network locations".
#[cfg(windows)]
fn announce_removed(drive: &str) {
    use windows_sys::Win32::System::StationsAndDesktops::{
        BroadcastSystemMessageW, BSF_FORCEIFHUNG, BSF_NOHANG, BSF_NOTIMEOUTIFNOTHUNG,
        BSM_APPLICATIONS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DBTF_NET, DBT_DEVICEREMOVECOMPLETE, DBT_DEVTYP_VOLUME, DEV_BROADCAST_VOLUME,
        WM_DEVICECHANGE,
    };
    let Some(index) = drive_index(drive) else {
        return;
    };
    let volume = DEV_BROADCAST_VOLUME {
        dbcv_size: std::mem::size_of::<DEV_BROADCAST_VOLUME>() as u32,
        dbcv_devicetype: DBT_DEVTYP_VOLUME,
        dbcv_reserved: 0,
        dbcv_unitmask: 1 << index,
        dbcv_flags: DBTF_NET,
    };
    let mut recipients = BSM_APPLICATIONS;
    unsafe {
        BroadcastSystemMessageW(
            BSF_FORCEIFHUNG | BSF_NOHANG | BSF_NOTIMEOUTIFNOTHUNG,
            &mut recipients,
            WM_DEVICECHANGE,
            DBT_DEVICEREMOVECOMPLETE as usize,
            &volume as *const _ as isize,
        )
    };
}

#[cfg(not(windows))]
fn announce_removed(_drive: &str) {}

/// 0 for A through 25 for Z.
fn drive_index(drive: &str) -> Option<u32> {
    match drive.as_bytes() {
        [c] if c.is_ascii_alphabetic() => Some(u32::from(c.to_ascii_uppercase() - b'A')),
        _ => None,
    }
}

/* ------------------------------------------------------------------ */
/* Window and tray                                                    */
/* ------------------------------------------------------------------ */

const WINDOW_SIZE: LogicalSize<f64> = LogicalSize::new(420.0, 660.0);

/// The bottom right corner of the work area (the screen without the taskbar),
/// lower than usual if the screen is too small.
fn popover_rect(
    area: &PhysicalRect<i32, u32>,
    scale: f64,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    const GAP: u32 = 12;
    let mut size: PhysicalSize<u32> = WINDOW_SIZE.to_physical(scale);
    size.height = size.height.min(area.size.height.saturating_sub(GAP));
    let x = area.position.x + area.size.width as i32 - (size.width + GAP) as i32;
    let y = area.position.y + area.size.height as i32 - (size.height + GAP) as i32;
    (PhysicalPosition::new(x, y), size)
}

fn position_bottom_right(win: &WebviewWindow) {
    let monitor = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten());
    if let Some(m) = monitor {
        let (position, size) = popover_rect(m.work_area(), m.scale_factor());
        let _ = win.set_size(size);
        let _ = win.set_position(position);
    }
}

fn show_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        position_bottom_right(&win);
        let _ = win.show();
        let _ = win.set_focus();
    }
}

/// When the window last hid because it lost the focus.
static FOCUS_LOST: Mutex<Option<Instant>> = Mutex::new(None);

fn toggle_window(app: &AppHandle) {
    // Clicking the tray icon takes the focus, which has just hidden an open window:
    // the click meant "close", so do not open it again.
    // shortcut: a tray click held longer than 300 ms reopens it, track button-down if that annoys.
    let just_hidden = FOCUS_LOST
        .lock()
        .is_ok_and(|t| t.is_some_and(|t| t.elapsed() < Duration::from_millis(300)));

    if let Some(win) = app.get_webview_window("main") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
        } else if !just_hidden {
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
            if let Ok(mut t) = FOCUS_LOST.lock() {
                *t = Some(Instant::now());
            }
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
        mounted: mounted(state),
        deps: deps(),
        autostart: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

// `(async)` runs these on a worker thread; plain commands run on the UI thread
// and would freeze the window while sshfs waits on an unreachable host.
#[tauri::command(async)]
fn bootstrap(app: AppHandle, state: State<'_, AppState>) -> Bootstrap {
    snapshot(&app, &state)
}

#[tauri::command(async)]
fn save_server(
    app: AppHandle,
    state: State<'_, AppState>,
    server: Server,
    secret: String,
) -> Result<Bootstrap, String> {
    store_server(&state, server, &secret)?;
    Ok(snapshot(&app, &state))
}

/// Adds or updates a server. An empty `secret` keeps the stored password.
fn store_server(state: &AppState, mut server: Server, secret: &str) -> Result<(), String> {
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
    if drive_index(&server.drive).is_none() {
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
    let id = server.id.clone();
    let uses_key = server.auth == "key";

    mounted(state); // drops a connection that has died, so it cannot block the edit
    let mut list = state.servers.lock().map_err(|e| e.to_string())?;
    if let Some(m) = state.mounts.lock().map_err(|e| e.to_string())?.get(&id) {
        if m.drive != server.drive {
            return Err("Disconnect this server before changing its drive letter.".into());
        }
    }

    // The list changes last: after a failed save, a retry must not add the server twice.
    if !uses_key && !secret.is_empty() {
        cred_set(&id, secret)?;
    }
    let mut next = list.clone();
    let known = next.iter().position(|s| s.id == id);
    match known {
        Some(i) => next[i] = server,
        None => next.push(server),
    }
    if let Err(e) = persist(state, &next) {
        if known.is_none() {
            cred_delete(&id);
        }
        return Err(e);
    }
    *list = next;
    if uses_key {
        cred_delete(&id);
    }
    Ok(())
}

#[tauri::command(async)]
fn delete_server(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Bootstrap, String> {
    remove_server(&state, &id)?;
    Ok(snapshot(&app, &state))
}

fn remove_server(state: &AppState, id: &str) -> Result<(), String> {
    {
        let mut list = state.servers.lock().map_err(|e| e.to_string())?;
        let mut next = list.clone();
        next.retain(|s| s.id != id);
        persist(state, &next)?;
        *list = next;
    }
    unmount(state, id);
    cred_delete(id);
    if let Ok(mut pending) = state.pending_keys.lock() {
        pending.remove(id);
    }
    Ok(())
}

fn find_server(servers: &[Server], id: &str) -> Result<Server, String> {
    servers
        .iter()
        .find(|s| s.id == id)
        .cloned()
        .ok_or_else(|| "Server not found.".to_string())
}

/// Claims the server's drive letter before connecting, so nothing else can take it
/// and a delete or edit during the connection is noticed.
fn reserve(state: &AppState, id: &str) -> Result<Server, String> {
    let servers = state.servers.lock().map_err(|e| e.to_string())?;
    let server = find_server(&servers, id)?;
    if server.drive.trim().is_empty() {
        return Err("No drive letter selected.".into());
    }
    let mut mounts = state.mounts.lock().map_err(|e| e.to_string())?;
    if mounts.contains_key(id) {
        return Err("This server is already connected or connecting.".into());
    }
    if drive_in_use(&server.drive) || mounts.values().any(|m| m.drive == server.drive) {
        return Err(format!(
            "Drive {}: is already in use. Please choose another letter.",
            server.drive
        ));
    }
    mounts.insert(id.to_string(), Mount { drive: server.drive.clone(), child: None });
    Ok(server)
}

fn connect(state: &AppState, server: &Server) -> Result<Child, MountError> {
    if !winfsp_installed() {
        return Err(MountError::Other("WinFsp is not installed.".into()));
    }
    let secret = if server.auth == "password" {
        Some(cred_get(&server.id).ok_or_else(|| {
            MountError::Other(
                "No password stored for this server. Edit it and enter the password.".into(),
            )
        })?)
    } else {
        None
    };
    spawn_sshfs(server, &known_hosts_path(state), secret.as_deref())
}

/// Records the running sshfs, or stops it if the server was deleted while connecting.
fn finish_mount(state: &AppState, server: &Server, mut child: Child) -> Result<(), String> {
    if let Some(m) = state.mounts.lock().map_err(|e| e.to_string())?.get_mut(&server.id) {
        m.child = Some(child);
        return Ok(());
    }
    stop(&mut child);
    announce_removed(&server.drive);
    Err("The server was deleted while connecting.".into())
}

/// Mounts only over a host key the user confirmed; otherwise asks for one.
fn do_mount(app: &AppHandle, state: &AppState, id: &str) -> Result<MountOutcome, String> {
    let server = reserve(state, id)?;
    let error = match connect(state, &server) {
        Ok(child) => {
            finish_mount(state, &server, child)?;
            return Ok(MountOutcome::Done(snapshot(app, state)));
        }
        Err(e) => e,
    };
    unmount(state, id); // gives the letter back
    match error {
        // ssh checks the key before any credential is sent; ask the user.
        MountError::HostKey { changed } => {
            host_key_prompt(state, &server, changed).map(MountOutcome::Trust)
        }
        MountError::Other(msg) => Err(msg),
    }
}

#[tauri::command(async)]
fn mount_server(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<MountOutcome, String> {
    do_mount(&app, &state, &id)
}

/// Pins the host key the user just confirmed, then mounts.
#[tauri::command(async)]
fn trust_host_key(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<MountOutcome, String> {
    let server = find_server(&state.servers.lock().map_err(|e| e.to_string())?, &id)?;
    let (pattern, lines) = state
        .pending_keys
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id)
        .ok_or_else(|| "No host key is waiting for confirmation.".to_string())?;
    if pattern != host_pattern(&server) {
        return Err("The server was changed. Please connect again.".into());
    }
    let path = known_hosts_path(&state);
    let current = fs::read_to_string(&path).unwrap_or_default();
    write_atomic(&path, &replace_known(&current, &lines))?;
    do_mount(&app, &state, &id)
}

#[tauri::command(async)]
fn unmount_server(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Bootstrap, String> {
    unmount(&state, &id);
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

/// Runs an installer as administrator and passes on its exit code. A declined
/// UAC prompt throws, which ends PowerShell with code 1.
fn install_script(msi: &Path) -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $p = Start-Process -FilePath msiexec.exe -ArgumentList '/i \"{}\" /qn /norestart' -Verb RunAs -Wait -PassThru; \
         exit $p.ExitCode",
        msi.display().to_string().replace('\'', "''")
    )
}

#[tauri::command(async)]
fn install_deps(app: AppHandle) -> Result<(), String> {
    let deps = app.path().resource_dir().map_err(|e| e.to_string())?.join("deps");
    for (name, installed) in [
        ("winfsp.msi", winfsp_installed()),
        ("sshfs-win.msi", sshfs_win().is_some()),
    ] {
        if installed {
            continue;
        }
        let msi = deps.join(name);
        if !msi.exists() {
            return Err(format!(
                "{name} was not found. Please install WinFsp and SSHFS-Win manually."
            ));
        }
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"]);
        cmd.arg(install_script(&msi));
        hide_console(&mut cmd);
        let status = cmd
            .status()
            .map_err(|e| format!("Starting installation: {e}"))?;
        match status.code() {
            Some(0 | 3010) => {} // 3010: installed, Windows wants a restart
            Some(1 | 1602) => return Err(format!("Installation of {name} was cancelled.")),
            code => {
                return Err(format!(
                    "Installation of {name} failed (code {}).",
                    code.unwrap_or(-1)
                ))
            }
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
        // Must be the first plugin. A second copy would have its own server list and
        // overwrite this one's, so starting MountNya again only opens the window.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_window(app)))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![]),
        ))
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            save_server,
            delete_server,
            mount_server,
            trust_host_key,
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
            let (servers, config_locked) = load_servers(&config_path);
            let empty = servers.is_empty();

            // If the last run was killed (update, crash), Explorer still shows its drives.
            let stale: Vec<String> = servers
                .iter()
                .map(|s| s.drive.clone())
                .filter(|d| !drive_in_use(d))
                .collect();
            thread::spawn(move || stale.iter().for_each(|d| announce_removed(d)));

            app.manage(AppState {
                servers: Mutex::new(servers),
                config_path,
                config_locked,
                mounts: Mutex::new(HashMap::new()),
                pending_keys: Mutex::new(HashMap::new()),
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
            .inner_size(WINDOW_SIZE.width, WINDOW_SIZE.height)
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
        .build(tauri::generate_context!())
        .expect("MountNya failed to start")
        .run(|app, event| {
            // The drives live in our sshfs processes: unmount them on quit
            // instead of leaving orphans no later run can disconnect.
            if let (tauri::RunEvent::Exit, Some(state)) = (event, app.try_state::<AppState>()) {
                let ids: Vec<String> = state
                    .mounts
                    .lock()
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                for id in ids {
                    unmount(&state, &id);
                }
            }
        });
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

    fn test_dir() -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("test-{}", new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state_with(servers: Vec<Server>) -> AppState {
        AppState {
            servers: Mutex::new(servers),
            config_path: test_dir().join("servers.json"),
            config_locked: false,
            mounts: Mutex::new(HashMap::new()),
            pending_keys: Mutex::new(HashMap::new()),
        }
    }

    fn clean_up(state: &AppState) {
        let _ = fs::remove_dir_all(state.config_path.parent().unwrap());
    }

    /// Two servers that share a free drive letter.
    fn two_on_one_letter() -> (Server, Server) {
        let used = used_drives();
        let free = ('A'..='Z').rev().map(String::from).find(|l| !used.contains(l)).unwrap();
        let on = |id: &str| Server { id: id.into(), drive: free.clone(), ..server("key", "") };
        (on("test-a"), on("test-b"))
    }

    /// Stands in for a running sshfs.
    fn long_process() -> Child {
        let mut cmd = Command::new("ping");
        cmd.args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null());
        cmd.spawn().unwrap()
    }

    #[test]
    fn unreadable_config_is_kept_not_overwritten() {
        let dir = test_dir();
        let path = dir.join("servers.json");
        assert!(matches!(load_servers(&path), (s, false) if s.is_empty()));
        // Broken JSON, and an umlaut saved in the old Windows encoding.
        for raw in [&b"{broken"[..], &b"[{\"name\":\"B\xfcro\"}]"[..]] {
            fs::write(&path, raw).unwrap();
            assert!(matches!(load_servers(&path), (s, false) if s.is_empty()));
            assert!(!path.exists());
            assert_eq!(fs::read(dir.join("servers.json.bad")).unwrap(), raw);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_config_is_never_overwritten() {
        let state = AppState { config_locked: true, ..state_with(Vec::new()) };
        fs::write(&state.config_path, "original").unwrap();
        assert!(store_server(&state, server("key", ""), "").is_err());
        assert!(state.servers.lock().unwrap().is_empty());
        assert_eq!(fs::read_to_string(&state.config_path).unwrap(), "original");
        clean_up(&state);
    }

    // Uses the real Credential Manager under a unique id and removes the entry again.
    #[test]
    fn editing_keeps_the_password_until_the_server_uses_a_key() {
        let state = state_with(Vec::new());
        let id = format!("test-{}", new_id());
        let edit = |auth: &str, name: &str, secret: &str| {
            let s = Server { id: id.clone(), name: name.into(), ..server(auth, "") };
            store_server(&state, s, secret).unwrap();
            cred_get(&id)
        };
        let stored = edit("password", "A", "test-only");
        let renamed = edit("password", "B", "");
        let with_key = edit("key", "B", "");
        cred_delete(&id);
        clean_up(&state);
        assert_eq!(stored.as_deref(), Some("test-only"));
        assert_eq!(renamed.as_deref(), Some("test-only"));
        assert_eq!(with_key, None);
        assert_eq!(state.servers.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_shared_letter_never_mixes_up_two_servers() {
        let (a, b) = two_on_one_letter();
        let state = state_with(vec![a.clone(), b.clone()]);
        reserve(&state, &a.id).unwrap();
        assert!(reserve(&state, &a.id).is_err());
        assert!(reserve(&state, &b.id).is_err());
        assert!(mounted(&state).is_empty()); // still connecting
        finish_mount(&state, &a, long_process()).unwrap();
        assert_eq!(mounted(&state), [a.id.as_str()]);

        let moved = Server { drive: "C".into(), ..a.clone() };
        assert!(store_server(&state, moved, "").is_err());

        remove_server(&state, &b.id).unwrap();
        assert_eq!(mounted(&state), [a.id.as_str()]);
        unmount(&state, &a.id);
        assert!(mounted(&state).is_empty());
        clean_up(&state);
    }

    #[test]
    fn deleting_while_connecting_leaves_no_drive() {
        let (a, _) = two_on_one_letter();
        let state = state_with(vec![a.clone()]);
        let server = reserve(&state, &a.id).unwrap();
        remove_server(&state, &a.id).unwrap();
        assert!(finish_mount(&state, &server, long_process()).is_err());
        assert!(state.mounts.lock().unwrap().is_empty());
        clean_up(&state);
    }

    #[test]
    fn window_fits_the_screen_above_the_taskbar() {
        let area = |w, h| PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(w, h),
        };
        let (pos, size) = popover_rect(&area(1920, 1032), 1.0);
        assert_eq!((pos.x, pos.y, size.width, size.height), (1488, 360, 420, 660));
        // 1080p at 175 %: 1155 px would not fit.
        let (pos, size) = popover_rect(&area(1920, 996), 1.75);
        assert_eq!((pos.y, size.height), (0, 984));
    }

    #[test]
    fn installer_path_is_quoted_for_powershell() {
        let script = install_script(Path::new(r"C:\It's here\winfsp.msi"));
        assert!(script.contains(r#"'/i "C:\It''s here\winfsp.msi" /qn /norestart'"#), "{script}");
    }

    #[test]
    fn drive_letters_map_to_unit_mask_bits() {
        assert_eq!(drive_index("A"), Some(0));
        assert_eq!(drive_index("q"), Some(16));
        assert_eq!(drive_index("Z"), Some(25));
        assert_eq!(drive_index("Q:"), None);
        assert_eq!(drive_index(""), None);
    }

    #[test]
    fn ids_are_unique() {
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn sshfs_remote_spec() {
        assert_eq!(remote_for(&server("password", "")), "u@example.com:");
        assert_eq!(remote_for(&server("key", "~/docs/")), "u@example.com:docs");
        assert_eq!(remote_for(&server("key", "/var/www")), "u@example.com:/var/www");
        assert_eq!(remote_for(&server("key", "/")), "u@example.com:/");
    }

    #[test]
    fn sshfs_checks_host_keys_and_keeps_password_off_command_line() {
        let args = sshfs_args(&server("password", "/srv"), Path::new(r"C:\Users\A, B\known_hosts"));
        assert!(args.contains(&"-oStrictHostKeyChecking=yes".to_string()));
        assert!(args.contains(&r#"-oUserKnownHostsFile="C:/Users/A\, B/known_hosts""#.to_string()));
        assert!(args.contains(&"-opassword_stdin".to_string()));
        assert!(args.contains(&"-oServerAliveInterval=15".to_string()));
        assert!(args.contains(&r"--VolumePrefix=\sshfs.r\u@example.com!2222\srv".to_string()));
        assert!(!args.iter().any(|a| a.contains("StrictHostKeyChecking=no")));
        assert_eq!(&args[args.len() - 2..], ["u@example.com:/srv", "W:"]);
    }

    #[test]
    fn known_hosts_matching_and_replacing() {
        let mut s = server("key", "");
        assert_eq!(host_pattern(&s), "[example.com]:2222");
        s.port = 22;
        s.host = "Example.COM".into();
        assert_eq!(host_pattern(&s), "example.com");

        let file = "example.com ssh-ed25519 OLD\n[example.com]:2222 ssh-rsa OTHER\n\n";
        assert_eq!(
            replace_known(file, "example.com ssh-ed25519 NEW\n"),
            "[example.com]:2222 ssh-rsa OTHER\n\nexample.com ssh-ed25519 NEW\n"
        );
    }

    #[test]
    fn cygwin_quoting() {
        assert_eq!(cyg_quote("a b"), r#""a b""#);
        assert_eq!(cyg_quote(r#"-oX="C:/a b""#), r#""-oX=""C:/a b""""#);
        assert_eq!(cyg_quote(r"\sshfs\x\"), r#""\sshfs\x"\"#);
        assert_eq!(cyg_quote("it's"), r#""it's""#);
    }

    #[test]
    fn parses_fingerprint_from_ssh_log() {
        let log = "debug1: kex: algorithm: curve25519-sha256\r\ndebug1: Server host key: ssh-ed25519 SHA256:abc123\r\n";
        assert_eq!(fingerprint(log).as_deref(), Some("ssh-ed25519 SHA256:abc123"));
        assert_eq!(fingerprint("ssh: connect to host h port 22: Connection refused"), None);
    }

    #[test]
    fn host_key_failure_is_recognised() {
        assert!(matches!(
            mount_error("Host key for h has changed and you have requested strict checking.\r\nHost key verification failed.\r\n"),
            MountError::HostKey { changed: true }
        ));
        assert!(matches!(
            mount_error("No ECDSA host key is known for 192.168.0.2 and you have requested strict checking.\r\nHost key verification failed.\r\n"),
            MountError::HostKey { changed: false }
        ));
        assert!(matches!(
            mount_error("read: Connection reset by peer\n"),
            MountError::Other(m) if m == "read: Connection reset by peer"
        ));
    }
}

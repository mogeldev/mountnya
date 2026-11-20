# MountNya

SSH servers as Windows drive letters. Tauri v2 tray app on top of SSHFS-Win + WinFsp.

## Install

Get the installer from [Releases](https://github.com/mogeldev/mountnya/releases). It bundles WinFsp and SSHFS-Win and is unsigned, so SmartScreen will warn.

## Build

```powershell
cd app
powershell -File scripts/fetch-deps.ps1   # downloads the WinFsp/SSHFS-Win MSIs (gitignored)
npm install
npx tauri build
cd src-tauri; cargo test
```

## Usage notes

- Remote path: empty or `~` is the home folder, `/` is the server root, `~/x` and `/x` are subfolders.
- Login is a password or the default SSH key (`~/.ssh`, no passphrase).
- Passwords are stored in Windows Credential Manager, never in `servers.json`. When mounting, the password is passed to `net use` and is briefly visible on its command line.
- A broken `servers.json` is kept as `servers.json.bad` instead of being overwritten.
- Dev env vars: `MOUNTNYA_CONFIG_DIR`, `MOUNTNYA_WEBVIEW_DIR`, `MOUNTNYA_NO_AUTOHIDE`, `MOUNTNYA_SHOW_ON_START`.

## Assets

`app/scripts/slice-icons.py` cuts the sheets in `assets/source/` into the drive icons, mascots and app icon. Mascot prompts: [docs/mascots.md](docs/mascots.md).

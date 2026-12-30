# MountNya

[![Build Status](https://github.com/mogeldev/mountnya/actions/workflows/build.yml/badge.svg)](https://github.com/mogeldev/mountnya/actions/workflows/build.yml)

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

The version number is set in `app/src-tauri/Cargo.toml` only.

## Usage notes

- Remote path: empty or `~` is the home folder, `/` is the server root, `~/x` and `/x` are subfolders.
- Login is a password or the default SSH key (`~/.ssh`, no passphrase).
- Passwords are stored in Windows Credential Manager, never in `servers.json`. When mounting, the password goes to `sshfs.exe` on stdin, never on a command line.
- Each drive is an `sshfs.exe` process started by MountNya with host key checking on. On the first connection the app shows the server's key fingerprint and only connects after you confirm it; the key is kept in `known_hosts` next to `servers.json`. If the key changes later, nothing is sent and a warning asks whether to trust the new key.
- Quitting MountNya disconnects its drives. Starting it again while it runs only opens its window.
- An unreadable `servers.json` is kept as `servers.json.bad` instead of being overwritten.
- Dev env vars: `MOUNTNYA_CONFIG_DIR`, `MOUNTNYA_WEBVIEW_DIR`, `MOUNTNYA_NO_AUTOHIDE`, `MOUNTNYA_SHOW_ON_START`.

## Assets

`app/scripts/slice-icons.py` cuts the sheets in `assets/source/` into the drive icons, mascots and app icon. Mascot prompts: [docs/mascots.md](docs/mascots.md).

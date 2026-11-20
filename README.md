# MountNya

SSH servers as Windows drive letters. Tauri v2 tray app on top of SSHFS-Win + WinFsp.

## Install

Get the installer from [Releases](https://github.com/mogeldev/mountnya/releases). It bundles WinFsp and SSHFS-Win and is unsigned, so SmartScreen will warn.

## Build

```powershell
cd app
npm install
npx tauri build
cd src-tauri; cargo test
```

## Notes

- Mount uses `net use X: \\sshfs…`. Key auth (`sshfs.k`) only works with keys without a passphrase.
- Passwords live in Windows Credential Manager, never in `servers.json`.
- Dev env vars: `MOUNTNYA_CONFIG_DIR`, `MOUNTNYA_WEBVIEW_DIR`, `MOUNTNYA_NO_AUTOHIDE`, `MOUNTNYA_SHOW_ON_START`.
- Mascot prompts: [docs/mascots.md](docs/mascots.md).

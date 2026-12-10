# RustGram

A native Windows Telegram desktop client written in Rust with Slint. It uses `vaegram` 0.3.0 for MTProto, SQLCipher for encrypted local storage, and native Rust UI rendering without a webview.

## Requirements

- Windows 10/11.
- A current stable Rust MSVC toolchain and Visual Studio Build Tools with **Desktop development with C++**.
- FFmpeg and ffprobe on `PATH` for media inspection, compression, and voice/round-video conversion.
- Your own Telegram application API ID/hash and an existing Telegram account.
- Network access once to download the ntgcalls shared libraries.

## Setup

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/setup-ntgcalls.ps1
```

This installs `ntgcalls.dll` under `.ntgcalls/`. The Cargo build copies it beside the executable and its test harness.

## Run

```powershell
$env:TELEGRAM_API_ID = "YOUR_NUMERIC_API_ID"
$env:TELEGRAM_API_HASH = "YOUR_32_CHARACTER_API_HASH"
cargo run --manifest-path src-tauri/Cargo.toml
```

The backend reads the credentials at runtime; they are not compiled into the binary. Enter your phone number, the Telegram code, and your two-step password if requested. Saved sessions are restored on later launches.

## Build

```powershell
cargo build --release --manifest-path src-tauri/Cargo.toml
```

## Migration status

The application shell is now native Rust/Slint; Tauri, WebView2, React, TypeScript, and Vite have been removed from the build.

Implemented in the native shell:

- Encrypted local database bootstrap and Telegram session startup.
- Phone/code/two-step login and saved-session checks.
- Chat list, message history loading, text message sending, single-file attachments, replies, edits, deletion, and global message search.
- ntgcalls dynamic loading for the call backend.

Still being ported from the previous UI:

- Media, polls, search, groups, privacy, appearance, calls, and settings screens.
- Installer packaging and full live acceptance.

Slint has an open bidirectional-text editing limitation (`slint-ui/slint#7841`); Arabic RTL composition is therefore not complete until Slint fixes cursor placement.

## Project structure

```text
src-tauri/
  main.rs                  Native entry point and login window wiring
  ui/app.slint             Slint interface
  telegram/                Telegram backend
  local_data/              Encrypted storage and settings
native/
  native-host/             Backend event and state bridge
  native-macros/           No-op command attribute for retained backend functions
scripts/setup-ntgcalls.ps1 Downloads the ntgcalls shared DLL
```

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
cargo run --manifest-path src-tauri/Cargo.toml
```

RustGram asks for the API ID and API HASH before the phone number. The credentials are not compiled into the binary and are not persisted between launches; TELEGRAM_API_ID and TELEGRAM_API_HASH, when set, prefill the fields. Enter your phone number, the Telegram code, and your two-step password if requested. Saved sessions are restored on later launches.

## Build

```powershell
cargo build --release --manifest-path src-tauri/Cargo.toml
```

The `libsqlite3-sys` SQLCipher feature statically links OpenSSL. This repo is configured to use a prebuilt OpenSSL 3.6.3 under `.openssl/` (set via `.cargo/config.toml`), which avoids rebuilding OpenSSL from source — that build needs a full Perl with core modules (e.g. Strawberry Perl) that is not present by default.

- `.openssl/` is git-ignored. If it is missing, one of:
  - copy a static OpenSSL install (with `lib/libssl.lib` and `lib/libcrypto.lib`) into `.openssl/`, or
  - install Strawberry Perl and delete the `OPENSSL_*` entries from `.cargo/config.toml` to rebuild from source.

## Migration status

The application shell is now native Rust/Slint; Tauri, WebView2, React, TypeScript, and Vite have been removed from the build.

Implemented in the native shell:

- Encrypted local database bootstrap and Telegram session startup.
- Phone/code/two-step login and saved-session checks.
- Chat list with local folder tabs, message history loading, text message sending, single-file attachments, replies, edits, deletion, and global message search.
- Rich message rendering: Telegram formatting entities (bold, italic, underline, strikethrough, code, pre, links) rendered with Slint's native `StyledText` — no webview — plus date separators, reaction chips, outgoing delivery checks, and live typing/connection state.
- Photo thumbnails in message bubbles: cached photos are read from the encrypted store, decoded, downscaled (360px) and rendered natively through `slint::Image`.
- Stickers render as transparent, contained images; static WebP "animations" are detected and shown as stickers. Media previews use a local-only metadata lookup so rendering never blocks on the network.
- Appearance is now applied at startup and live: theme (light/dark/system), accent (blue/teal/rose/amber), UI font, and interface scale drive the native Slint palette instead of a hardcoded global. "System" follows the Windows default app mode (`AppsUseLightTheme`, with a DWM accent fallback). Quick theme/accent controls sit in the sidebar, and the choice persists through the encrypted `AppearanceState` store.
- An Appearance settings panel also applies bubble shape (rounded/square), chat font family and size, a global wallpaper tint (none/aurora/dusk/paper/dots/grid), and the app icon pack (classic/emerald/amber); all persist. The language picker stores the locale (English/Arabic) but the UI text is still English-only — full Arabic RTL is not wired yet. Icon packs set the window/taskbar icon through `WM_SETICON` on RustGram's own window (discovered by process id), since Slint exposes no runtime icon API.
- Older-history loading through a load/retry control; live refreshes retain loaded history. Scroll updates follow the bottom only when already near it and preserve position when older messages are prepended.
- Conversation-scoped async results and in-memory composer recovery across chat switches. Failed sends retain text, reply/edit context, and staged attachment; composer drafts are not yet restored across app restarts.
- ntgcalls dynamic loading for the call backend.

Still being ported from the previous UI:

- Media, polls, search, groups, privacy, appearance, calls, and settings screens.
- Installer packaging and full live acceptance.

Slint has an open bidirectional-text editing limitation (`slint-ui/slint#7841`); Arabic RTL composition is therefore not complete until Slint fixes cursor placement.

Non-Latin scripts (Tamil, Hindi/Devanagari, Telugu, Bengali, etc.) render through system font fallback: on startup the app registers Nirmala UI as the fallback for Indic scripts (`register_script_fallbacks`). Typing works through the Windows IME in the composer; complex-script input behaviour ultimately depends on the OS IME and Slint's text input.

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

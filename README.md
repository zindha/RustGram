# RustGram

A native Windows Telegram desktop client written in Rust with Slint. It uses `vaegram` 0.3.0 for MTProto, SQLCipher for encrypted local storage, and native Rust UI rendering; the only webview use is an embedded WebView2 window (via `wry`) for bot mini-apps.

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

The application shell is now native Rust/Slint; Tauri, React, TypeScript, and Vite have been removed from the build. An embedded WebView2 window (via `wry`) remains only for bot mini-apps.

Implemented in the native shell:

- Encrypted local database bootstrap and Telegram session startup.
- Phone/code/two-step login and saved-session checks.
- Chat list with local folder tabs, message history loading, text message sending, multi-file attachments (albums of up to ten photos/videos/documents/audio, mixed selections sent sequentially), replies, edits, deletion, and global message search.
- Rich message rendering: Telegram formatting entities (bold, italic, underline, strikethrough, code, pre, links) rendered with Slint's native `StyledText` — no webview — plus date separators, reaction chips, outgoing delivery checks, and live typing/connection state.
- Photo thumbnails in message bubbles: cached photos are read from the encrypted store, decoded, downscaled (360px) and rendered natively through `slint::Image`.
- Stickers render as transparent, contained images; static WebP "animations" are detected and shown as stickers. Media previews use a local-only metadata lookup so rendering never blocks on the network.
- Appearance is now applied at startup and live: theme (light/dark/system), accent (blue/teal/rose/amber), UI font, and interface scale drive the native Slint palette instead of a hardcoded global. "System" follows the Windows default app mode (`AppsUseLightTheme`, with a DWM accent fallback). Quick theme/accent controls sit in the sidebar, and the choice persists through the encrypted `AppearanceState` store.
- An Appearance settings panel also applies bubble shape (rounded/square), chat font family and size, a global wallpaper tint (none/aurora/dusk/paper/dots/grid), and the app icon pack (classic/emerald/amber); all persist. The language picker stores the locale; choosing Arabic mirrors the whole UI right-to-left (sidebar on the right, messages flipped) while text and images stay upright, and the choice persists. The UI-chrome strings remain English until translated, and the message editor stays left-to-right (Slint bidirectional-text editing limitation, `slint-ui/slint#7841`). Icon packs set the window/taskbar icon through `WM_SETICON` on RustGram's own window (discovered by process id), since Slint exposes no runtime icon API.
- Older-history loading through a load/retry control; live refreshes retain loaded history. Scroll updates follow the bottom only when already near it and preserve position when older messages are prepended.
- Conversation-scoped async results and composer recovery across chat switches. Failed sends retain text, reply/edit context, and staged attachment; text/reply drafts also persist per chat in the encrypted store and restore on reopen.
- Experimental secret chats (testing only): select the lock beside the call buttons in a private conversation to start a text chat. The sidebar lock opens requests and active secret chats. The encrypted local database keeps keys, pending requests, peer identifiers, sequence counters and the newest 128 non-timed text messages per chat (sent and received combined). Up to 256 messages are visible in memory during a session. Drafts stay in memory and clear when the panel closes. Signing out or ending a chat removes its saved state and history. If a send is interrupted and delivery is uncertain, end the chat and start a new one to avoid reusing a sequence number. Interoperability with official Telegram clients is unverified.
- New secret chats automatically request key rotation after more than 100 messages (sent and received, including service messages) or more than seven days, once the key has been used to send a message. Rotation progress survives restart in encrypted storage. Older chats missing the original exchange parameters remain readable. Start a new secret chat from the private conversation to send again. Authenticated incoming deletion and clear-history requests remove messages from memory and encrypted storage without ending the chat.
- The self-destruct timer applies to future secret texts, files, voice notes and round videos. Either participant can change it. RustGram saves the setting but keeps timed messages in memory only, so restarting loses even unread timed messages. On Windows, incoming countdowns start when the unlocked chat is open in the foreground. Outgoing countdowns use Telegram read receipts. Each client controls its own copy; a missing receipt can delay expiry. Timed messages never count toward the 128 saved messages.
- Experimental missing-message recovery requests sequence gaps and buffers up to 128 incoming envelopes (8 MiB total) per chat. RustGram keeps the newest 128 unacknowledged outgoing envelopes per chat in memory only. Restarting loses both queues. If a peer requests a message RustGram can no longer resend, RustGram attempts to end the chat. Once Telegram confirms, RustGram removes the chat and its local history. Live recovery with official clients is unverified.
- In writable secret chats, select **Delete** on a sent or received text, then **Delete for both**. **Clear history** → **Clear for both** removes the entire history and keeps the chat open. RustGram commits local removal before sending the request. A network failure leaves the local copy deleted. The peer controls its own copy. Recovery sends a deletion instruction in place of a deleted, unacknowledged text.
- Experimental secret files: choose **Attach** and confirm a single file (1 byte to 2 GiB; larger files use Telegram's big-file upload). Photos, audio and video are sent as documents. The current timer applies to new attachments, voice notes and round videos. **Save As** downloads to a new filename without opening it, decrypting in parts to keep memory bounded. Treat downloads as untrusted: the legacy key fingerprint does not authenticate the file contents. Access ends on restart, deletion or removal from session history. Saved files remain on disk. Unsupported media show as unavailable. Live file transfers with official clients are unverified.
- Experimental secret voice notes and round videos: choose the microphone or camera, record, then **Stop & send**. RustGram records through FFmpeg and sends Ogg/Opus audio or a 240x240 MP4 as an encrypted document; recording needs a microphone (camera for round video) and FFmpeg. Playback with official clients is unverified.
- Experimental key visual ID and screenshot notices: ready chats show a four-emoji picture derived from the shared-key fingerprint; both clients see the same picture when they compare. On Windows, pressing PrintScreen in an open secret chat sends a screenshot notice to the peer; incoming notices appear above the history and are never saved.
- ntgcalls dynamic loading for the call backend.

Also implemented in the native shell:

- Polls: questions, options, vote bars, and quiz answers render in bubbles; single-choice polls vote on tap, multiple-choice polls collect a selection and submit with the Vote button, and a composer panel sends new polls (anonymous/public, multiple-choice, quiz with explanation). Your own selections are tracked for the session; vote counts persist server-side.
- Full-screen media viewer: photos and stickers open at up to 2560px (downloaded into the encrypted cache on demand) with prev/next through the open history; videos, video notes, and animations play in an FFmpeg-backed in-app player inside the viewer (play/pause, seek slider, time readout, mute), with the soundtrack decoded alongside when present.
- Privacy settings screen: per-key audience (Everyone / My contacts / Nobody) for all 14 Telegram privacy keys, ghost mode (hide read receipts, typing, online), proxy link management, and connection diagnostics.
- Tabbed Settings: Appearance (existing panel), Privacy, Profile (edit name/bio/username with availability check), and Data (account switching/logout, local-data retention, cache erasure, diagnostics). App lock: passcode with auto-lock delay and lock-on-minimize settings, a startup/unlock screen, and Lock now. The auto-lock delay is enforced against real system idle time (`GetLastInputInfo`), and lock-on-minimize locks the app when the window is minimized (edge-triggered, so unlocking while minimized does not re-lock).
- Music and voice playback: audio messages and voice notes get a Play button in the bubble and a persistent player bar (play/pause, seek, time, mute, prev/next through the chat's audio messages). Playback decodes media from the encrypted store to a temporary file, transcodes to WAV with FFmpeg, and plays through rodio; temporary playback files are deleted when playback stops or the conversation changes.
- Search: global message search (existing), chat-scoped search that loads message context around a hit, and contact search that opens the conversation.
- Calls: voice/video buttons in private chats, a call panel (answer/decline, mute, end, elapsed timer) driven by live `telegram://call` snapshots and the ntgcalls backend. The incoming-call listener and runtime are now created at sign-in so incoming calls are not dropped.
- Groups: a group panel for supergroups/channels/groups (details, member list with promote/demote/remove/ban/unban, invite links with create/revoke, join requests, slow mode, add members, leave), plus sidebar flows to create groups and channels and join by username or invite link.
- Chat organization: pin/mute/archive/favorite/mark-unread from the chat action bar, bulk multi-select with batch actions, custom categories (created/assigned/deleted from the Organize panel, shown as extra tabs), Telegram server folders as tabs, extra Favorites/Admin/Users tabs, and chat sorting (recent/name/unread-first).
- Message actions: quick reactions and tap-to-toggle reaction chips, forward picker, pin/unpin with pinned-state tracking, copy to clipboard, save-to-disk through the downloads manager, translate (language picker: en/ar/es/ru/de/fr/zh/ja/ko/it/pt) and voice transcription shown in an info bar, inline bot keyboards (callback buttons, URL/copy buttons), a bot-commands panel for bot chats, and welcome messages in the group panel.
- Sending options: silent send, scheduled messages (local time presets — RustGram must be running at the scheduled time; attachments, effects, and edits cannot be scheduled), send-when-online (server-side via Telegram's `schedule_date` sentinel for queued text), and Markdown formatting (toggle + B/I/code/link helpers) for text, captions, and edits. Composer drafts now persist per chat in the encrypted store and restore on reopen.
- Downloads manager: a Files panel listing downloads with progress, pause/resume/cancel, updated live from backend events.
- Chat media gallery (filterable, opens messages in the viewer/player) and a stickers/GIFs panel (search, sticker packs, favorites) that sends catalog media as attachments.
- Media download policies in Settings → Data (auto-download per type, metered allowance, size limit, photo/video quality), media-cache usage display and clearing, and per-chat custom wallpaper photos (set from the viewer, cleared from Organize).
- Contacts: a contacts panel (list, add by user ID, import by phone, blocked list with unblock) and user profiles (photo, bio, common chats, message/block/report/delete actions).
- Security settings: two-step verification management (enable/change/disable, recovery-email confirmation), active-session list with remote terminate (including terminate-others), and QR-code sign-in (from the login screen or Settings) with live status updates.
- Appearance extras: interface font and scale controls, sidebar density, read-check style (✓✓ text or symbols), chat counter toggle, reduced-motion and high-contrast modes, hidden-tab toggles, encrypted settings backup export/import, and shareable theme links.

- Rich message rendering: link previews, locations/venues, contact cards, and checklists (sendable from the composer; tasks toggle complete/incomplete via raw `messages.toggleTodoCompleted`) render as cards in bubbles, and rich-text blocks (headings, lists, quotes, tables, math, details) flatten to formatted text. Poll selections now persist across restarts (recorded locally, since the SDK drops the chosen flag), and polls can be extended or stopped from the bubble.
- Message effects: an Effects picker in the send-options row (fetched from Telegram) attaches a message effect to outgoing text messages.
- Desktop notifications: Windows toasts for incoming messages in other chats (respecting per-chat mute, the app lock, and a Settings toggle).
- Profile photo: change/remove from Settings → Profile.
- Stories: a stories tray above the chat list (upload via +, open a chat's stories in a viewer with prev/next, photos full-screen and videos playing via the FFmpeg decoder, marked viewed on open). Uploads use your current draft as the caption.
- Voice messages: record with the Mic button in the composer (WAV capture → Ogg/Opus → sent as a proper voice note with duration via the SDK's `send_voice`; if a send is already in progress the recording is staged as an attachment instead. Round-video recording is not supported).

- Fork-style privacy and productivity features: completed ghost mode (don't mark messages/stories read, read-on-interact after replying/reacting, per-chat ghost exemption from the chat action bar; typing is never sent and online suppression is not possible through the SDK), opt-in anti-recall (deleted messages are kept locally flagged and edited messages retain their last five texts, viewable via History), a streamer mode that hides all content behind a cover screen (sidebar button or Ctrl+Shift+S), bookmarks with a Saved panel, multi-select message actions (forward/copy/bookmark/delete), per-chat auto-translate (any two-letter language via Telegram's translator, applied to loaded and incoming messages), and an Original-quality toggle for video playback (up to 1080p instead of 854×480).
- Official-feature parity: inline bot queries (`@botname query` in the composer, results picker, sent via raw `SendInlineBotResult`), manual static/live location sending, paid-media cards (star price and blurred preview; locked media unlocks in place via a two-tap-confirmed `payments.getPaymentForm` → `payments.sendStarsForm` purchase with `inputInvoiceMessage`, then refreshes through `messages.getExtendedMedia`; already-purchased media opens in the viewer), gifts (browse ⭐ gifts from a user profile and send), story reactions, pin-to-profile, reply-as-message, and tappable link/location areas, call video (remote view plus self-preview PiP; I420 frames convert directly and H264/H265/VP8/VP9/AV1 frames decode through per-stream FFmpeg pipes, screen-share frames included) with a screen-share toggle, a media editor lite (photo rotate/flip/square-crop/brighten/draw strokes applied on send, video trim via FFmpeg when attaching), paste-to-send (Ctrl+V in the composer pastes clipboard files or PNG/DIB bitmaps — a single pasted photo opens the editor, other/multiple files attach), inline-result thumbnails (WebDocument URLs downloaded bounded, cached photo/document thumb bytes used directly), and mini apps (bot WebApp buttons and switch-inline buttons resolve through `messages.requestWebView` and open in an embedded WebView2 child window with session prolonging every 50s and an Open-in-browser fallback; user-profile buttons open the conversation).
- Account & Data: a storage report in Settings → Data (media cache by kind with protected bytes, plus total database/session file size), and one-click JSON export of the current chat's cached history (all pages, oldest-first).
- Platform (Windows integration): single-instance enforcement (a second launch forwards its `tg://` link and focuses the running window), opt-in `tg://`/`telegram://` protocol registration (a Settings button registers both schemes for the current executable; startup never overwrites an existing handler) with deep-link handling while running (`resolve?domain=` opens the user, `join?invite=`/t.me invite links join), launch-on-startup toggle (HKCU Run key), notification sound toggle (system alert sound with toasts), window position/size/maximized persistence across restarts, and an optional tray icon (dedicated Win32 tray thread: double-click/right-click menu to open or quit, unread-count tooltip, close-button minimizes to tray via Slint's close-request response instead of quitting).

Still outstanding:

Deferred (not implemented; each needs a live account and/or a design decision first):

- Secret chat large file transfers.
- Group video calls/voice chats (ntgcalls exposes `create_call`/`connect` group primitives and raw `phone.joinGroupCall` exists, but vaegram has no hand-written join/encryption-params/signaling methods, and the params relay cannot be verified without a live account).
- Full Arabic RTL *editing* (the layout now mirrors for Arabic, but the text-input caret/selection stays LTR in the message editor until Slint fixes bidirectional editing, `slint-ui/slint#7841`; UI-chrome translation to Arabic is also not done, so strings stay English).
- Local-Premium cosmetic spoofing (deliberately not implemented — it violates Telegram's API rules).

Blocked on environment:

- Full live acceptance with disposable Telegram test accounts (`TEST-A`/`TEST-B`) in an isolated Windows profile — see `docs/superpowers/specs/2026-12-06-plus-phase-0-live-runbook.md`.
- MSI upgrade test and GUI launch checks in a disposable Windows profile (the MSI builds; its payload verifies via administrative extraction, and a per-user install/uninstall smoke test passed on the development workstation — the installed exe hash matched the staged build and uninstall removed the install directory).

Non-Latin scripts (Tamil, Hindi/Devanagari, Telugu, Bengali, etc.) render through system font fallback: on startup the app registers Nirmala UI as the fallback for Indic scripts (`register_script_fallbacks`). Typing works through the Windows IME in the composer; complex-script input behaviour ultimately depends on the OS IME and Slint's text input.

## Packaging

Portable distribution: run `scripts\package-portable.ps1` (add `-SkipBuild` to reuse an existing release build, `-Jobs 1` on low-memory machines). It produces `dist\RustGram\` and `dist\RustGram-portable.zip` containing `rustgram.exe` with the ntgcalls shared DLLs beside it. Target machines also need FFmpeg/ffprobe on `PATH` (playback/editor/transcode) and the Microsoft Edge WebView2 runtime for in-app mini apps (standard on Windows 11).

Per-user MSI installer: after staging, run `scripts\build-msi.ps1` to produce `dist\RustGram.msi` (WiX Toolset v7; the script downloads and administratively extracts WiX if it is not on `PATH`, and passes `-acceptEula wix7` for the OSMF terms — note WiX v7's maintenance fee applies to revenue-generating use over US$10k/year). The MSI installs per-user to `%LOCALAPPDATA%\Programs\RustGram` with a Start Menu shortcut. The release profile (`[profile.release]` in `src-tauri/Cargo.toml`) builds at opt-level 2, with `-j 1` recommended on this machine (opt-level 3 crashes rustc in the large `windows` crate with `STATUS_STACK_BUFFER_OVERRUN`).

## Project structure

```text
src-tauri/
  ui/mod.rs                Binary entry point (main) and UI module tree
  ui/app.rs                Application wiring: window, login, chat, composer, settings handlers
  ui/handlers/            Feature callback registration split out of app.rs (groups, downloads, bookmarks, editor, export, paste, calls, outbox)
  ui/app.slint             Slint interface
  ui/appearance.rs         Theme palette resolution and application
  ui/playback.rs           Audio/video playback and voice recording
  ui/media_thumb.rs        Media preview decoding
  ui/tray.rs               Windows tray icon
  ui/platform.rs           OS helpers (theme, idle time, font fallbacks, app dirs)
  ui/deep_link.rs          tg:// / telegram:// / t.me link parsing
  telegram/                Telegram backend
  local_data/              Encrypted storage and settings
native/
  native-host/             Backend event and state bridge
  native-macros/           No-op command attribute for retained backend functions
scripts/setup-ntgcalls.ps1 Downloads the ntgcalls shared DLL
scripts/package-portable.ps1 Builds release and stages the portable zip
```

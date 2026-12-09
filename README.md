# RustGram

A Windows desktop starter built with Tauri 2, Rust, React, TypeScript, and Vite. The Rust process uses `vaegram` 0.3.0 to connect directly to Telegram through MTProto. The webview renders the UI and invokes scoped native commands; it never owns the Telegram client or credentials.

## Requirements

- Windows 10/11 with Microsoft Edge WebView2 Runtime.
- A current stable Rust MSVC toolchain, Visual Studio Build Tools with **Desktop development with C++**, and a Windows SDK.
- Node.js 22.12+ or a current supported LTS release, with npm.
- FFmpeg and ffprobe on `PATH`, with H.264, AAC, Opus, JPEG, and WebM support, for media inspection, compression, and recorded voice/round-video conversion. Restart the desktop app after installing them. They are not bundled into the installer.
- Windows x64 calls use `ntgcalls 4.0.0-beta07` (LGPL-3.0-only). Run `npm run setup:ntgcalls` once to download its shared Windows libraries; the native build uses that DLL so its bundled crypto does not collide with SQLCipher's OpenSSL. See `THIRD_PARTY_NOTICES.md`.
- Your own Telegram application API ID/hash and an existing Telegram user account.

## Run

Install JavaScript dependencies:

```powershell
npm install
npm run setup:ntgcalls
```

Set these variables in the PowerShell session that launches the app. Replace the example values with your own credentials locally; do not commit them:

```powershell
$env:TELEGRAM_API_ID = "YOUR_NUMERIC_API_ID"
$env:TELEGRAM_API_HASH = "YOUR_32_CHARACTER_API_HASH"
npm run tauri -- dev
```

The Rust backend reads the variables at runtime. `.env` files are **not** loaded automatically. A packaged executable also needs these environment variables in its launch environment. The API credentials are not compiled into the application or bundled into the installer.

Enter your phone number in international format, then the code Telegram delivers, then your two-step verification password if requested. The same account is restored from its saved session on subsequent launches. This starter signs into existing accounts; account registration is not implemented.

`npm run dev` alone opens only the frontend. Authentication and Telegram commands require the desktop application, not an ordinary browser tab.

## Build a Windows installer

```powershell
npm run tauri -- build
```

The NSIS installer is generated under `src-tauri/target/release/bundle/nsis/`. Windows signing credentials and distribution-specific installer settings are not included.

## Project structure

```text
src/
  api.ts                   Typed Tauri command bridge
  App.tsx                  Login, chats, and text-message composer
  main.tsx                 React entry point
  ChatHeader.tsx           Live typing and online indicators
  ConversationProvider.tsx Account-filtered events, connection state, and listener lifecycle
  MessageHistory.tsx       Paginated live messages, read state, and confirmed message actions
  hooks/useMessageWindow.ts Cache-first history and revision-safe reconciliation
  hooks/usePresence.ts     Timer-safe presence consumer
  styles.css               Desktop UI styling
src-tauri/
  Cargo.toml               Rust dependencies and explicit main.rs binary path
  main.rs                  Tauri bootstrap and command registration
  telegram.rs              Backend-owned client, auth state, and Telegram operations
  telegram/actions.rs      Account-routed forwarding and safe downloads
  telegram/cache.rs        Account-scoped SQLite cache, revisions, and deletion tombstones
  telegram/conversations.rs Cached bootstrap, server paging, and send/read orchestration
  telegram/folders.rs      Raw server dialog-filter mapping
  telegram/outbox.rs        Durable queue worker, account guards, and delivery/cache handoff
  telegram/outbox/store.rs  Transactional queue state, immutable identities, and recovery
  telegram/outbox/transport.rs Pinned raw sender and correlated acknowledgements
  telegram/updates.rs      Single ordered conversation/presence dispatcher and reconnect lifecycle
  build.rs                 Tauri build and command-permission generation
  tauri.conf.json          Window, Vite integration, CSP, and Windows bundling
  capabilities/main.json   Main-window-only command access
  permissions/telegram.toml
  icons/icon.ico
```

`src-tauri/main.rs` is intentional: the Cargo binary target explicitly points there rather than the conventional `src-tauri/src/main.rs`.

## Command interface

The React frontend imports `invoke` from `@tauri-apps/api/core`. Selected chat/account IDs cross the message-action commands as decimal strings so JavaScript never rounds them. Presence events use the requested numeric IDs; the header ignores IDs that are not safe JavaScript integers.

| Command | Arguments | Result |
| --- | --- | --- |
| `login` | `{ request: { action: "status" } }` | Current login status; restores a saved session |
| `login` | `{ request: { action: "phone", phone } }` | Requests a verification code |
| `login` | `{ request: { action: "code", code } }` | Signs in or requests a 2FA password |
| `login` | `{ request: { action: "password", password } }` | Completes 2FA |
| `begin_add_account` | No arguments | Creates a fresh pending login flow for another account; up to 10 signed-in accounts |
| `cancel_add_account` | No arguments | Discards the pending add-account login and its temporary encrypted session rows |
| `list_accounts` | No arguments | Signed-in accounts and the active one; phone numbers are not exposed |
| `switch_account` | `{ accountId }` | Makes an existing signed-in account active without stopping other accounts' workers |
| `logout` | `{ accountId }` | Revokes that Telegram session and removes it from the local account switcher |
| `start_qr_login` | No arguments | Starts QR login and returns a locally rendered QR SVG plus a flow ID |
| `cancel_qr_login` | No arguments | Cancels a pending QR login and removes its temporary encrypted session |
| `get_two_factor_status` | `{ accountId }` | Enabled state, hint, recovery-email pattern, and pending reset |
| `enable_two_factor` | `{ accountId, request: { password, hint?, email? } }` | Enables Telegram cloud-password 2FA; may require email confirmation |
| `change_two_factor` | `{ accountId, request: { currentPassword, newPassword, hint? } }` | Changes the cloud password |
| `disable_two_factor` | `{ accountId, request: { password } }` | Removes cloud-password 2FA |
| `confirm_two_factor_email` | `{ accountId, request: { code } }` | Confirms the recovery-email code |
| `list_active_sessions` | `{ accountId }` | Device, location, activity, current-session flag, and session IDs |
| `terminate_active_session` | `{ accountId, sessionId }` | Revokes one non-current session |
| `terminate_other_sessions` | `{ accountId }` | Revokes every session except the current one |
| `get_conversation_bootstrap` | No arguments | Saved session's cached account, or `null`; no network connection |
| `get_chats` | `{ accountId }` | Account-owned saved chat summaries |
| `refresh_chats` | `{ accountId }` | Streams main-list dialogs into SQLite, then returns cached summaries |
| `send_message` | `{ accountId, chatId, text, clientId, replyToId?, silent?, scheduleDate?, sendWhenOnline?, format? }` | Persisted `OutboxItem`; reply target and send options are immutable with the send identity, and enqueue is **not** delivery confirmation |
| `list_outbox` | `{ accountId }` | Account-owned durable queue states |
| `retry_outbox` | `{ accountId, clientId }` | Reschedules the same immutable send identity without bypassing a server wait |
| `cancel_outbox` | `{ accountId, clientId }` | Cancels only a definitely unsent queued/failed item; never unsends a message |
| `get_current_account_id` | No arguments | Verified Telegram user ID as a decimal string; registers local account metadata |
| `get_messages` | `{ accountId, chatId, beforeId }` | Saved message page; at most 50 rows, chronological order |
| `refresh_messages` | `{ accountId, chatId, beforeId }` | Authoritative server page committed to SQLite |
| `mark_chat_read` | `{ accountId, chatId, maxId }` | Marks through a positive message ID after an online server confirmation |
| `edit_message` | `{ accountId, chatId, messageId, text, format? }` | Edits an outgoing text message or caption, updates the cache, and emits a message event |
| `delete_message` | `{ accountId, chatId, messageId, forEveryone }` | For everyone calls Telegram then tombstones locally; for me tombstones locally without a server call |
| `get_pinned_message` | `{ accountId, chatId }` | Current pinned message or `null` |
| `set_message_pinned` | `{ accountId, chatId, messageId, pinned }` | Pins or unpins on Telegram |
| `list_pinned_messages` | `{ accountId, chatId }` | Server pinned messages for the pinned-message list |
| `search_messages` | `{ accountId, chatId?, query, limit }` | In-chat or global message search results |
| `get_message_context` | `{ accountId, chatId, messageId, limit }` | Messages around a jump target; does not move pagination cursors |
| `resolve_message_link` | `{ accountId, link }` | Resolves a supported t.me or tg:// message link |
| `set_message_reaction` | `{ accountId, chatId, messageId, emoji, active }` | Sets/clears the current account reaction and returns the updated message |
| `send_poll` | `{ accountId, chatId, question, options, anonymous, multiple }` | Sends a poll and caches its message |
| `vote_poll` | `{ accountId, chatId, messageId, options }` | Votes by option position and returns current results |
| `get_poll` | `{ accountId, chatId, messageId }` | Current poll results |
| `list_drafts` | `{ accountId }` | Encrypted local drafts with text, reply target, and update time |
| `save_draft` | `{ accountId, chatId, text, replyToId? }` | Upserts a nonempty encrypted draft; empty text deletes it |
| `delete_draft` | `{ accountId, chatId }` | Removes the encrypted local draft |
| `forward_without_author` | `{ accountId, fromChatId, messageId, toChatId }` | New message ID; raw MTProto always sets `drop_author` |
| `save_document_original` | `{ accountId, chatId, messageId, saveDir }` | Legacy blocking save; final absolute path with preserved filename |
| `start_document_download` | `{ accountId, chatId, messageId, saveDir }` | Starts a managed download and returns its DownloadItem |
| `list_downloads` | `{ accountId }` | Account-scoped saved download records and current progress |
| `cancel_download` | `{ accountId, downloadId }` | Cancels a queued/downloading/paused item and removes its partial file |
| `pause_download` | `{ accountId, downloadId }` | Pauses an active transfer, retaining its partial bytes while the app stays open |
| `retry_download` | `{ accountId, downloadId }` | Resumes a paused transfer, or retries a failed/cancelled/interrupted one with the same ID and destination |
| `stage_media` | `{ accountId, path, kind, quality }` | Imports a selected native file into encrypted media storage; quality conversion does not modify the source |
| `stage_media_bytes` | `{ accountId, name, mimeType, kind, quality, bytes }` | Legacy one-shot browser import; the UI uses the bounded staging commands below |
| `begin_media_stage` / `append_media_stage_chunk` / `finish_media_stage` / `cancel_media_stage` | `{ accountId, name, mimeType, kind, quality }` / `{ accountId, token, bytes }` / `{ accountId, token }` | Chunked clipboard/recording import (512 KiB chunks, 64 MiB total) without serializing one multi-megabyte number array |
| `queue_media` | `{ accountId, chatId, clientId, assetIds, caption, format, replyToId, silent }` | Persists one attachment or an album in the existing durable outbox; enqueue is not delivery |
| `get_message_media` / `cache_message_media` | `{ accountId, chatId, messageId, automatic? }` | Reads media details / loads encrypted media, with native permission and automatic-download policy enforcement |
| `get_media_gallery` | `{ accountId, chatId, filter, beforeId }` | Server-paginated shared photos, videos, files, and audio |
| `list_sticker_packs` / `search_media_catalog` | `{ accountId, kind?, query?, setId?, favorites? }` | Installed packs, stickers, recent/saved GIFs, search, and favorites |
| `cache_catalog_media` / `stage_catalog_media` / `set_media_favorite` | `{ accountId, item, favorite? }` | Validates Telegram catalog provenance before preview, attachment selection, or favorite changes |
| `get_media_settings` / `set_media_settings` | `{ accountId, settings? }` | Quality, automatic-download network/size/type rules, and local emoji appearance |
| `media_cache_usage` / `clear_media_cache` | `{ accountId }` | Encrypted disk allocation / removal of unreserved assets, preserving pending sends and wallpapers |
| `get_chat_wallpaper` / `set_chat_wallpaper` | `{ accountId, chatId, assetId? }` | Account-scoped wallpaper; protected media cannot become wallpaper |
| `read_media_chunk` | `{ accountId, assetId, offset, length }` | Decrypts an account-owned media window, at most 512 KiB, without exposing its native path |
| `get_local_data_settings` | `{ accountId }` | Account-scoped retention policy and Windows DPAPI/SQLCipher protection status |
| `set_local_data_retention` | `{ accountId, retention }` | Saves `keep_all`, `days_30`, `days_90`, or `days_365`; finite choices prune immediately |
| `clear_cached_history` | `{ accountId }` | Removes local cached message bodies and completed-send text, preserving unresolved sends and drafts |
| `get_telegram_folders` | `{ accountId }` | Server folders with camelCase flags and signed peer lists |
| `set_chat_pinned` | `{ accountId, chatId, pinned }` | Pins/unpins on Telegram and updates the encrypted chat cache |
| `set_chat_muted` | `{ accountId, chatId, muted, until? }` | Mutes forever or until a Unix time, or restores notifications |
| `set_chat_archived` | `{ accountId, chatId, archived }` | Archives/unarchives and updates the cache |
| `set_chat_favorite` | `{ accountId, chatId, favorite }` | Local favorite used by tabs and quick switching |
| `mark_chat_unread` | `{ accountId, chatId }` | Marks the chat unread on Telegram |
| `refresh_chat_notifications` | `{ accountId, chatId }` | Reads the server mute state into the local cache |
| `list_chat_categories` | `{ accountId }` | Account-scoped local categories and their chat IDs |
| `create_chat_category` | `{ accountId, name }` | Creates an encrypted local category |
| `delete_chat_category` | `{ accountId, categoryId }` | Deletes a category, not its chats |
| `assign_chat_category` | `{ accountId, categoryId, chatId, assigned }` | Adds/removes a cached chat from a local category |
| `init_updates` | `{ accountId }` | Schedules one account-aware supervisor after both frontend listeners are ready |
| `create_group` / `create_channel` | `{ accountId, title, userIds }` / `{ accountId, title, about, broadcast }` | Creates a basic group with initial users, or a broadcast channel/supergroup |
| `join_chat` / `leave_chat` | `{ accountId, target }` / `{ accountId, chatId }` | Joins a public username/link or invite hash; leaves a group/channel |
| `get_chat_details` / `set_chat_title` / `set_chat_description` / `set_chat_username` / `set_chat_slow_mode` / `set_chat_permissions` | Account/chat plus the changed field | Reads management details or updates title, description, public username, slow mode, and default member rights |
| `list_members` / `list_administrators` / `add_members` / `remove_member` | `{ accountId, chatId, query, filter, offset, limit }` etc. | Member search/filter/paging, admins, add with partial failures, removal |
| `promote_member` / `demote_member` / `restrict_member` / `ban_member` / `unban_member` | `{ accountId, chatId, userId, rights?, untilDate?, revokeMessages? }` | Administrator rights and restrictions; basic groups explicitly reject true bans |
| `get_primary_invite_link` / `get_invite_qr` / `list_invite_links` / `create_invite_link` / `revoke_invite_link` | Account/chat plus link options | Primary/additional links, locally rendered QR SVG, approval links, expiry, member cap, revoke |
| `list_join_requests` / `approve_join_request` / `approve_all_join_requests` / `decline_join_request` / `decline_all_join_requests` | Account/chat plus user | Reviews and resolves pending join requests |
| `list_forum_topics` / `create_forum_topic` / `edit_forum_topic` / `delete_forum_topic` | Account/chat plus topic fields | Forum topic management |
| `get_user_profile` / `get_my_profile` / `get_chat_profile` / `resolve_username` | `{ accountId, userId? }` | Profile details with account-scoped encrypted photo; chat profile is for private chats/users |
| `update_my_profile` / `set_my_username` / `check_username` | `{ accountId, firstName?, lastName?, bio? }` etc. | Own name, bio, username availability and change |
| `list_contacts` / `search_contacts` / `add_contact` / `delete_contacts` / `import_phone_contacts` | `{ accountId, userIds }` or explicit contact records | Contacts list/search, add/remove, and explicit phone import; never automatic address-book upload |
| `list_blocked` / `block_user` / `unblock_user` | `{ accountId, userId, offset?, limit? }` | Blocked-user list and changes |
| `report_user` / `report_chat` | `{ accountId, userId/chatId, reason }` | Explicit report reason: spam, violence, pornography, child abuse, or other |
| `get_account_privacy_setting` / `get_all_account_privacy_settings` / `set_account_privacy_setting` | `{ accountId, key, rules? }` | Telegram server privacy keys with allow/deny scopes, user/chat exceptions |
| `get_ghost_settings` / `set_ghost_settings` | `{ accountId, settings? }` | Local ghost preferences; read receipts can be suppressed by this client |
| `get_proxy_settings` / `set_proxy_settings` / `get_proxy_status` | `{ link? }` | App-wide SOCKS5/HTTP/MTProxy configuration and safe status; restart applies it |
| `get_connection_diagnostics` | `{ accountId }` | Connection state and safe proxy configuration |
| `get_app_lock_status` / `set_app_lock` / `disable_app_lock` / `unlock_app` / `lock_app` | `{ passcode?, autoLockSeconds?, lockOnMinimize? }` | Local PBKDF2 passcode, auto-lock, lock-on-minimize, and in-memory lock state |
| `get_appearance_settings` / `set_appearance_settings` | `{ settings? }` | Theme, accent, fonts/scaling, bubbles/checks, wallpapers, navigation, English/Arabic locale, motion/contrast |
| `get_call_state` / `start_call` / `answer_call` / `end_call` / `set_call_muted` | `{ accountId, userId?, video?, muted? }` | Private 1:1 voice/video calls over Telegram signaling with ntgcalls media; local microphone/speaker/camera devices |
| `export_appearance_settings` / `import_appearance_settings` | `{ path }` | DPAPI-encrypted appearance backup for the current Windows user; validated before replacement |
| `export_theme_link` / `import_theme_link` | `{ link? }` | Portable `rustgram://theme/…` share link |
| `set_app_icon` | `{ pack }` | Authored classic/emerald/amber window/taskbar/tray pack |
| `update_app_shortcut` | `{ pack }` | Explicitly create/update RustGram's owned Start-menu shortcut icon |

Login responses have a `status` of `phone`, `code`, `password`, or `authenticated`. Authentication, send, and online conversation errors contain a safe `code` and `message`, optionally `retryAfterSeconds`; local cache and legacy feature commands return sanitized, readable error strings. Raw Telegram/SQL errors are logged only in Rust. Account-routed commands reject IDs other than the saved and currently authenticated session owner.

Message pages contain `accountId`, `chatId`, `messages`, `nextBeforeId`, `hasMore`, `revision`, `source` (`cache` or `server`), and `deletedIds`. Each message includes nullable `replyToId`/`quoteText`, reaction counts, optional poll data, and formatting entities. Offsets and lengths use UTF-16 units, matching Telegram. `beforeId` is `null` for the newest page or a positive, exclusive message ID for older history. Online pagination follows server cursors, not a potentially incomplete cached page.

`telegram://conversation` carries an account ID, committed cache revision, and a tagged `change`: `chats`, `messages`, `deleted`, `read`, `connection`, `resync`, `outbox`, or `local_data_cleared`. Outbox changes carry `items`, whose row-local `revision` is authoritative independently of the conversation envelope revision. Local-data changes invalidate older in-flight cache views and remove the retired outgoing rows without automatically fetching history again. `telegram://presence` also includes `account_id`. The workspace registers both listeners before starting updates and removes them on cleanup.

Example UI calls:

```typescript
import { invoke } from "@tauri-apps/api/core";

await invoke("login", { request: { action: "phone", phone: "+15551234567" } });
await invoke("login", { request: { action: "code", code: "12345" } });
// If the returned status is "password", prompt the user and invoke the password action.
const accountId = await invoke<string>("get_current_account_id");
const chats = await invoke("get_chats", { accountId });
// Send only after the user chooses a chat and deliberately submits their message.
```

The chat sidebar supports built-in views (All, Unread, Users, Groups, Channels, Bots, Favorites, Admin, Archive), server folder tabs, and account-scoped local categories. It includes title search with a chat counter, activity/unread/title sorting, a per-account default view, eight-item pinned/favorite quick switching, pin/mute/archive/favorite actions, mark-read/unread, and multi-select bulk actions with per-chat failure reporting. Main and archived dialogs are both synchronized; muted/favorite flags are local and preserved across sync, with an explicit mute-state refresh action. The message surface includes reply previews and navigation, inline text/caption editing, copy for full messages or the current selection, message info, confirmed deletion for me or everyone, pin/unpin with a pinned-message list, in-chat/global search with jump-to-message, t.me/tg:// link opening, reactions, polls with voting/results, and a formatting toolbar/entity renderer. Document downloads run through an account-scoped manager with live progress, cancel/retry, original names, and atomic no-overwrite completion. Drafts, including their reply target, are debounced into the encrypted local database and cleared only after a send is queued; they are never uploaded as Telegram draft state. Contact versus non-contact folder rules are approximated as private chats because the SDK does not expose contact status. Server folder creation/editing are not included yet.

## Security boundaries and session persistence

- `TELEGRAM_API_ID` and `TELEGRAM_API_HASH` are read only by Rust. Do not rename them to `VITE_*`, add them to Vite's `define`/`envPrefix`, or return them from a Tauri command.
- The Telegram client, phone-code hash, and session material remain in Rust. Only the phone/code/password the user enters cross from the UI to Rust; they are not written to browser storage or logged.
- Local storage is Windows-only: `plusgram.db` is encrypted with SQLCipher. Each signed-in account has a namespaced Telegram authorization key, update state, peer records, chat cache, settings, and durable outbox inside that encrypted database. The random database key is protected with current-user Windows DPAPI in `local-data.dpapi` under Tauri's application-local data directory. Keys and session credentials never enter the webview.
- **A session is a credential.** Encryption protects database files and journals at rest, not an unlocked app, a debugger, administrators, or malware running as your Windows user. DPAPI unlocks transparently for that user; this version has no portable backup or recovery if the Windows profile/key is lost. Do not upload, sync, or share the app's data directories.
- Two-step cloud passwords, recovery-email codes, and QR login tokens cross only the local Tauri IPC boundary. They are not sent to a third party, written to browser storage, or logged. QR codes are rendered locally as SVG. Active-session hashes are returned to the local UI only to terminate a chosen device; the current session cannot be terminated through that action.
- Existing plaintext database/session data is migrated through an encrypted staging database and validated before the old stores are retired. Key failures and incomplete/corrupt migrations stop startup without resetting saved data. Preserve recovery files if startup fails. Removing legacy plaintext files cannot guarantee forensic erasure of SSD blocks or external backups.
- Local Data settings offer **Keep all** (default), **30**, **90**, or **365 days**, scoped to the saved account. Finite retention removes older cached message bodies, completed sends, media metadata, and unreserved encrypted media at startup and when selected. **Clear cached history and completed sends** clears those bodies and unreserved media after confirmation. Neither action deletes Telegram messages, signs out, clears categories/settings, or removes exported downloads. Drafts, unresolved sends and their attachments, wallpapers, deletion tombstones, session credentials, and compact content-free deduplication receipts remain. Explicit Telegram refresh can repopulate cleared history.
- Only the local `main` window receives the scoped application commands, event-listener permissions, and native folder picker. No frontend filesystem, shell, environment, arbitrary-SQL, or general HTTP permission is granted. Document downloads reject path traversal, Windows device names, and existing destinations; incomplete downloads are cleaned up. Contact import accepts only user-entered lines and never reads the Windows address book. Profile photos are cached through the same account-scoped encrypted media store; management actions still rely on Telegram's server-side authorization.
- Production CSP excludes inline scripts and remote resources. Development CSP permits Vite's local HMR scripts/styles only for development.
- Privacy settings are server-authoritative. Local ghost mode can stop this client from sending read receipts; the online preference is advisory and actual online/last-seen visibility is Telegram's Last seen privacy key. Secret chats and device verification are unavailable in pinned vaegram 0.3.0 and are not simulated. Account deletion has no SDK method.
- App lock is a local access screen, not disk encryption or Windows account security. The passcode is stored only as a salted PBKDF2-HMAC-SHA256 verifier in the encrypted database; no recovery exists. Auto-lock and lock-on-minimize are enforced by the app, and the lock screen does not render account content. Windows Hello/biometrics are not implemented.
- A configured proxy is stored encrypted and applied when Telegram clients are built, so changes require a restart. Status exposes only scheme/host/port, never credentials. The configuration is not a connectivity test.
- Keeping values out of the webview does not defend against a compromised operating-system account, debugger, or malicious native dependency.

## Starter scope

Up to 10 independently signed-in accounts, each with its own encrypted Telegram session, conversation cache/outbox ownership, update supervisor, and account-scoped settings. The header switcher changes the active account without discarding other accounts' cached state; adding, QR/phone-and-2FA login, logging out, cloud-password management, and active-session termination are supported. QR links are rendered locally as SVG and never sent to a third party. Each account retains cache-first startup, server-paginated older history, live incoming messages/edits/deletions/read markers, unread counters, connection state, and reconnect reconciliation. Main-list dialogs stream without an arbitrary 100-chat cap. History loads in 50-message pages; offline cache can be incomplete and is not a full Telegram backup. Read receipts require the latest messages to be visible in the focused, online window. The native client retains Telegram update state and handles protocol gap recovery; reconnects reconcile the loaded message window.

Text and Markdown-formatted sending, author-free forwarding, managed media downloads, live presence, and account/social management remain available. Groups and channels can be created, joined, left, retitled, described, slowed, and moderated through member/admin commands; invite links and join approvals are supported. Profiles support encrypted photos, bio, name, and username editing; contacts can be listed, searched, added, explicitly imported from entered lines, blocked, and reported; lists return photo presence only and fetch encrypted photos when a profile opens. **Community-hub lifecycle is not available in pinned vaegram 0.3.0** (types only, no create/join/manage method), so it is not presented as implemented; linked discussion groups are not a substitute. Live admin/non-admin permission acceptance is still required. Server privacy scopes, local ghost read suppression, SOCKS5/HTTP/MTProxy configuration with safe diagnostics, and a local PBKDF2 app passcode with auto-lock/lock-on-minimize are available. Secret chats/device verification and account deletion are blocked by the pinned SDK; Windows Hello, login alerts, and a complete account-data export workflow are not implemented. Appearance supports light/dark/system themes, accent palettes, portable theme links, independent interface/chat fonts and sizing, rounded or square bubbles, text or accessible SVG checks, three authored icon packs, photo/global/pattern wallpapers, sidebar density, counter/tab visibility, night toggle, English/Arabic localization with RTL and pluralization, reduced motion, high contrast, and DPAPI-encrypted same-user backup/restore. Icon packs apply to the window/taskbar/tray; the Start menu shortcut changes only through the explicit appearance action, and user-pinned or installer shortcuts are left unchanged. Local automated accessibility checks do not replace Windows screen-reader or live desktop acceptance. Download records persist in the encrypted database. Pause/Resume retains partial bytes while the app stays open; shutdown abandons partial transfers, and next startup removes their temporary files. Interrupted records offer Retry from the beginning without overwriting existing destinations. Protected and self-destructing messages cannot be exported or forwarded. Unsubmitted text drafts are encrypted locally; successful enqueue clears only the matching submitted draft. Scheduled text sends require the app to be running; silent delivery uses Telegram's silent flag. Account creation and full Plus Messenger parity remain outside the current implementation.

### Private calls

Private 1:1 voice and video calls can be started from a one-to-one chat header. The callee receives an in-app ringing overlay with answer/decline, and both sides can mute or hang up. Telegram supplies call signaling and relay servers; ntgcalls supplies the Windows x64 media transport with the default microphone, speaker, and camera. Call state is emitted as `telegram://call` events and also exposed through `get_call_state`. Group calls, call history, screen sharing, captions, and a device/quality picker are not implemented. Local UI and compile checks do not prove live call connectivity or hardware capture.

### Translation and quizzes

Message actions include **Translate**, which asks Telegram for an English or Arabic rendering of the selected message and labels the result as translated by Telegram. Voice messages include **Transcribe voice message**, using Telegram's server transcription and labeling the result as transcribed by Telegram. Both send message content to Telegram; no local model is bundled. Poll authoring supports quiz mode with one correct answer and an optional explanation shown after voting. Poll authors can add options and stop a sent poll; the typed Telegram SDK preserves existing option ids and poll hash, so votes are retained. Bot messages with inline keyboards render callback, URL, and copy buttons; callback results show the bot's answer. Bot chats show `/` command suggestions loaded from the bot's info; selecting one inserts the command. Chat info can load the stored member-only welcome messages for a group or channel. Configuring or sending welcome content, mini-app, login, and payment buttons are not supported.

### Durable outgoing messages

The composer can queue plain-text messages offline for the saved account. A successful enqueue clears only the submitted draft and means **saved locally**, not delivered. Queue rows show Queued, Sending, Delivery uncertain, Sent, or Failed. Each send intent uses a stable frontend `clientId` for idempotent IPC; Rust persists a separate Telegram `random_id` with the immutable account, destination, text, optional reply target, and silent/schedule options before any transmission. Markdown is parsed into Telegram entities before enqueueing; unsupported markup is sent as plain text. Retrying an enqueue or delivery never creates a fresh identity for that same intent.

On restart, interrupted Sending entries become Delivery uncertain. Recovery retries the identical Telegram request rather than guessing from matching text. Only request-bound or explicitly correlated acknowledgements mark delivery Sent. Messages keep FIFO order within a chat; a failed/uncertain earlier message can hold later messages in that chat, without blocking other destinations. Automatic wire attempts stop after five attempts; explicit Retry starts another bounded attempt budget without changing the message identity. Preflight connection retries use bounded exponential backoff, and Telegram flood/slowmode deadlines cannot be shortened by Retry.

Cancel is available only for definitely unsent queued/failed entries. It is unavailable during Sending or uncertain delivery and does not revoke an accepted Telegram message. A confirmed send remains Sent if a later cache write fails; read-only reconciliation hands it to message history without issuing another send. These guarantees depend on preserving the ledger and using the same identity: deliberately submitting a new message/new identity is a distinct send. The existing forwarding action is not part of the text outbox.

### Media composer and library

- Attach photos, videos, documents, or audio; paste clipboard files or drop Windows files into the selected chat. Review previews and formatted captions before sending. Albums contain up to ten photos/videos, documents only, or audio only; voice, round video, stickers, and GIFs are sent individually.
- Photo/video quality choices apply to newly attached files. Native originals are read without changing the source. Conversion output and received media are written directly into account-bound DPAPI-encrypted chunks outside SQLite; there is no plaintext application media staging file. Seekable conversion of browser bytes uses a temporary tokenized loopback endpoint available only to the native FFmpeg process. Source and output media are capped at 2 GiB; browser clipboard/recording IPC is capped at 64 MiB.
- Record voice or a round video, stop and review, then explicitly choose the recording and send. Round videos are limited to 60 seconds and converted to square H.264/AAC; voice uses Ogg/Opus. Windows/WebView2 camera and microphone permission is required. Capture cancellation releases device tracks. Nothing is sent merely by opening a picker or recording.
- Media sends share the existing encrypted FIFO outbox. Attachment IDs, captions, reply/silent options, and each album member's Telegram identity are immutable. Upload progress counts actual transferred bytes. Cancellation is available during preflight upload, not once the send request is claimed. Ambiguous delivery retains the same identities for retry; a new submission is a distinct send.
- Received photos, static/animated stickers, GIFs, audio, voice, videos, and round videos have local playback. Inline display is capped at 32 MiB per asset to avoid unbounded WebView memory; larger media shows metadata plus the Save media path. Videos support picture-in-picture where WebView2 supports it; protected media disables export/PiP. TGS rendering is local, bounded, vector-only, and rejects external resources. Self-destructing media is not durably cached or exported; secret-chat/ephemeral viewing is a separate gated track.
- The picker offers installed sticker packs, search/recent/favorites, saved/recent GIFs and Telegram cached-document GIF search, plus a local Unicode emoji catalog with skin tones. System or bundled Noto Emoji and picker size are account preferences. Search results backed only by external URLs are not imported.
- Media settings default to no automatic downloads. Native policy checks enforce media category, byte cap, and Windows network cost; unknown cost fails closed. The gallery filters shared media and jumps to its message. Unprotected photos can become per-chat wallpapers. Cache usage reports encrypted allocation, including slot overhead; clear/retention preserves pending-send attachments and wallpapers. Downloaded exports are separate, user-selected files and are not removed by cache cleanup.
- Bundled media/font license notices are included as `media-licenses.txt` in the frontend distribution. Local checks do not establish live Telegram or physical camera/microphone acceptance.


## Local checks

```powershell
npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo check --manifest-path src-tauri/Cargo.toml --locked
cargo test --manifest-path src-tauri/Cargo.toml --locked --bin rustgram telegram::
cargo test --manifest-path src-tauri/Cargo.toml --locked --bin rustgram local_data::
```

The Windows cryptography build compiles a bundled SQLCipher/OpenSSL. A full Strawberry Perl installation must be available for a clean native build: put `perl` on `PATH` or set `OPENSSL_SRC_PERL` to its executable. The installed app does not require Perl at runtime.

Build/type checks do not prove live Telegram authentication or message delivery. End-to-end account verification requires your own runtime credentials and explicit interaction with Telegram.

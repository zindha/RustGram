# RustGram desktop QA · 14 December 2026

**Follow-up — all 14 findings have code changes.** The original findings and line numbers below describe the working tree before fixes on `feature/rich-message-rendering` at `bfb2599`. Paths are relative to `src-tauri/` unless otherwise stated.

## Follow-up on findings 8–14

The latest local run passed 215 library tests and 18 desktop tests, with zero failures or ignored tests. Two notification regression tests failed before the change and passed afterward. Four desktop tests cover partial attachment retries, preservation of newly staged voice notes, stale story downloads and late translations.

Live checks still needed with a Windows test profile and Telegram test accounts

- Switch chats with Markdown, silent delivery, scheduling, effects and translation enabled. Verify the controls reset. Enter a two-letter target language before starting translation.
- Interrupt a mixed batch after its first file queues. Verify that retry sends only the remaining files and the caption appears once. Stop recording during a send and verify that the voice note stays staged.
- Navigate rapidly between stories on a slow connection. Check that reactions and replies apply to the visible story. Toggle translation off or switch conversations while translations are pending.
- Receive a background message and then edit or react to it. Verify a single notification. Launch RustGram with a different Telegram handler configured and confirm the handler changes only after explicit registration in Settings.

## Follow-up on remaining release issues

Actionable items from "Release checks and gaps" are fixed: formatting passes (`cargo fmt` applied; 129 hunks fixed), a format-gating CI workflow exists, the stale packaging/README claims listed under "Release checks and gaps" are corrected, the opt-level-2 release profile the README described now exists in `Cargo.toml`, the live-acceptance runbook is tracked (`.gitignore` re-includes it), and the portable/MSI artifacts are rebuilt from current source (see the updated package checks below). The full test suite was re-run after formatting.

Explicitly deferred — not implemented, each needs a live account and/or a spec before any code is written blind:

- Secret chats (full DH key-exchange state machine plus layer-specific encrypted-message serialization).
- Group video calls / voice chats (vaegram lacks join/encryption-params/signaling methods; the params relay cannot be verified without a live account).
- Round-video recording (no camera capture path exists).
- Full Arabic RTL *editing* and Arabic UI-chrome translation (the locale now mirrors the layout right-to-left via `Theme.rtl`, and Arabic text shapes correctly; the message editor's caret/selection stays LTR pending the Slint bidirectional-text limitation, `slint-ui/slint#7841`, and strings are still English).
- Local-Premium cosmetic spoofing: will not be implemented (violates Telegram's API rules).

Blocked on environment — needs disposable Telegram accounts (`TEST-A`/`TEST-B`) and an isolated Windows profile, per the [live acceptance runbook](docs/superpowers/specs/2026-12-06-plus-phase-0-live-runbook.md): authentication/session lifecycle, two-account delivery, calls, purchases, account switching, and the GUI launch / install / upgrade / uninstall checks. No primary personal account must be used for these.

## Verification after fixes

The full local suite passed with 215 library tests and 18 desktop tests, zero failures and zero ignored. The SQLite probe now selects and claims `second` with a wake time of zero for all three cases. The new tests cover delivery ordering, pending-item selection, the Telegram online schedule field, scheduled ID handling and draft eligibility. `git diff --check` passed. The linker warned about missing OpenSSL debug symbols.

Run from the repository root with reduced debug information to avoid the earlier compiler allocation failure.

```powershell
cargo --config 'profile.test.package.vaegram.debug=0' --config 'profile.test.package.rustgram.debug=0' test --locked --manifest-path src-tauri/Cargo.toml -j 1 --no-fail-fast
```

### Remaining live acceptance checks

- Schedule a text and immediately send another in the same chat. Confirm that the immediate text arrives first. Retry and cancel failed deliveries from the conversation. Delivery with an uncertain result still preserves ordering to avoid duplicate sends.
- Reply to B's story while A is open. Confirm B receives it, A's draft survives and a failed reply retains its text in the viewer.
- Test **When online** with an eligible private contact. Timed presets still run locally and require RustGram to be running. Scheduling attachments, effects or edits is blocked before sending.
- Quit directly after typing a reply and verify its text and target after restart.
- Enable streamer mode with a story or mini app open. Verify that an incoming message from a different chat produces no toast and the cover hides the viewer.

The package checks below apply to the pre-fix artifacts. Rebuild before live acceptance.

## Reproduced with SQLite

I ran the production `next_ready`, `next_due` and `claim` queries from `telegram/outbox/store.rs:515–560` against an in-memory database. With a scheduled item first, the next wake time was 4600 and the second item could not be claimed. With a failed item first, the wake time was null. Cancelling it made the second item immediately claimable.

1. **High — scheduled text stalls immediate sends.** At time 1000, queue A1 for 4600, followed by immediate A2 and B1. Only B1 is eligible. Remove B1 and nothing is eligible until 4600. A2 should be deliverable immediately. Check `next_due`, `next_ready` and `claim` together when fixing this.
2. **High — failed messages can block a conversation indefinitely.** With a failed first row and a queued second row, the query returns nothing. Changing the first row to sent or cancelled releases the second. The backend exposes list, retry and cancel (`telegram/outbox.rs:723–752`), but the native UI has no corresponding controls. The composer clears on queue acceptance (`main.rs:6421–6465`). Show delivery status and let users retry or cancel failed items, including after restart.

<details>
<summary>Reproduce both queue findings with Python 3 from the repository root</summary>

The probe uses synthetic rows and prints the selected row, next wake time and whether an immediate send could be claimed. It runs entirely in memory.

```python
import pathlib, re, sqlite3

source = pathlib.Path('src-tauri/telegram/outbox/store.rs').read_text(encoding='utf-8')
def query(name):
    body = source.split('pub async fn ' + name + '(', 1)[1]
    return re.search(r'sqlx::query(?:_as::<_, Row>|_scalar)\("(.*?)"\)', body, re.S)[1]

db = sqlite3.connect(':memory:')
db.execute('CREATE TABLE outbox(account_id, chat_id, sequence, state, next_attempt_at, schedule_date, client_id, revision, attempts, automatic_attempts, updated_at, created_at)')
db.executemany('INSERT INTO outbox VALUES(1, ?, ?, ?, NULL, ?, ?, 1, 0, 0, 1, 1)', [
    ('A', 1, 'queued', 4600, 'first'), ('A', 2, 'queued', None, 'second'),
    ('B', 3, 'queued', None, 'other')])
def ready():
    row = db.execute(query('next_ready'), (1, 1000, 1000, 1000)).fetchone()
    return row[6] if row else None

print('With B present', ready())
db.execute("DELETE FROM outbox WHERE chat_id='B'")
for status in ('queued', 'failed', 'cancelled'):
    db.execute("UPDATE outbox SET state='queued', revision=1 WHERE sequence=2")
    db.execute('UPDATE outbox SET state=?, schedule_date=? WHERE sequence=1',
               (status, 4600 if status == 'queued' else None))
    due = db.execute(query('next_due'), (1,)).fetchone()[0]
    selected = ready()
    claimed = db.execute(query('claim'), (1000, 1, 'second', 1, 1000, 1000, 1000)).fetchone()
    print(status, selected, due, bool(claimed))
```

</details>

## Findings from source review

These scenarios describe paths through the current code. Telegram delivery and Windows UI behavior still need live confirmation.

### High priority

3. **Story replies can target the wrong chat.** Open chat A, open B's story from the tray, and choose Reply. The handler saves B's ID without changing the open conversation. Send discards `_reply_chat` and uses A for both destination and story owner. Telegram may reject the request or associate it with A. The target is also consumed before send succeeds, so a retry can become a plain message. Bind the reply to B, show the destination, and retain it through errors. See `main.rs:12654–12696, 13908–13929, 6263–6298` and `telegram/messaging.rs:1109–1113`.
4. **Attachments and effects bypass scheduling.** Choose a future time, then attach a file or apply an effect. Both controls remain available. Media queues immediately, and effect text goes directly to Telegram. Disable unsupported combinations or propagate the schedule. See `ui/app.slint:4160–4185`, `main.rs:6330–6397`, `telegram/uploads.rs:185–212` and `telegram/messaging.rs:809–817`.
5. **When online has no delivery effect.** The flag is stored, but the queue checks time and the transport supplies no online condition. A scheduled text also relies on the desktop client running at delivery time. Test with the recipient offline past the preset, then online, and with RustGram closed. See `telegram/outbox.rs:699–720`, `telegram/outbox/store.rs:515–540` and `telegram/outbox/transport.rs:198–245`.
6. **Quitting can lose the current draft.** Type a draft or change a restored draft, quit without changing conversations, and reopen. The only persistent save runs on chat switch. The close handler exits without flushing the draft. Save after edits and flush on exit. See `main.rs:5602–5631, 5853–5883, 15180–15191`.
7. **Streamer mode can still show message text.** With notifications enabled, receive a text in another unmuted conversation while sharing the desktop. The toast includes the title and up to 140 characters. It checks app lock but ignores streamer mode. The story viewer is also declared above the cover in paint order. Check both paths with screen sharing enabled. See `main.rs:14772–14808` and `ui/app.slint:7258–7305`.

### Other issues

8. **Send settings carry across chats.** Set a schedule, silent mode or effect in A, then switch to B. Draft restoration excludes those controls. They reset after a successful send. Scope them to each composer or clear on switch. See `main.rs:426–435, 5632–5645, 6458–6464`.
9. **Mixed attachment retries can duplicate earlier files.** Queue a mixed batch and make the second item fail. The first is already queued. Retrying generates a new client ID for every item. Retain IDs across retries or retry only the remaining files. See `main.rs:403–422, 6223–6234, 6445–6465`.
10. **Voice recording ignores the busy fallback.** Stopping a recording during a send should stage it. The Tokio worker calls Slint `Weak::upgrade`, which returns `None` off the UI thread. The busy check therefore evaluates to false. Read this state on the UI thread or from the conversation's sending state. See `main.rs:5173, 12946–12990` and README line 84.
11. **Story navigation can display a stale item.** Rapidly select Next twice with a slow first download. Completion checks only the story owner. An earlier response can overwrite the visible item while reactions use the latest position. Verify the current story ID and request generation. See `main.rs:3432–3456, 12716–12736, 13824`.
12. **Auto-translation state can diverge from the UI.** Changing chat resets the Rust flag while the highlighted control remains on. Live translation results are inserted by message ID without rechecking the conversation after the network call. A late result can appear against the same ID in another chat. Language selection is limited to EN/AR despite README line 86. See `main.rs:263–264, 1895–1896, 13561–13578, 15227–15256`.
13. **Reactions can repeat old message notifications.** A reaction update emits the same messages event as a new message. The notification listener does not distinguish them. Test a reaction to an old incoming text in a background chat. See `telegram/cache.rs:748–787` and `main.rs:14747–14808`.
14. **Starting the app writes both Telegram link handlers.** Even a portable launch replaces the current user's `tg` and `telegram` command entries. Settings treats any nonempty `tg` command as RustGram registration. Make registration opt-in and compare both commands to this executable. See `main.rs:5185` and `local_data/platform.rs:517–540`.

## Release checks and gaps

- Portable and MSI artifacts rebuilt from current source (release `opt-level = 2`). Portable ZIP CRC validation passed; both entries match staging byte for byte, the staged exe matches `target/release/rustgram.exe`, and the staged `ntgcalls.dll` matches its source (exe SHA-256 `04af7baa…`). MSI administrative extraction succeeded and the extracted exe hash matches staging. A per-user MSI install/uninstall smoke test also passed on this workstation (install exit 0, installed exe hash matched, uninstall exit 0 and removed the install dir). Still pending: MSI upgrade path, GUI launch, and live Telegram acceptance in an isolated profile (see runbook).
- Synthetic one-second FFmpeg Opus and H.264 encodes passed. `git diff --check` passed with line-ending warnings. `cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check` originally failed (129 diff hunks across ~20 files); the tree has since been formatted (`cargo fmt` applied) and the check passes, including for `native/native-host` and `native/native-macros`.
- The working tree depends on `local_data/platform.rs`, `telegram/stories.rs`, `conversation_tests.rs`, two packaging scripts and `packaging/rustgram.wxs`. These were untracked; they are now staged for inclusion when publishing. A GitHub Actions workflow (`.github/workflows/ci.yml`) now gates formatting on push/PR; a full build/test CI job remains blocked on provisioning the prebuilt OpenSSL under `.openssl/` and the ntgcalls libraries on a fresh runner.
- README conflicts fixed: the portable script no longer claims no MSI exists (it points to `scripts/build-msi.ps1`); README no longer claims WebView2 was removed (embedded WebView2 via `wry` is used for mini-apps only), no longer claims per-message translate is EN/AR (the picker offers 11 languages), clarifies that timed schedule presets are local while send-when-online is server-side, describes `tg://` registration as opt-in rather than on startup, and the claimed opt-level-2 release profile now exists in `src-tauri/Cargo.toml` (`[profile.release] opt-level = 2`, plus `rust-version = "1.85"` and warn lints; edition stays 2021 — a 2024 migration is deferred as a separate task). The live-acceptance runbook was under gitignored `/docs/superpowers/`; `.gitignore` now re-includes that single file so the link below works from a fresh clone.
- No live Telegram accounts were used. Authentication, two-account delivery, calls, purchases, and account switching still need the project's [live acceptance runbook](docs/superpowers/specs/2026-12-06-plus-phase-0-live-runbook.md). Use a disposable Windows profile for the launch, install, upgrade and uninstall checks. This profile already has a different `tg` registration.

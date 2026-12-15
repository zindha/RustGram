# Plus Parity Phase 0: Live Acceptance Runbook

**Status:** Local acceptance passed. Live acceptance pending because no dedicated Telegram test account is available.
**Purpose:** establish the baseline gates that every later Plus parity phase inherits.

## 1. Required setup

- Two Telegram accounts: `TEST-A` (RustGram) and `TEST-B` (official Telegram desktop or mobile).
- One private chat, one small group with both accounts, and one private channel where TEST-A is admin.
- A second machine or VM for the same-Windows-user/key-loss tests.
- A copy of a real pre-encryption RustGram data directory for migration testing.
- Logging field: date, build commit, OS, network path, result, screenshot/log reference.

Never use a primary personal account for destructive tests. Never paste phone numbers, auth keys, or message bodies into logs.

## 2. Authentication and session lifecycle

- [ ] Fresh phone login succeeds and requests a code.
- [ ] Incorrect code is rejected without losing the pending login.
- [ ] Correct code with 2FA requests a password; wrong password is retryable.
- [ ] Correct 2FA completes login and caches the account.
- [ ] Restart restores the session without another code.
- [ ] Revoking the session from TEST-B forces RustGram to request login again without destroying cached history.
- [ ] Logging out (when implemented) removes only that account and revokes its session.
- [ ] Code resend and voice-code paths behave with Telegram rate limits.
- [ ] QR login (Phase 1) expires and refreshes correctly.

## 3. Encryption and migration

- [ ] Fresh install creates `plusgram.db` with no `SQLite format 3` header.
- [ ] The database and `-wal` file do not contain a known test message string.
- [ ] A copied database fails to open under another Windows user/key.
- [ ] Missing/corrupt DPAPI key stops startup without creating an empty database.
- [ ] Legacy plaintext DB/session migrate with categories, settings, account/cache/tombstone/outbox rows, and Vaegram session state intact.
- [ ] Interrupted migration at every documented boundary resumes or fails closed; original files remain.
- [ ] Local retention and clear-history preserve queued/sending/uncertain/retryable failed sends.
- [ ] A pruned `clientId` replay cannot send again.

## 4. Conversation synchronization

- [ ] Cached chat list appears offline and refreshes online.
- [ ] New messages from TEST-B arrive live with correct unread count.
- [ ] Incoming edits update the cached row and UI without duplication.
- [ ] Incoming deletions remove the row and leave a tombstone.
- [ ] Read markers from TEST-B update read-outbox state.
- [ ] RustGram read receipts appear in TEST-B only when the latest message is visible/focused.
- [ ] Typing and online presence appear and expire.
- [ ] Disconnect TEST-A while TEST-B sends; RustGram catches up without missing/duplicate messages.
- [ ] Rapid offline/online batching triggers reconciliation.
- [ ] Pagination down to older history uses server cursors and preserves scroll position.
- [ ] Chat titles, groups, channels, and bots render correctly.

## 5. Outgoing message durability

- [ ] Offline send queues and shows **Queued**, not sent.
- [ ] Restart with a queued row preserves text, `clientId`, and Telegram `random_id`.
- [ ] Interrupted **Sending** row becomes **Delivery uncertain** after restart.
- [ ] Recovery of an uncertain row never creates a second server message.
- [ ] Same-payload retry cannot send a duplicate; different payload with the same identity is rejected.
- [ ] Cancel works only before wire submission and never unsends a delivered message.
- [ ] Per-chat FIFO holds later sends behind an unresolved earlier send without blocking other chats.
- [ ] Flood-wait/slow-mode deadlines cannot be bypassed by manual Retry.
- [ ] Confirmed-but-cache-failed sends remain Sent and reconcile without resending.
- [ ] Clear/retention cannot resurrect a cleared outgoing row or erase an unresolved send.

## 6. Account isolation

- [ ] Account A cannot read Account B's chats, messages, outbox, settings, or download paths.
- [ ] IPC with another account ID is rejected before any network/database access.
- [ ] Account switching (Phase 1) never mixes UI/provider state.
- [ ] Notifications identify the correct account.
- [ ] Logout of one account does not delete another account's data.

## 7. Failure and recovery

- [ ] Corrupt encrypted DB fails closed with a sanitized startup error.
- [ ] App crash during send, edit, delete, upload, or download recovers to a defined state.
- [ ] Network loss during login does not lose the pending challenge.
- [ ] Disk-full and read-only failures surface an actionable error.
- [ ] Multiple app instances cannot share the same data directory.
- [ ] Data remains usable after forced process termination.

## 8. Exit criteria

Phase 0 passes only when:

1. every item above has evidence for the tested scope;
2. no duplicate sends or silent data loss are reproducible;
3. migration from a real install preserves all existing data;
4. failures leave recovery files and never reset the account;
5. the live evidence is recorded for later regression comparison.

**Current result:** local Rust tests cover encryption, DPAPI, migration boundaries, retention, outbox recovery, cache reconciliation, and account ownership. Live Telegram evidence remains pending.

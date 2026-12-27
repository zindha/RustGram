# Secret Chat live interoperability checks

Use two consenting test accounts, one in RustGram and one signed in to an official Telegram client on a second device. Use a fresh Secret Chat and disposable data. Record the RustGram revision and whether the build includes local changes, plus the other client's version and platform. Keep account identifiers, login codes, keys and message contents out of logs and screenshots.

| Check | Procedure | Pass criteria |
| --- | --- | --- |
| Start and exchange text | Start from RustGram, accept on the second device, and send a distinct test string in each direction. Repeat with a fresh chat initiated on the second device. | Each client reaches a ready state; both texts appear once and in order. |
| Documents | With the timer off, send the provided fixture as a file in both directions. Save each copy with a fresh filename. | Filename and size match. Compare SHA-256 checksums of the source and saved copies. Access to an unsaved attachment in RustGram disappears after restarting. |
| Timers | Enable a short timer. Receive a timed text with RustGram minimized, then open the unlocked chat. Repeat in the opposite direction. | The incoming countdown in RustGram waits for the foreground view. Both clients expire their own copies after reading. |
| Delete and clear | Delete a sent text, then a received text. Send more test messages, clear history, then send another text. | Both clients remove the selected test messages and clear the old history. The chat remains usable. |
| Reconnect | Disconnect RustGram, send a numbered burst from the other device, reconnect, and check the conversation. | Every text arrives once and in order. Record gap recovery separately as unverified unless the run actually requests and resends a missing range. |
| Key rotation | In a fresh test chat, alternate short messages until the rotation threshold is crossed. Continue sending both ways. | Messages continue in order. Record rotation as unverified unless internal state confirms the exchange completed; delivery alone cannot prove rotation. |

Record **Pass**, **Fail** or **Untested** for each direction. For failures, capture the first failing step, versions, approximate time and sanitized error. Leave the experimental warning in place while interoperability is unverified.

**Initial status:** The desktop build succeeded with warnings. Use `src-tauri/target/debug/rustgram.exe` for this run. No live checks have run; no Android test device was attached at setup.

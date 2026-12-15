1. Inspect native app and packaging (complete)
2. Run local checks and trace user flows (complete)
3. Report verified issues and gaps (complete)
4. Address seven high priority findings and run local regression tests (complete)
5. Address findings 8–14 and verify the updated suite (complete)
6. Fix remaining release issues: formatting, stale packaging/docs, Cargo release profile, runbook tracking, artifact rebuild (complete)
## Next Step
Live acceptance requires dedicated Telegram test accounts and an isolated Windows profile. Secret chats, group calls/voice chats, round-video recording, and full Arabic RTL UI are explicitly deferred (see QA_REPORT.md). Formatting now passes; Cargo succeeded with reduced debug information after the initial allocation failure and an interrupted build. Portable and MSI artifacts were rebuilt and verified (hashes, extraction, install/uninstall smoke) after formatting.

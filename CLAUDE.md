# claude-account-switcher

Claude Accounts: a Windows tray app (Tauri, Rust + plain JS) that switches Claude Desktop between accounts and runs further accounts in windows of their own, plus an optional Claude Code mod that records rate limits.

## Commands

- Run: `npx tauri dev`
- Test: `cargo test --manifest-path src-tauri/Cargo.toml` and `claude plugin test .`
- Release: bump `VERSION`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `.claude-plugin/plugin.json`, add the `CHANGELOG.md` entry, push `main`, then tag `vX.Y.Z` (a tag with a dash is a beta).

## Map

See the table under *Development* in `README.md`.

## Rules

- UI text is German (Swiss spelling, no ß); code, comments, changelog and README are English.
- Never end a real Claude Desktop to test: the session working on this repo usually runs inside one. Test process selection with unit tests or `cargo test -- --ignored`, which only lists processes.
- Logins are secrets: tokens stay in memory and go only to `*.anthropic.com`.

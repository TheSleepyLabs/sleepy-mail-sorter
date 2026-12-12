# Contributing to Sleepy Mail Sorter

Thanks for helping! Bug reports, ideas and pull requests are all welcome.

## Reporting a bug

[Open an issue](https://github.com/TheSleepyLabs/sleepy-mail-sorter/issues) with:

- your operating system and version, and your Proton Mail Bridge version
- what you did, what you expected, and what happened
- the output of `sleepy-mail-sorter doctor` and, for automatic runs, the end of `sorter.log`
  (`~/.local/share/sleepy-mail-sorter/sorter.log` on Linux)

**Remove your email address, folder names and senders you consider private and anything
password-like before posting.** Security problems go through [SECURITY.md](SECURITY.md) instead.

## Project layout

| Path | What |
|---|---|
| `src/main.rs`, `src/cli.rs`, `src/commands.rs` | Command line, exit codes, the commands. |
| `src/wizard.rs`, `src/ui.rs` | Setup wizard and terminal output (every prompt has a non-interactive path). |
| `src/imap/` | IMAP over STARTTLS with certificate pinning (`tls.rs`, `conn.rs`), modified UTF-7 (`utf7.rs`), mailbox names (`mailbox.rs`), and the safety gates `assert_label_mailbox` / `assert_move_allowed` (`safety.rs`) that every change goes through (`store.rs`). |
| `src/learner.rs`, `src/train.rs`, `src/decide.rs` | Features, naive Bayes learners, the decision rules. |
| `src/ai.rs`, `src/ai_install.rs` | Local AI (Ollama) prompt, schema and checks; private Ollama install. |
| `src/sorter.rs`, `src/undo.rs`, `src/history.rs` | Sorting runs, undo, the `runs.jsonl` log. |
| `src/bridge_install.rs`, `src/signature.rs` | Bridge install per OS; OpenPGP signature check with Proton's key (`assets/bridge_pubkey.gpg`). |
| `src/schedule.rs` | systemd user timer, LaunchAgent, Task Scheduler. |
| `src/secrets.rs`, `src/config.rs`, `src/paths.rs`, `src/lock.rs` | Password storage, settings, folders, one-run-at-a-time lock. |
| `tests/fixtures/signature/` | Test key + signed data, and the real `.sig` of Bridge 3.27.2. |
| `tests/fake-bridge/` | A fake Proton Mail Bridge (Dovecot in rootless podman) with a made-up mailbox. |
| `install.sh`, `uninstall.sh`, `install.ps1` | Install into your user folder (no root). |
| `docs/DESIGN.md` | The design, plus implementation notes. |

## Making a change

```bash
git clone https://github.com/<your-username>/sleepy-mail-sorter.git
cd sleepy-mail-sorter
git checkout -b my-change
```

Before opening a pull request, run the same checks as CI:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                      # no Proton account, no network, nothing real is touched
shellcheck --severity=warning install.sh uninstall.sh tests/fake-bridge/fake-bridge.sh
desktop-file-validate assets/sleepy-mail-sorter.desktop
```

The test of Proton's real signature downloads the 86 MB Bridge package, so it's skipped by default:
`cargo test -- --ignored`.

## Testing against the fake Bridge

Needs `podman`. Use a throwaway settings folder so your real setup isn't touched:

```bash
export SLEEPY_MAIL_SORTER_HOME="$(mktemp -d)" SLEEPY_MAIL_SORTER_NO_KEYRING=1
eval "$(tests/fake-bridge/fake-bridge.sh env)"
tests/fake-bridge/fake-bridge.sh reset
python3 -I tests/fake-bridge/inspect.py ids > before.json
printf '%s\n' "$FAKE_BRIDGE_PASSWORD" | cargo run -q -- connect --host 127.0.0.1 --port 11143 \
  --username "$FAKE_BRIDGE_USER" --password-stdin --trust-cert --skip-signin-help
cargo run -q -- train && cargo run -q -- preview && cargo run -q -- sort --yes
python3 -I tests/fake-bridge/inspect.py check tests/fake-bridge/expected.json
cargo run -q -- undo --yes
python3 -I tests/fake-bridge/inspect.py ids > after.json   # same Message-IDs as before.json
tests/fake-bridge/fake-bridge.sh stop
```

## Guidelines

- **Never weaken the safety gates** in `src/imap/safety.rs`, and keep their tests passing. Any new
  IMAP command that changes mail must go through them.
- Keep messages plain and friendly: say what happened and what to do next, no jargon, no emojis.
- Every question needs a flag for scripts, and nothing may wait for input without a terminal.
- Never print or log a password.
- Update `README.md` when you change a command or option, and add a line to `CHANGELOG.md`.

## License

By contributing you agree that your work is released under the [MIT License](LICENSE).

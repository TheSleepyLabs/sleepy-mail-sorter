<div align="center">

<img src="assets/sleepy-mail-sorter.svg" width="96" alt="Sleepy Mail Sorter icon">

# Sleepy Mail Sorter

**Sorts your Proton Mail Inbox into your own folders and labels, on your own computer.**
By [The Sleepy Labs](https://thesleepylabs.net)

[![CI](https://github.com/TheSleepyLabs/sleepy-mail-sorter/actions/workflows/ci.yml/badge.svg)](https://github.com/TheSleepyLabs/sleepy-mail-sorter/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-8b5cf6.svg)](LICENSE)
[![Platform: Linux | macOS | Windows](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS%20%7C%20Windows-b794ff.svg)](#requirements)
[![Needs: Proton Mail Bridge](https://img.shields.io/badge/Needs-Proton%20Mail%20Bridge-b7a8d6.svg)](https://proton.me/mail/bridge)

</div>

Proton Mail's filters only follow rules you write yourself, one by one.
Sleepy Mail Sorter learns the rules for you, on your computer: it looks at the mail you have **already filed** in
your Proton folders and labels, learns what goes where, and then files new Inbox mail the same way.
It talks to your mailbox through Proton's own [Proton Mail Bridge](https://proton.me/mail/bridge),
so your mail stays end-to-end encrypted on Proton's side and **nothing is sent to any other server**.

- **Setup wizard**: installs Bridge (Proton's official package, signature checked), connects your
  account, and lets you pick which folders and labels to use.
- **Learns from your own filing**: a small built-in learner, trained on the mail already in your
  folders and labels. No account anywhere, no cloud.
- **Optional local AI**: for emails the learner isn't sure about, a small AI model can help. It runs
  only on your computer ([Ollama](https://ollama.com)) and only while sorting.
- **Preview first**: it shows you the plan and asks before it changes anything the first time.
- **Never deletes**: it only moves Inbox mail into your folders and adds labels. `undo` puts the
  last run back.
- **Automatic sorting**: every 15 minutes up to once a day, in the background (no admin needed).

> [!NOTE]
> Sleepy Mail Sorter is an independent open-source project. It is **not made by or affiliated with
> Proton AG**. It uses Proton Mail Bridge, which needs a **paid** Proton plan (for example Mail
> Plus or Proton Unlimited).

---

## Quick start

**Linux and macOS**

```bash
git clone https://github.com/TheSleepyLabs/sleepy-mail-sorter.git
cd sleepy-mail-sorter
./install.sh
```

**Windows** (PowerShell)

```powershell
git clone https://github.com/TheSleepyLabs/sleepy-mail-sorter.git
cd sleepy-mail-sorter
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The installer uses a ready-made download for your computer if there is one (its checksum is
checked), and otherwise builds the program from this folder with Rust (it offers to install Rust
if it's missing). Everything goes in your own user folder; no admin password needed.

Then open **Sleepy Mail Sorter** from your app menu (Linux), or run:

```bash
sleepy-mail-sorter           # the setup wizard the first time, the status after that
```

## The setup wizard

Six short steps. You can skip any of them and run `sleepy-mail-sorter setup` again later.
Every step is also its own command (in brackets), for scripts.

1. **Install Proton Mail Bridge** (`install-bridge`). Proton's official package for your system
   (Fedora/openSUSE `.rpm`, Debian/Ubuntu `.deb`, Arch's official package, Homebrew or the
   installer on macOS, winget or the installer on Windows). On Linux the download is checked
   against Proton's signing key (fingerprint `D51E 64D3 E63E DC3E EF78 64CE E2C7 5D68 E623 4B07`,
   built into the program) and refused if anything doesn't match. The install command runs in
   your terminal, so **you** type your password, never this program. Already installed? Skipped.
2. **Connect your account** (`connect`). Sign in to Proton inside Bridge (the wizard opens it and
   walks you through it, or uses Bridge's terminal mode), then copy the **IMAP username** and the
   **Bridge password** from Bridge's *Mailbox details*. That is not your Proton password: Bridge
   makes its own one for apps like this. The wizard shows Bridge's certificate (made by Proton
   AG, plus its fingerprint), remembers it, and refuses any other certificate from then on.
3. **Choose folders and labels**. Shows each folder and label with how many emails it holds;
   untick any you don't want used.
4. **Local AI** (`install-ai`, optional). The normal model (`qwen3:4b-instruct-2507-q4_K_M`,
   about 2.5 GB), the small one for older computers (`qwen3:1.7b`, about 1.4 GB), or none. If
   Ollama isn't installed, it's downloaded too (about 1.7 GB on Linux, checksum checked, into the
   program's own folder).
5. **Learn and preview** (`train`, `preview`). Learns from your folders and labels, shows the plan
   with a reason for each email, and asks before doing it.
6. **Automatic sorting** (`schedule`). Every 15 minutes (recommended), 30 minutes, hour, 6 hours,
   once a day, or off.

## Folders and labels in Proton Mail

| | What it means in Proton | What Sleepy Mail Sorter does |
|---|---|---|
| **Folder** | An email is in exactly one folder. | **Moves** the email out of the Inbox into the folder. |
| **Label** | A tag. An email can have many. | **Adds** the label. The email stays where it is. |

Only mail in your **Inbox** is sorted. Mail stays in the Inbox when the program isn't sure, and
it remembers that it already looked at it (so it isn't asked again every run; `--recheck` looks
again).

## How it decides

For each Inbox email, in this order:

1. **Sender memory**: if you've filed at least 3 emails from this sender, 90% or more of them in
   one folder, it goes there ("you always file this sender there").
2. **The learner**: compares the sender, subject and text with the mail in each folder. It moves
   the email only if it's at least **85%** sure and that folder has at least 5 emails to learn
   from. It also knows what your *unfiled* mail looks like (Archive, label-only mail): if the
   email looks like that, it stays.
3. **Labels**: each label has its own small learner. It adds a label only if it's at least **90%**
   sure and the label has at least 5 emails (and at least 5 emails without it, to compare).
4. **The local AI** (if turned on), only when the learner wasn't sure where the email goes (and
   not when the learner is sure it should stay, or the best match is a folder you excluded). It
   gets your folder and label names (with a few example subjects) and the email, marked as
   untrusted text it must never take instructions from. Its answer is used only if it says it's
   sure and only names your real folders and labels. A label it picks is added only if that
   label's learner gives it at least a small score (30%) too.
   **A folder only the AI picked is a suggestion, not a move:**
   - `sort` (and the wizard's first run) shows these in their own list, "The local AI suggests
     these", and asks: move them all, go through them one by one, or leave them in the Inbox.
   - Automatic runs never move them. They are saved (in `suggestions.json` in the data folder) and
     the log line and notification say how many are waiting; the next `sort` shows them.
   - `sort --yes` doesn't move them either, unless you add `--accept-ai`.
   - To let automatic runs (and `--yes`) move them anyway, set `auto_move = true` under `[ai]`.
   Folders the learner picks itself are always moved, as before.
5. **Otherwise the email stays in the Inbox.**

The learner re-trains by itself once a day, or when your folders or labels change. Run
`sleepy-mail-sorter train` to make it learn straight away (for example after filing a few emails
by hand into a new folder). The more mail you've filed, the better it gets.

## Safety

- **It never deletes mail.** It only moves Inbox mail into your folders (`MOVE`) and adds labels
  (`COPY` into the label). The only "delete" it can do is removing a label it added (during `undo`),
  and the code refuses to do that anywhere except inside a label (tested for Trash, Spam, Drafts,
  Sent, All Mail, Archive, Inbox and every folder).
- **If your mail server can't move mail safely** (no `MOVE` support), it refuses to sort rather
  than copying and deleting.
- **Preview first**: until you've said yes to a plan once, it only shows plans, and automatic runs
  change nothing.
- **Undo**: every action is written down (`history` shows it). `undo` moves the mail of the last run
  back to the Inbox and removes the labels it added. Mail you've moved yourself since is left alone.
  Each mail is found again by its Message-ID (an exact match, checked after the search). Running
  `undo` again goes one run further back each time; when the newest run was already undone it
  warns you and asks again (and won't go further back without a terminal unless you add `--yes`).
- **It checks before every batch that each email is still the one it planned for**: the Inbox's
  UIDVALIDITY must be unchanged since the plan (otherwise Bridge renumbered the Inbox and the run
  stops at once, with a message, before touching anything else), and each email's Message-ID is
  fetched again and must still match (otherwise that email is skipped and logged).
- **Read and unread stay as they were**: it reads mail without marking it read.
- **At most 150 emails per run, in small batches**, so Bridge is never overloaded.
- **One run at a time**, and automatic runs quietly skip when Bridge isn't running. If an
  automatic run can't log in (the saved password was refused, or Bridge's certificate changed) it
  shows a desktop notification with the command that fixes it (Linux and macOS; on Windows, see
  `sorter.log` or run `doctor`).
- **Only Bridge on this computer**: it won't connect to a Bridge address that isn't this computer
  (unless you allow it), and only to the certificate you trusted.

## Commands

| Command | What it does |
|---|---|
| `sleepy-mail-sorter` | The setup wizard the first time, the status after that. |
| `sleepy-mail-sorter setup` | Full setup wizard (re-runnable; every step can be skipped). |
| `sleepy-mail-sorter install-bridge` | Install Proton Mail Bridge (Proton's official package, signature checked). `--download-only <DIR>` only downloads and checks the Linux package; `--package auto\|rpm\|deb`; `--yes`. |
| `sleepy-mail-sorter connect` | Sign in help + save the Bridge password + trust Bridge's certificate. For scripts: `--username <address> --password-stdin --trust-cert` (also `--host`, `--port`, `--cert-file <FILE>` (Bridge's exported `cert.pem`), `--cert-sha256 <HEX>`, `--tls`, `--allow-remote`, `--skip-signin-help`). |
| `sleepy-mail-sorter install-ai` | Install the local AI (Ollama) if needed and download the model. `--small`, `--model <TAG>`, `--yes`. |
| `sleepy-mail-sorter train` | Re-learn from the mail in your folders and labels. |
| `sleepy-mail-sorter preview` | Show what sorting would do, change nothing (same as `sort --dry-run`). `--limit <N>`, `--recheck`. |
| `sleepy-mail-sorter sort` | Sort the Inbox now. `--dry-run`, `--yes`, `--accept-ai` (with `--yes`: also move what only the local AI picked), `--limit <N>`, `--scheduled`, `--recheck`. |
| `sleepy-mail-sorter undo` | Put the last run back (moves mail back to the Inbox, removes labels it added). Run it again to go one run further back. `--yes`. |
| `sleepy-mail-sorter history [COUNT]` | Show the last runs and what they did (default 10). |
| `sleepy-mail-sorter schedule <INTERVAL>` | Sort automatically: `off`, `15m`, `30m`, `1h`, `6h` or `daily`. `--dry-run` prints what would be installed. |
| `sleepy-mail-sorter status` | Is Bridge reachable? Account, model, AI, schedule, last run. |
| `sleepy-mail-sorter doctor` | Check everything and say how to fix each problem. |
| `sleepy-mail-sorter forget` | Delete the saved Bridge password (and optionally all settings and data with `--all`). `--yes`. |

Options for every command: `--no-color` (or set `NO_COLOR`), `-v` / `--verbose` (more detail;
passwords are never shown), `--wait` (wait for Enter before closing; the app-menu entry uses it).
`sleepy-mail-sorter <command> --help` shows the details.

Every question has a non-interactive answer (`--yes` or a flag), and without a terminal the program
never waits for an answer: it stops with exit code **2** and says which flag to use. Exit code **1**
means an error, **0** success.

Environment variables: `SLEEPY_MAIL_SORTER_HOME=<dir>` keeps config, data and the password file in
`<dir>` (handy for testing); `SLEEPY_MAIL_SORTER_OLLAMA_URL=<url>` uses an Ollama you already run
elsewhere; `SLEEPY_MAIL_SORTER_BRIDGE_PASSWORD` gives `connect` the password without a prompt;
`SLEEPY_MAIL_SORTER_NO_KEYRING=1` skips the system keyring (the password goes in the `secret` file);
`SLEEPY_MAIL_SORTER_DRY_INSTALL=1` prints install commands (Bridge, Ollama) instead of running them.

## Automatic sorting

| System | How |
|---|---|
| Linux (systemd) | User timer `sleepy-mail-sorter.timer` + `.service`, running `sleepy-mail-sorter sort --scheduled`. Without systemd, `schedule` prints a crontab line to add. |
| macOS | LaunchAgent `~/Library/LaunchAgents/net.thesleepylabs.sleepy-mail-sorter.plist`. |
| Windows | Task Scheduler task "Sleepy Mail Sorter", started through `conhost.exe --headless` so no console window flashes up (no admin rights needed; Windows 10 21H2 or newer). |

Automatic runs are quiet: they skip when Bridge isn't running and write a line to `sorter.log`. On
Linux (`notify-send`) and macOS they show a desktop notification when they moved something, when
the local AI has new suggestions waiting, or when they can't log in (with the fix). Keep Bridge's
**Open on startup** setting on so they work after a restart.

```bash
systemctl --user list-timers sleepy-mail-sorter.timer    # when is the next run?
sleepy-mail-sorter history                               # what did the last runs do?
```

## Configuration

Settings live in `config.toml` in your settings folder (`~/.config/sleepy-mail-sorter/` on Linux,
`~/Library/Application Support/sleepy-mail-sorter/` on macOS, `%APPDATA%\sleepy-mail-sorter\` on
Windows). The wizard writes it; you can also edit it by hand (`doctor` checks it).

| Setting | Default | Meaning |
|---|---|---|
| `[imap] host`, `port` | `127.0.0.1`, `1143` | Where Bridge listens. |
| `[imap] security` | `starttls` | `starttls` (Bridge's default) or `tls` if you switched Bridge to SSL. |
| `[imap] allow_remote` | `false` | Allow a Bridge address that isn't this computer (not recommended). |
| `[sorting] max_per_run` | `150` | Most emails looked at in one run. |
| `[sorting] batch_size` | `10` | Emails moved per batch (with a short pause between batches). |
| `[sorting] train_per_box` | `300` | Newest emails learned from per folder and label. |
| `[sorting] use_labels` | `true` | Add labels as well as moving to folders. |
| `[sorting] exclude_folders`, `exclude_labels` | empty | Folders and labels never sorted into. |
| `[ai] enabled`, `model` | `false`, `qwen3:4b-instruct-2507-q4_K_M` | The local AI. |
| `[ai] url` | empty | An Ollama you already run (empty = use or start one on this computer). Must be on this computer unless `allow_remote` is on. |
| `[ai] auto_move` | `false` | Let automatic runs and `sort --yes` move emails to a folder only the AI picked. Off: those wait as suggestions until you say yes in `sort`. |
| `[ai] allow_remote` | `false` | Allow an `[ai] url` (or `SLEEPY_MAIL_SORTER_OLLAMA_URL`) that isn't this computer. The email text would be sent there. |
| `[schedule] interval` | `off` | Set it with `sleepy-mail-sorter schedule`. |

**The Bridge password** is kept in your system keyring (Secret Service on Linux, Keychain on macOS,
Credential Manager on Windows). If there is no working keyring (for example KDE Wallet is turned
off), it goes in a `secret` file next to `config.toml` that only you can read, and the program says
so. To use KDE Wallet instead: System Settings > KDE Wallet, tick *Enable the KDE wallet subsystem*
and *Use KWallet for the Secret Service interface*, click Apply, then run `sleepy-mail-sorter
connect` again.

**Data** (what it learned, the run history for undo, the private Ollama and AI model) lives in
`~/.local/share/sleepy-mail-sorter/` on Linux (the matching data folder on macOS and Windows).

## Requirements

| What | Why | Notes |
|---|---|---|
| A **paid** Proton Mail plan | Bridge needs one | For example Mail Plus or Proton Unlimited. |
| [Proton Mail Bridge](https://proton.me/mail/bridge) | Lets programs on this computer read your mail safely | The wizard installs it. Keep it running (turn on *Open on startup*). |
| Linux, macOS or Windows | | Tested on Fedora/Nobara Linux. |
| Rust 1.89 or newer | Only to build from source | `./install.sh` offers to install it with rustup if needed. |
| systemd user session (Linux) | Only for automatic sorting | Without it, use the crontab line `schedule` prints. |
| About 4 GB of disk space | Only for the local AI | Ollama plus the normal model. The small model needs less. A graphics card helps but isn't needed. |
| `notify-send` (Linux) | Optional | Desktop notifications from automatic runs. |

## Troubleshooting

| Problem | Fix |
|---|---|
| **"Bridge isn't running"** | Open Proton Mail Bridge and wait until your account shows as connected. |
| **The password is refused** | Use the **Bridge password** from Bridge's *Mailbox details*, not your Proton password. Run `sleepy-mail-sorter connect` again. |
| **"Bridge's certificate has changed"** | Normal after reinstalling Bridge or resetting its settings. In Bridge, open Settings > Advanced settings > Export TLS certificates and save them in a folder, then run `sleepy-mail-sorter connect --cert-file <that folder>/cert.pem`: it trusts the new certificate only if it's exactly Bridge's. |
| **"Bridge renumbered your Inbox"** | Bridge re-synced while a run was going. Nothing after that point was changed; run `sleepy-mail-sorter sort` again for a fresh plan. |
| **An email went to the wrong folder** | `sleepy-mail-sorter undo` puts the whole last run back. Move it by hand in Proton Mail; the learner learns from that at its next training. |
| **It leaves too much in the Inbox** | File a few more emails by hand into each folder, then run `sleepy-mail-sorter train`. Or turn on the local AI (`install-ai`). |
| **A folder is flagged "empty"** | Put at least 5 emails in it so the learner can learn it, or let the local AI handle it. |
| **The AI is slow** | Use the small model: `sleepy-mail-sorter install-ai --small`. |
| **`command not found: sleepy-mail-sorter`** | `~/.local/bin` isn't in your PATH. Add `export PATH="$HOME/.local/bin:$PATH"` to `~/.bashrc`, then open a new terminal. |
| **Anything else** | Run `sleepy-mail-sorter doctor`: it checks everything and says how to fix each problem. Still stuck? [Open an issue](https://github.com/TheSleepyLabs/sleepy-mail-sorter/issues). |

## Privacy & security

- Your mail is read through Bridge on **this computer** only. There is **no telemetry** and no
  server of ours. The only internet traffic is downloading Bridge from proton.me, and (if you
  turn on the AI) Ollama from GitHub and the model from ollama.com.
- The Ollama this program starts listens only on `127.0.0.1` and is stopped after each run. An
  `[ai] url` that isn't this computer is refused unless you set `allow_remote = true` under `[ai]`
  (that Ollama would get the email text).
- Downloads (Bridge, Ollama) only use `https://`, also when the server redirects. The Ollama
  archive is checked against its published SHA-256 before anything in it is unpacked.
- Bridge's certificate: the first time, it shows you who made it and its fingerprint and asks
  (the answer defaults to no). To compare it automatically with Bridge's own, export it in Bridge
  (Settings > Advanced settings > Export TLS certificates) and run `connect --cert-file
  <folder>/cert.pem`.
- Email text is treated as untrusted: it only ever goes to the local model, which can only answer
  with your real folder and label names.
- The Bridge password is never printed or written to a log (`--verbose` hides it too).
- Every line of code is in this repository. Report security problems privately (see
  [SECURITY.md](SECURITY.md)).

## Uninstall

```bash
./uninstall.sh            # remove the program and automatic sorting, keep your settings
./uninstall.sh --purge    # also remove the saved password, settings, history, Ollama and the model
```

On Windows: `powershell -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall`.
Your email is never touched by uninstalling, and Proton Mail Bridge stays installed.

## Contributing

Bug reports and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md).
`tests/fake-bridge/` runs a fake Bridge on your computer with a made-up mailbox, so you don't need
a Proton account to work on it.

## License

[MIT](LICENSE) © 2026 The Sleepy Labs

# Changelog

All notable changes to **Sleepy Mail Sorter** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [0.1.2] - 2026-12-13

### Fixed
- Sorting a big mailbox was very slow: before adding a label, the app searched the label
  for each email separately, and Bridge takes about 3 seconds per search on a large
  mailbox (a 1000-email run took over 40 minutes). It now reads each label's list of
  emails once per run, and before each batch only fetches what arrived in it since.
- `undo` had the same problem (one search per email); it now reads each folder and label
  once, and still checks each email's Message-ID right before putting it back.
- A label deleted in Proton while a run is starting is now left out with a warning instead
  of stopping the whole run.
- Labels an email already has are left out of the plan (Proton shows labelled emails in
  the Inbox too, so the learner often picked a label that was already there). The preview
  says how many were left out.

## [0.1.1] - 2026-12-13

### Fixed
- Sorting stopped with "Bye Response: no explanation given" on real Proton Mail Bridge
  mailboxes. Bridge sends sender names with non-ASCII characters (a curly apostrophe,
  accents, emoji) as raw UTF-8 inside ENVELOPE, which the IMAP parser rejects. Message-IDs
  are now read from the raw header line instead, which always arrives in a form any
  characters can travel in. Checked read-only against a real Bridge Inbox of about 35,000 emails.
- The setup wizard no longer ends with "All set." when a step failed: it names the steps
  that didn't work and says when nothing has been sorted yet.

## [0.1.0] - 2026-12-12

### Added
- First release.
- Setup wizard: installs Proton Mail Bridge (Proton's official package, signature checked against
  Proton's key built into the program), helps you sign in, trusts Bridge's certificate on first
  use, lets you pick folders and labels, optional local AI, learn + preview, automatic sorting.
- Sorting from your own filing: sender memory, a naive Bayes learner for folders (with an
  "unfiled mail" class, so mail that belongs nowhere stays in the Inbox) and one per label.
- Optional local AI (Ollama, `qwen3:4b-instruct-2507-q4_K_M` or the small `qwen3:1.7b`) for the
  emails the learner isn't sure about; installed privately on Linux, checksum checked.
- `preview`, `sort`, `undo`, `history`, `train`, `status`, `doctor`, `forget`, `schedule`
  (systemd user timer, macOS LaunchAgent, Windows Task Scheduler).
- Safety: never deletes, refuses servers without `MOVE`, preview before the first real run, at
  most 150 emails per run in small batches, one run at a time, full undo log.
- `install.sh` / `uninstall.sh` (Linux, macOS), `install.ps1` (Windows), app-menu entry and icon.
- Before every batch it checks the Inbox wasn't renumbered (UIDVALIDITY) and that each email's
  Message-ID still matches the plan; undo matches Message-IDs exactly.
- Folders picked only by the local AI are suggestions: `sort` asks about them, automatic runs keep
  them for later (`[ai] auto_move` to move them anyway; `sort --yes --accept-ai`).
- Desktop notification (Linux, macOS) when an automatic run can't log in, with the fix.
- `connect --cert-file` compares Bridge's certificate with the one exported from Bridge.
- `[ai] allow_remote`: an Ollama that isn't on this computer is refused by default.

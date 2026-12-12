# Security policy

## Reporting a problem

If you find a security problem in Sleepy Mail Sorter (for example a way it could leak the Bridge
password, delete or lose mail, move mail somewhere it shouldn't, or be tricked by the text of an
email), please **don't open a public issue**. Instead, use GitHub's private
[**Report a vulnerability**](https://github.com/TheSleepyLabs/sleepy-mail-sorter/security/advisories/new)
form.

Please include what you found, how to reproduce it, and which version you're using
(`sleepy-mail-sorter --version`). You'll get a reply as soon as possible, usually within a week.

Problems in Proton Mail Bridge or Proton's services go to
[Proton](https://proton.me/security/bug-bounty). Problems in Ollama go to
[Ollama](https://github.com/ollama/ollama/security).

## What this tool does with your mail and login

- It reads mail only through Proton Mail Bridge on this computer (`127.0.0.1`), over STARTTLS,
  and only accepts the Bridge certificate you trusted during setup.
- The **Bridge password** (not your Proton password) is kept in your system keyring, or, if there
  is no working keyring, in a file only you can read (`secret`, mode 600). It is never printed or
  logged, and `--verbose` hides the login line.
- It never deletes mail. The code has one gate for "remove" (`assert_label_mailbox`): it allows
  removing a mail only from inside a `Labels/...` mailbox, which in Proton just removes that label.
  It never runs a plain `EXPUNGE`. Moves go through a second gate (`assert_move_allowed`): Inbox to
  `Folders/...` when sorting and back again for undo, nothing else.
- Email text is untrusted. It only goes to the local AI (if turned on), wrapped as data with an
  instruction never to follow it. The answer must match a JSON schema and is checked against
  your real folder and label names before anything is done.
- Downloads are checked before use: Proton Mail Bridge against Proton's signing key (built into
  the program, fingerprint `D51E64D3E63EDC3EEF7864CEE2C75D68E6234B07`, checked again at runtime),
  and Ollama against the SHA-256 checksums published with its release.
- The Ollama it starts listens on `127.0.0.1` only and is stopped after each run.

## Supported versions

Only the latest release gets fixes.

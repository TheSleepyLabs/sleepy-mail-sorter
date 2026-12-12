//! Command-line interface (clap). Every interactive question has a flag so the
//! program can be scripted; see `ui::require_tty` for what happens without a terminal.

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "sleepy-mail-sorter",
    version,
    about = "Sorts your Proton Mail Inbox into your own folders and labels, on this computer.",
    long_about = "Sleepy Mail Sorter reads your Inbox through Proton Mail Bridge and files each \
email into the folders and labels you already made in Proton Mail. It learns from the mail \
already in those folders, and can ask a small local AI (Ollama) when it is unsure. Nothing is \
sent to any cloud service. It never deletes anything, and `undo` puts the last run back.\n\n\
Run it without a command to start the setup wizard (first time) or see the status.",
    after_help = "Environment: SLEEPY_MAIL_SORTER_HOME=<dir> keeps config, data and the password \
file in <dir>; SLEEPY_MAIL_SORTER_OLLAMA_URL=<url> uses a different Ollama; NO_COLOR turns \
colours off."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Turn colours off (same as setting NO_COLOR)
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Show more detail (passwords are never shown)
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Wait for Enter before closing (the app-menu entry uses this so the window stays open)
    #[arg(long, global = true)]
    pub wait: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Full setup wizard (re-runnable; every step can be skipped)
    Setup,
    /// Install Proton Mail Bridge (Proton's official package, signature checked)
    InstallBridge(InstallBridgeArgs),
    /// Sign in help + save the Bridge password + trust Bridge's certificate
    Connect(ConnectArgs),
    /// Install the local AI (Ollama) if needed and download the model
    InstallAi(InstallAiArgs),
    /// Re-learn from the mail in your folders and labels
    Train,
    /// Show what sorting would do, change nothing (same as `sort --dry-run`)
    Preview(PreviewArgs),
    /// Sort the Inbox now
    Sort(SortArgs),
    /// Put the last run back (moves mail back to the Inbox, removes labels it added)
    Undo(UndoArgs),
    /// Show the last runs and what they did
    History(HistoryArgs),
    /// Sort automatically: off, 15m, 30m, 1h, 6h or daily
    Schedule(ScheduleArgs),
    /// Is Bridge reachable? Account, model, AI, schedule, last run
    Status,
    /// Check everything and say how to fix each problem
    Doctor,
    /// Delete the saved Bridge password (and optionally all settings and data)
    Forget(ForgetArgs),
}

#[derive(Debug, Args)]
pub struct InstallBridgeArgs {
    /// Only download and verify the Linux package into DIR; install nothing
    #[arg(long, value_name = "DIR")]
    pub download_only: Option<PathBuf>,
    /// Don't ask before installing
    #[arg(short, long)]
    pub yes: bool,
    /// Linux package type to download: auto, rpm or deb
    #[arg(long, value_name = "TYPE", default_value = "auto")]
    pub package: String,
}

#[derive(Debug, Args, Default)]
pub struct ConnectArgs {
    /// Bridge's IMAP address (default 127.0.0.1)
    #[arg(long)]
    pub host: Option<String>,
    /// Bridge's IMAP port (default 1143)
    #[arg(long)]
    pub port: Option<u16>,
    /// IMAP username (your Proton email address)
    #[arg(long)]
    pub username: Option<String>,
    /// Read the Bridge password from the first line of standard input
    #[arg(long)]
    pub password_stdin: bool,
    /// Trust the certificate Bridge shows without asking
    #[arg(long)]
    pub trust_cert: bool,
    /// Only trust a certificate with this SHA-256 fingerprint (hex, colons allowed)
    #[arg(long, value_name = "HEX")]
    pub cert_sha256: Option<String>,
    /// Only trust the certificate in this file (Bridge > Settings > Advanced settings > Export TLS certificates: cert.pem)
    #[arg(long, value_name = "FILE", conflicts_with = "cert_sha256")]
    pub cert_file: Option<PathBuf>,
    /// Use implicit TLS instead of STARTTLS (if you switched Bridge to "SSL")
    #[arg(long)]
    pub tls: bool,
    /// Allow a Bridge address that is not this computer (not recommended)
    #[arg(long)]
    pub allow_remote: bool,
    /// Skip the "sign in to Bridge" help and go straight to the password
    #[arg(long)]
    pub skip_signin_help: bool,
}

#[derive(Debug, Args)]
pub struct InstallAiArgs {
    /// Model to download (default qwen3:4b-instruct-2507-q4_K_M)
    #[arg(long, value_name = "TAG")]
    pub model: Option<String>,
    /// Use the small model qwen3:1.7b (for slow or low-memory computers)
    #[arg(long, conflicts_with = "model")]
    pub small: bool,
    /// Don't ask before downloading
    #[arg(short, long)]
    pub yes: bool,
}

#[derive(Debug, Args, Default, Clone)]
pub struct PreviewArgs {
    /// Look at no more than N emails
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// Look again at emails that were left in the Inbox before
    #[arg(long)]
    pub recheck: bool,
}

#[derive(Debug, Args, Default, Clone)]
pub struct SortArgs {
    /// Show the plan only, change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Don't ask, just do it
    #[arg(short, long)]
    pub yes: bool,
    /// Look at no more than N emails
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// Run from the timer: quiet, never asks, skips if Bridge isn't running
    #[arg(long)]
    pub scheduled: bool,
    /// Look again at emails that were left in the Inbox before
    #[arg(long)]
    pub recheck: bool,
    /// With --yes: also move the emails only the local AI picked a folder for (otherwise they wait as suggestions)
    #[arg(long)]
    pub accept_ai: bool,
}

#[derive(Debug, Args)]
pub struct UndoArgs {
    /// Don't ask, just put it back
    #[arg(short, long)]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct HistoryArgs {
    /// How many runs to show
    #[arg(default_value_t = 10)]
    pub count: usize,
}

#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// off, 15m, 30m, 1h, 6h or daily
    pub interval: String,
    /// Print what would be installed, change nothing
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct ForgetArgs {
    /// Also delete settings, the learned model and the run history
    #[arg(long)]
    pub all: bool,
    /// Don't ask
    #[arg(short, long)]
    pub yes: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_sort_flags() {
        let cli = Cli::parse_from([
            "sleepy-mail-sorter",
            "sort",
            "--dry-run",
            "--limit",
            "5",
            "--recheck",
        ]);
        match cli.command {
            Some(Command::Sort(a)) => {
                assert!(a.dry_run && a.recheck && !a.yes);
                assert_eq!(a.limit, Some(5));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

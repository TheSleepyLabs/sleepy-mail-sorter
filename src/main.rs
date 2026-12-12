//! Sleepy Mail Sorter: sorts your Proton Mail Inbox into your own folders and labels,
//! on your own computer. See docs/DESIGN.md.

mod ai;
mod ai_install;
mod bridge_install;
mod cli;
mod commands;
mod config;
mod connect;
mod decide;
mod history;
mod imap;
mod learner;
mod lock;
mod mail;
mod net;
mod paths;
mod schedule;
mod secrets;
mod session;
mod signature;
mod sorter;
mod sys;
#[cfg(test)]
mod testutil;
mod train;
mod ui;
mod undo;
mod wizard;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Command, SortArgs};
use config::Config;
use paths::Paths;
use std::process::ExitCode;

fn dispatch(paths: &Paths, cmd: Option<Command>) -> Result<()> {
    match cmd {
        None => {
            if Config::load(paths)?.is_some_and(|c| c.is_connected()) {
                commands::run_status(paths)
            } else {
                wizard::run(paths)
            }
        }
        Some(Command::Setup) => wizard::run(paths),
        Some(Command::InstallBridge(a)) => {
            ui::header();
            bridge_install::run(paths, &a).map(|_| ())
        }
        Some(Command::Connect(a)) => {
            ui::header();
            connect::run(paths, &a, false)
        }
        Some(Command::InstallAi(a)) => {
            ui::header();
            let mut cfg = Config::load_or_default(paths)?;
            ai_install::run(paths, &mut cfg, &a).map(|_| ())
        }
        Some(Command::Train) => commands::run_train(paths),
        Some(Command::Preview(a)) => commands::run_sort(
            paths,
            &SortArgs {
                dry_run: true,
                limit: a.limit,
                recheck: a.recheck,
                ..Default::default()
            },
        )
        .map(|_| ()),
        Some(Command::Sort(a)) => commands::run_sort(paths, &a).map(|_| ()),
        Some(Command::Undo(a)) => commands::run_undo(paths, a.yes),
        Some(Command::History(a)) => commands::run_history(paths, a.count),
        Some(Command::Schedule(a)) => {
            let mut cfg = Config::load_or_default(paths)?;
            schedule::set(paths, &mut cfg, a.interval.trim(), a.dry_run)
        }
        Some(Command::Status) => commands::run_status(paths),
        Some(Command::Doctor) => commands::run_doctor(paths),
        Some(Command::Forget(a)) => commands::run_forget(paths, &a),
    }
}

fn main() -> ExitCode {
    // Behave like other command-line tools when piped into `head` (exit quietly).
    #[cfg(unix)]
    // SAFETY: called first thing, before any other threads exist.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    ui::init(cli.no_color, cli.verbose);
    // rustls needs one crypto provider for the whole process (Bridge TLS + downloads).
    let _ = rustls::crypto::CryptoProvider::install_default((*imap::tls::provider()).clone());

    let wait = cli.wait;
    let result = Paths::detect().and_then(|p| {
        p.ensure_dirs()?;
        dispatch(&p, cli.command)
    });
    let code = report(result);
    if wait {
        ui::blank();
        let _ = ui::pause("Press Enter to close this window.");
    }
    code
}

fn report(result: anyhow::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.downcast_ref::<ui::NeedsInput>().is_some() => {
            eprintln!("{} {e}", ui::ember("!"));
            ExitCode::from(2)
        }
        Err(e) => {
            if ui::is_quiet() {
                // Scheduled run: leave a trace in the log too.
                if let Ok(p) = Paths::detect() {
                    let line = format!(
                        "{} Failed: {e:#}",
                        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
                    );
                    let _ = paths::append_log(&p.log_file(), &line, 2000);
                }
            }
            eprintln!("{} {}", ui::ember("Error:"), ui::moon(&format!("{e:#}")));
            ExitCode::from(1)
        }
    }
}

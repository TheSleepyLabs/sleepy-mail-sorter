//! The commands that work on your mail: train, preview/sort, undo, history, status,
//! doctor, forget.

use crate::ai::{self, Classifier};
use crate::ai_install;
use crate::bridge_install;
use crate::cli::{ForgetArgs, SortArgs};
use crate::config::{Config, pretty_fingerprint};
use crate::decide::Thresholds;
use crate::history::{self, Decided, RunKind, RunLog, Suggestion, Suggestions};
use crate::imap::conn::{BridgeDown, CertMismatch, LoginFailed};
use crate::lock;
use crate::paths::{Paths, append_log};
use crate::schedule;
use crate::secrets;
use crate::session;
use crate::sorter::{self, LazyAi, PlanOptions};
use crate::sys;
use crate::train;
use crate::ui;
use crate::undo;
use anyhow::{Result, bail};
use chrono::{Local, Utc};
use std::collections::HashSet;
use std::time::Duration;

const LOG_LINES: usize = 2000;
const BATCH_PAUSE: Duration = Duration::from_millis(200);

/// A line for `sorter.log` (scheduled runs) and the terminal.
fn note(paths: &Paths, scheduled: bool, msg: &str) {
    if scheduled {
        let line = format!("{} {msg}", Local::now().format("%Y-%m-%d %H:%M:%S"));
        let _ = append_log(&paths.log_file(), &line, LOG_LINES);
        println!("{msg}");
    } else {
        ui::info(msg);
    }
}

/// Explain the common connection problems in plain words. (A `BridgeDown` error already
/// says to open Bridge.)
fn explain_connect_error(e: anyhow::Error) -> anyhow::Error {
    if let Some(LoginFailed(why)) = e.downcast_ref::<LoginFailed>() {
        anyhow::anyhow!(
            "Bridge didn't accept the saved username/password ({why}). Run `sleepy-mail-sorter \
             connect` and enter the IMAP username and Bridge password from Bridge's mailbox details \
             (not your Proton password)."
        )
    } else {
        e
    }
}

pub fn run_train(paths: &Paths) -> Result<()> {
    let cfg = session::load_config(paths)?;
    let _lock = lock::acquire(&paths.lock_file())?;
    let mut acct = session::connect(paths, &cfg).map_err(explain_connect_error)?;
    train::require_folders(&acct)?;
    let model = train::ensure_model(&mut acct, &cfg, paths, true)?;
    acct.mail.logout();
    train::print_summary(&model, &acct.all_folders, &acct.labels);
    ui::blank();
    ui::ok(&format!("Learned from {} emails.", model.all.docs));
    Ok(())
}

/// The AI starter for a run: only if turned on, started on first use.
fn lazy_ai<'a>(paths: &'a Paths, cfg: &'a Config, model: &'a crate::learner::Model) -> LazyAi<'a> {
    if !cfg.ai.enabled {
        return LazyAi::off();
    }
    LazyAi::new(move || {
        Ok(ai::start(paths, cfg)?.map(|mut o| {
            o.examples = model.examples.clone();
            Box::new(o) as Box<dyn Classifier>
        }))
    })
}

/// `sort` and `preview`. Returns the number of emails changed.
pub fn run_sort(paths: &Paths, args: &SortArgs) -> Result<usize> {
    sort_with(paths, args, false)
}

/// `always_ask`: ask before changing anything even after the first confirmed run (wizard).
pub fn sort_with(paths: &Paths, args: &SortArgs, always_ask: bool) -> Result<usize> {
    if args.scheduled {
        ui::set_quiet(true);
    }
    let mut cfg = session::load_config(paths)?;
    let _lock = match lock::acquire(&paths.lock_file()) {
        Ok(l) => l,
        Err(e) if args.scheduled && e.downcast_ref::<lock::Busy>().is_some() => {
            note(paths, true, &format!("Skipped: {e}"));
            return Ok(0);
        }
        Err(e) => return Err(e),
    };
    if args.scheduled && !args.dry_run && !cfg.sorting.first_run_confirmed {
        note(
            paths,
            true,
            "Waiting for you: run `sleepy-mail-sorter sort` once and say yes to the preview; \
             until then automatic runs change nothing.",
        );
        return Ok(0);
    }
    let mut acct = match session::connect(paths, &cfg) {
        Ok(a) => a,
        Err(e) if args.scheduled && e.downcast_ref::<BridgeDown>().is_some() => {
            note(paths, true, "Skipped: Proton Mail Bridge isn't running.");
            return Ok(0);
        }
        Err(e) => {
            if args.scheduled {
                alert_connect_problem(paths, &e);
            }
            return Err(explain_connect_error(e));
        }
    };
    if args.scheduled {
        clear_alert(paths);
    }
    train::require_folders(&acct)?;
    let model = train::ensure_model(&mut acct, &cfg, paths, false)?;
    let mut decided = Decided::load(&paths.decided_file());
    let limit = args
        .limit
        .unwrap_or(cfg.sorting.max_per_run)
        .clamp(1, cfg.sorting.max_per_run);
    let opts = PlanOptions {
        limit,
        recheck: args.recheck,
        thresholds: Thresholds::default(),
    };

    let mut plan = {
        let mut ai = lazy_ai(paths, &cfg, &model);
        // The AI (and any Ollama we started) is stopped when `ai` goes out of scope here.
        sorter::make_plan(&mut acct, &model, &decided, &opts, &mut ai)?
    };
    // Suggestions saved by earlier runs, for emails still in the Inbox.
    let mut saved = Suggestions::load(&paths.suggestions_file());
    saved.keep_only(&plan.inbox_ids);
    plan.add_saved_suggestions(&saved.items, &acct.folders);

    if !args.scheduled {
        ui::heading(if args.dry_run {
            "Preview (nothing will change)"
        } else {
            "The plan"
        });
        sorter::show_plan(&plan);
    }
    if args.dry_run {
        ui::info("This was only a preview: nothing was changed.");
        acct.mail.logout();
        return Ok(0);
    }
    if !plan.changes_anything() {
        // Still remember what was looked at, so the AI isn't asked again next time.
        decided.keep_only(&plan.inbox_ids);
        decided
            .ids
            .extend(plan.items.iter().map(|i| i.message_id.clone()));
        decided.save(&paths.decided_file())?;
        saved.save(&paths.suggestions_file())?;
        acct.mail.logout();
        note(paths, args.scheduled, "Nothing to sort right now.");
        return Ok(0);
    }
    let interactive = !args.scheduled && !args.yes && ui::interactive();
    if plan.learner_changes_anything()
        && !args.scheduled
        && !args.yes
        && (always_ask || !cfg.sorting.first_run_confirmed)
    {
        ui::blank();
        if !cfg.sorting.first_run_confirmed {
            ui::info("This is the first time: please check the plan above.");
        }
        let question = if plan.suggestions().is_empty() {
            "Do this now? (you can undo it afterwards)"
        } else {
            "Do this now (not counting the local AI's suggestions)? You can undo it afterwards"
        };
        let go = ui::confirm(
            question,
            false,
            false,
            "Run `sleepy-mail-sorter sort --yes` to agree without being asked.",
        )?;
        if !go {
            acct.mail.logout();
            ui::info("OK, nothing was changed.");
            return Ok(0);
        }
    }

    // The local AI's folder suggestions: which ones to carry out now?
    let (accepted, declined) = decide_suggestions(&plan, &cfg, args, interactive)?;
    let held = plan.hold_back(&accepted);
    let mut new_suggestions = 0;
    saved.remove(&accepted);
    saved.remove(&declined);
    for i in held.iter().filter(|i| !declined.contains(&i.message_id)) {
        let Some(p) = &i.verdict.folder else { continue };
        if saved.put(Suggestion {
            message_id: i.message_id.clone(),
            from: i.from.clone(),
            subject: i.subject.clone(),
            folder: p.dest.real.clone(),
            folder_friendly: p.dest.friendly.clone(),
            reason: p.reason(),
            at: Utc::now(),
        }) {
            new_suggestions += 1;
        }
    }
    let waiting = saved.items.len();

    if !plan.changes_anything() {
        decided.keep_only(&plan.inbox_ids);
        decided
            .ids
            .extend(plan.items.iter().map(|i| i.message_id.clone()));
        decided.save(&paths.decided_file())?;
        saved.save(&paths.suggestions_file())?;
        acct.mail.logout();
        let mut msg = "Nothing moved.".to_string();
        if waiting > 0 {
            msg.push_str(&suggestions_waiting(waiting));
        }
        note(paths, args.scheduled, &msg);
        if args.scheduled && new_suggestions > 0 {
            notify(&format!(
                "The local AI has {waiting} folder suggestion(s) for you. To see them, run: sleepy-mail-sorter sort"
            ));
        }
        return Ok(0);
    }

    let mut log = RunLog::start(&paths.runs_file(), RunKind::Sort, None, args.scheduled)?;
    let out = sorter::apply(
        &mut acct,
        &plan,
        cfg.sorting.batch_size,
        BATCH_PAUSE,
        &mut log,
        &mut decided,
    )?;
    let mut run_note = plan.ai_note.clone();
    if let Some(a) = &out.aborted {
        run_note = Some(a.clone());
    }
    log.end(sorter::end_summary(&plan, &out, run_note))?;
    decided.save(&paths.decided_file())?;
    saved.save(&paths.suggestions_file())?;
    acct.mail.logout();

    if !args.scheduled && !cfg.sorting.first_run_confirmed {
        cfg.sorting.first_run_confirmed = true;
        cfg.save(paths)?;
    }
    let mut msg = format!(
        "Moved {} email(s) into folders, labelled {} email(s), {} stayed in the Inbox.",
        out.moved, out.labelled, out.stayed
    );
    if out.failed > 0 {
        msg.push_str(&format!(
            " {} action(s) failed (see `history`).",
            out.failed
        ));
    }
    if out.gone > 0 {
        msg.push_str(&format!(" {} had already left the Inbox.", out.gone));
    }
    if out.changed > 0 {
        msg.push_str(&format!(
            " {} weren't the same email any more on the server, so I left them alone.",
            out.changed
        ));
    }
    if waiting > 0 {
        msg.push_str(&suggestions_waiting(waiting));
    }
    if let Some(a) = &out.aborted {
        let before = if out.moved + out.labelled > 0 {
            format!(
                " Before that I moved {} and labelled {} email(s) (`sleepy-mail-sorter undo` puts them back).",
                out.moved, out.labelled
            )
        } else {
            " Nothing was changed.".to_string()
        };
        let stop =
            format!("{a}.{before} Run `sleepy-mail-sorter sort` again to make a fresh plan.");
        if args.scheduled {
            note(paths, true, &stop);
        }
        bail!(stop);
    }
    if args.scheduled {
        note(paths, true, &msg);
        let mut body = String::new();
        if out.moved + out.labelled > 0 {
            // Moves and labels are counted separately: one email can be both moved and
            // labelled, so adding them up would count it twice.
            body = format!(
                "Moved {} email(s) and labelled {} email(s). Changed your mind? Run: sleepy-mail-sorter undo",
                out.moved, out.labelled
            );
        }
        if new_suggestions > 0 {
            if !body.is_empty() {
                body.push(' ');
            }
            body.push_str(&format!(
                "The local AI has {waiting} folder suggestion(s) for you: run sleepy-mail-sorter sort to see them."
            ));
        }
        if !body.is_empty() {
            notify(&body);
        }
    } else {
        ui::blank();
        ui::ok(&msg);
        ui::info("Changed your mind? `sleepy-mail-sorter undo` puts it all back.");
    }
    Ok(out.moved + out.labelled)
}

fn suggestions_waiting(n: usize) -> String {
    format!(
        " {n} folder suggestion(s) from the local AI are waiting for you: run `sleepy-mail-sorter sort` to see them."
    )
}

/// Which of the local AI's folder suggestions to carry out now (accepted), and which the
/// user turned down (declined, forgotten). Everything else waits in suggestions.json.
fn decide_suggestions(
    plan: &sorter::Plan,
    cfg: &Config,
    args: &SortArgs,
    interactive: bool,
) -> Result<(HashSet<String>, HashSet<String>)> {
    let sugg = plan.suggestions();
    let all: HashSet<String> = sugg.iter().map(|i| i.message_id.clone()).collect();
    if sugg.is_empty() {
        return Ok((HashSet::new(), HashSet::new()));
    }
    if args.scheduled {
        return Ok(if cfg.ai.auto_move {
            (all, HashSet::new())
        } else {
            (HashSet::new(), HashSet::new())
        });
    }
    if args.yes || !interactive {
        return Ok(if args.accept_ai || cfg.ai.auto_move {
            (all, HashSet::new())
        } else {
            (HashSet::new(), HashSet::new())
        });
    }
    ui::blank();
    let n = sugg.len();
    let pick = ui::select(
        &format!("The local AI suggests moving {n} email(s) (listed above). Move them?"),
        &[
            format!("Yes, move all {n}"),
            "Let me go through them one by one".to_string(),
            "No, leave them in the Inbox".to_string(),
        ],
        1,
        "Use `sort --yes --accept-ai` to move them without being asked.",
    )?;
    match pick {
        0 => Ok((all, HashSet::new())),
        2 => Ok((HashSet::new(), all)),
        _ => {
            let mut yes = HashSet::new();
            let mut no = HashSet::new();
            for i in sugg {
                let to = i
                    .verdict
                    .folder
                    .as_ref()
                    .map(|p| p.dest.friendly.clone())
                    .unwrap_or_default();
                let subject = if i.subject.is_empty() {
                    "(no subject)".to_string()
                } else {
                    ui::trim_to(&i.subject, 50)
                };
                let q = format!("\"{subject}\" from {} -> {to}?", ui::trim_to(&i.from, 40));
                if ui::confirm(&q, true, false, "")? {
                    yes.insert(i.message_id.clone());
                } else {
                    no.insert(i.message_id.clone());
                }
            }
            Ok((yes, no))
        }
    }
}

/// A scheduled run couldn't log in: tell the user on the desktop (not just in the log),
/// but only once per problem until it is fixed.
fn alert_connect_problem(paths: &Paths, e: &anyhow::Error) {
    let body = if e.downcast_ref::<CertMismatch>().is_some() {
        "Bridge's certificate has changed, so automatic sorting stopped. If you reinstalled or \
         reset Bridge, run: sleepy-mail-sorter connect"
            .to_string()
    } else if e.downcast_ref::<LoginFailed>().is_some() {
        "Bridge didn't accept the saved password, so automatic sorting stopped. To fix it, run: \
         sleepy-mail-sorter connect"
            .to_string()
    } else {
        format!(
            "Automatic sorting couldn't connect ({}). To see what's wrong, run: sleepy-mail-sorter doctor",
            ui::trim_to(&format!("{e:#}"), 120)
        )
    };
    note(paths, true, &body);
    let file = paths.alert_file();
    let fresh = std::fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(6 * 3600));
    let same = std::fs::read_to_string(&file).is_ok_and(|old| old == body);
    if same && fresh {
        return;
    }
    let _ = crate::paths::write_private(&file, body.as_bytes());
    notify(&body);
}

fn clear_alert(paths: &Paths) {
    let _ = std::fs::remove_file(paths.alert_file());
}

/// Desktop notification. Linux: notify-send (if installed); macOS: osascript. Never
/// fails the run (Windows: the log only).
fn notify(body: &str) {
    let mut cmd = if cfg!(target_os = "linux") && sys::which("notify-send").is_some() {
        let mut c = std::process::Command::new("notify-send");
        c.args(["--app-name=Sleepy Mail Sorter", "Sleepy Mail Sorter", body]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("osascript");
        c.args(["-e", &macos_notification_script(body)]);
        c
    } else {
        return;
    };
    let _ = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// AppleScript `display notification`, with the text as a safely escaped string.
fn macos_notification_script(body: &str) -> String {
    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace(['\r', '\n'], " ")
    };
    format!(
        "display notification \"{}\" with title \"Sleepy Mail Sorter\"",
        esc(body)
    )
}

pub fn run_undo(paths: &Paths, assume_yes: bool) -> Result<()> {
    let cfg = session::load_config(paths)?;
    let _lock = lock::acquire(&paths.lock_file())?;
    let runs = history::read_runs(&paths.runs_file())?;
    let Some(run) = history::last_undoable(&runs).cloned() else {
        ui::ok("There's nothing to undo.");
        return Ok(());
    };
    // Each undo goes one run further back. If the newest run was already undone, say
    // so clearly and don't default to yes.
    let older = history::last_sort(&runs).is_some_and(|latest| latest.id != run.id);
    ui::info(&format!("This puts back {}.", undo::describe(&run)));
    if older {
        ui::warn(
            "Your latest sort was already undone (or had nothing to put back), so this goes \
             further back to an older run.",
        );
    }
    let question = if older {
        "Put that older run back too?"
    } else {
        "Put it back now?"
    };
    if !ui::confirm(
        question,
        !older,
        assume_yes,
        "Run `sleepy-mail-sorter undo --yes` to agree without being asked.",
    )? {
        ui::info("OK, nothing was changed.");
        return Ok(());
    }
    let mut acct = session::connect(paths, &cfg).map_err(explain_connect_error)?;
    let mut decided = Decided::load(&paths.decided_file());
    let mut log = undo::start_log(&paths.runs_file(), &run)?;
    let out = undo::undo_run(
        &mut acct,
        &run,
        &mut log,
        &mut decided,
        cfg.sorting.batch_size,
    )?;
    decided.save(&paths.decided_file())?;
    acct.mail.logout();
    ui::ok(&format!(
        "Put {} email(s) back in the Inbox and took {} label(s) off {} email(s).",
        out.moved_back, out.labels_removed, out.unlabelled_emails
    ));
    if out.not_found > 0 {
        ui::info(&format!(
            "{} email(s) weren't where I left them (you probably moved them yourself), so I left them alone.",
            out.not_found
        ));
    }
    if out.failed > 0 {
        ui::warn(&format!(
            "{} couldn't be put back; run `undo` again to retry.",
            out.failed
        ));
    }
    Ok(())
}

pub fn run_history(paths: &Paths, count: usize) -> Result<()> {
    let runs = history::read_runs(&paths.runs_file())?;
    if runs.is_empty() {
        ui::info("No runs yet.");
        return Ok(());
    }
    for run in runs.iter().rev().take(count.max(1)) {
        let kind = match (run.kind, run.scheduled) {
            (RunKind::Undo, _) => "Undo",
            (RunKind::Sort, true) => "Automatic sort",
            (RunKind::Sort, false) => "Sort",
        };
        let summary = match (&run.end, run.kind) {
            (Some(e), RunKind::Sort) => format!(
                "looked at {}, moved {}, labelled {} email(s), {} stayed{}{}",
                e.looked_at,
                e.moved,
                e.labelled,
                e.stayed,
                if e.failed > 0 {
                    format!(", {} failed", e.failed)
                } else {
                    String::new()
                },
                if e.note.as_deref() == Some(sorter::RENUMBERED) {
                    " (stopped early: Bridge renumbered the Inbox)"
                } else {
                    ""
                }
            ),
            (Some(e), RunKind::Undo) => format!(
                "moved {} back, took off {} label(s){}",
                e.moved,
                e.labelled,
                if e.stayed > 0 {
                    format!(", {} not found", e.stayed)
                } else {
                    String::new()
                }
            ),
            (None, _) => "did not finish".into(),
        };
        ui::say(&format!(
            "{} {} {}",
            ui::lilac_bold(&run.local_time()),
            ui::moon_bold(kind),
            ui::mist(&format!("- {summary}"))
        ));
        for a in run.actions.iter().take(25) {
            let what = match a.kind {
                history::ActionKind::Move => format!("-> {}", a.dest_friendly),
                history::ActionKind::Label => format!("+ label {}", a.dest_friendly),
            };
            let status = match a.status {
                history::Status::Done => ui::green("done"),
                history::Status::Undone => ui::mist("undone"),
                history::Status::Pending => ui::ember("interrupted"),
                history::Status::Failed => ui::ember("failed"),
                history::Status::NotFound => ui::mist("not found at undo"),
                history::Status::UndoFailed => ui::ember("undo failed"),
            };
            ui::say(&format!(
                "    {} {} {}",
                ui::moon(&ui::trim_to(&a.subject, 44)),
                ui::lilac(&what),
                status
            ));
        }
        if run.actions.len() > 25 {
            ui::info(&format!("    ...and {} more", run.actions.len() - 25));
        }
    }
    Ok(())
}

fn bridge_port_open(cfg: &Config) -> bool {
    use std::net::ToSocketAddrs;
    let Ok(mut addrs) = (cfg.imap.host.as_str(), cfg.imap.port).to_socket_addrs() else {
        return false;
    };
    addrs.any(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok())
}

pub fn run_status(paths: &Paths) -> Result<()> {
    ui::header();
    let Some(cfg) = Config::load(paths)? else {
        ui::info("Not set up yet. Run `sleepy-mail-sorter setup` to start.");
        return Ok(());
    };
    let row = |k: &str, v: String| ui::say(&format!("  {} {}", ui::mist(&format!("{k:<14}")), v));
    row(
        "Account",
        if cfg.imap.username.is_empty() {
            ui::ember("not connected")
        } else {
            ui::moon(&cfg.imap.username)
        },
    );
    row(
        "Bridge",
        if bridge_port_open(&cfg) {
            ui::green(&format!("running ({}:{})", cfg.imap.host, cfg.imap.port))
        } else {
            ui::ember(&format!(
                "not reachable at {}:{} (is Bridge open?)",
                cfg.imap.host, cfg.imap.port
            ))
        },
    );
    let pw = if cfg.imap.username.is_empty() {
        None
    } else {
        secrets::load(paths, &cfg.imap.username).ok().flatten()
    };
    row(
        "Password",
        match pw {
            Some((_, store)) => ui::moon(&format!("saved in {}", store.describe(paths))),
            None => ui::ember("not saved"),
        },
    );
    row(
        "Learned",
        match train::load_model(paths) {
            Some(m) => ui::moon(&format!(
                "{} emails, {} folders ({})",
                m.all.docs,
                m.learnable_folders().len(),
                m.trained_at.with_timezone(&Local).format("%d %b %H:%M")
            )),
            None => ui::mist("not yet"),
        },
    );
    row(
        "Local AI",
        if cfg.ai.enabled {
            ui::moon(&format!(
                "on, {} - {}",
                cfg.ai.model,
                ai_install::describe(&ai::find(paths, &cfg))
            ))
        } else {
            ui::mist("off (the learner works alone)")
        },
    );
    row("Automatic", ui::moon(&schedule::status_line(&cfg)));
    let runs = history::read_runs(&paths.runs_file()).unwrap_or_default();
    row(
        "Last run",
        match runs.iter().rev().find(|r| r.kind == RunKind::Sort) {
            Some(r) => ui::moon(&format!(
                "{} - {}{}",
                r.local_time(),
                r.end
                    .as_ref()
                    .map(|e| format!("moved {}, labelled {} email(s)", e.moved, e.labelled))
                    .unwrap_or_else(|| "did not finish".into()),
                if r.was_undone() { " (undone)" } else { "" }
            )),
            None => ui::mist("never"),
        },
    );
    if !cfg.sorting.first_run_confirmed && cfg.is_connected() {
        ui::blank();
        ui::info("Next: run `sleepy-mail-sorter sort` to see the first plan and say yes to it.");
    }
    Ok(())
}

struct Doctor {
    problems: usize,
}

impl Doctor {
    fn good(&self, msg: &str) {
        ui::ok(msg);
    }
    fn bad(&mut self, msg: &str, fix: &str) {
        self.problems += 1;
        ui::warn(msg);
        ui::say(&format!("    {} {}", ui::mist("Fix:"), ui::moon(fix)));
    }
}

pub fn run_doctor(paths: &Paths) -> Result<()> {
    ui::header();
    let mut d = Doctor { problems: 0 };
    ui::info(&format!("Settings: {}", paths.config_file().display()));
    ui::info(&format!("Data:     {}", paths.data_dir.display()));
    match bridge_install::detect_installed() {
        Some(w) => d.good(&format!("Proton Mail Bridge is installed ({w})")),
        None => d.bad(
            "Proton Mail Bridge isn't installed (or I can't find it)",
            "sleepy-mail-sorter install-bridge",
        ),
    }
    let cfg = match Config::load(paths) {
        Ok(Some(c)) => c,
        Ok(None) => {
            d.bad("Not set up yet", "sleepy-mail-sorter setup");
            bail!("{} problem(s) found", d.problems);
        }
        Err(e) => {
            d.bad(
                &format!("The settings file can't be read: {e}"),
                "fix or delete config.toml, then run setup",
            );
            bail!("{} problem(s) found", d.problems);
        }
    };
    if !cfg.is_connected() {
        d.bad("No mail account connected", "sleepy-mail-sorter connect");
    }
    if bridge_port_open(&cfg) {
        d.good(&format!(
            "Bridge answers on {}:{}",
            cfg.imap.host, cfg.imap.port
        ));
    } else {
        d.bad(
            &format!("Nothing answers on {}:{}", cfg.imap.host, cfg.imap.port),
            "open Proton Mail Bridge and sign in; turn on \"Open on startup\" in its settings",
        );
    }
    match secrets::keyring_status() {
        Ok(()) => d.good("The system keyring works"),
        Err(_) if !secrets::keyring_allowed() => ui::info(&format!(
            "The system keyring is turned off by {}; the password is kept in a private file instead.",
            secrets::NO_KEYRING_ENV
        )),
        Err(e) => ui::info(&format!(
            "The system keyring isn't available ({e}); the password is kept in a private file instead. {}",
            secrets::keyring_help()
        )),
    }
    if secrets::file_is_private(paths) == Some(false) {
        d.bad(
            "The password file can be read by others",
            &format!("chmod 600 {}", paths.secret_file().display()),
        );
    }
    if cfg.is_connected() {
        match session::connect(paths, &cfg) {
            Ok(mut acct) => {
                d.good("Logged in to Bridge (certificate matches the one you trusted)");
                for cap in ["MOVE", "UIDPLUS"] {
                    if !acct.mail.has_cap(cap) {
                        d.bad(
                            &format!("Bridge doesn't offer {cap}"),
                            "update Proton Mail Bridge",
                        );
                    }
                }
                d.good(&format!(
                    "Found {} folder(s) and {} label(s) to sort into ({} folder(s) excluded)",
                    acct.folders.len(),
                    acct.labels.len(),
                    acct.all_folders.len() - acct.folders.len()
                ));
                if acct.folders.is_empty() && acct.labels.is_empty() {
                    d.bad(
                        "No folders or labels to sort into",
                        "make some in Proton Mail, then run setup",
                    );
                }
                match train::retrain_reason(train::load_model(paths).as_ref(), &acct.signature()) {
                    None => d.good("The learner is up to date"),
                    Some(r) => {
                        ui::info(&format!("The learner will re-learn on the next run ({r})"))
                    }
                }
                acct.mail.logout();
            }
            Err(e) if e.downcast_ref::<CertMismatch>().is_some() => {
                d.bad(&e.to_string(), "sleepy-mail-sorter connect")
            }
            Err(e) if e.downcast_ref::<LoginFailed>().is_some() => d.bad(
                &format!("Bridge refused the login: {e}"),
                "sleepy-mail-sorter connect",
            ),
            Err(e) if e.downcast_ref::<BridgeDown>().is_some() => {}
            Err(e) => d.bad(
                &format!("Couldn't log in: {e}"),
                "sleepy-mail-sorter connect",
            ),
        }
    }
    if cfg.ai.enabled {
        match ai::find(paths, &cfg) {
            ai::Found::None => d.bad(
                "The local AI is turned on but Ollama isn't installed",
                "sleepy-mail-sorter install-ai",
            ),
            found => {
                d.good(&format!("Local AI: {}", ai_install::describe(&found)));
                match ai::start(paths, &cfg) {
                    Ok(Some(o)) => match o.has_model(&cfg.ai.model) {
                        Ok(true) => d.good(&format!("The AI model {} is downloaded", cfg.ai.model)),
                        Ok(false) => d.bad(
                            &format!("The AI model {} isn't downloaded", cfg.ai.model),
                            "sleepy-mail-sorter install-ai",
                        ),
                        Err(e) => d.bad(
                            &format!("The local AI didn't answer: {e}"),
                            "sleepy-mail-sorter install-ai",
                        ),
                    },
                    Ok(None) => {}
                    Err(e) => d.bad(
                        &format!("The local AI couldn't start: {e}"),
                        &format!("see {}", paths.ollama_log().display()),
                    ),
                }
            }
        }
    } else {
        ui::info("Local AI is off (optional): `sleepy-mail-sorter install-ai` turns it on.");
    }
    if let Some(problem) = schedule::check(&cfg) {
        d.bad(
            &problem,
            &format!("sleepy-mail-sorter schedule {}", cfg.schedule.interval),
        );
    } else {
        d.good(&format!(
            "Automatic sorting: {}",
            schedule::status_line(&cfg)
        ));
    }
    if cfg.is_connected() && !cfg.sorting.first_run_confirmed {
        d.bad(
            "You haven't said yes to a first preview yet, so automatic runs change nothing",
            "sleepy-mail-sorter sort",
        );
    }
    if !cfg.imap.cert_sha256.is_empty() {
        ui::info(&format!(
            "Trusted Bridge certificate: {}",
            pretty_fingerprint(&cfg.imap.cert_sha256)
        ));
    }
    ui::blank();
    if d.problems == 0 {
        ui::ok("Everything looks good.");
        Ok(())
    } else {
        bail!("{} problem(s) found (see the fixes above)", d.problems)
    }
}

pub fn run_forget(paths: &Paths, args: &ForgetArgs) -> Result<()> {
    let cfg = Config::load(paths)?.unwrap_or_default();
    let what = if args.all {
        "the saved Bridge password AND all settings, the learned model, the run history and the local AI files"
    } else {
        "the saved Bridge password"
    };
    if !ui::confirm(
        &format!("Delete {what}?"),
        false,
        args.yes,
        "Add --yes to confirm.",
    )? {
        ui::info("OK, nothing was deleted.");
        return Ok(());
    }
    if !cfg.imap.username.is_empty() {
        let removed = secrets::forget(paths, &cfg.imap.username);
        if removed.is_empty() {
            ui::info("There was no saved password.");
        } else {
            for s in removed {
                ui::ok(&format!("Deleted the password from {}", s.describe(paths)));
            }
        }
    }
    if args.all {
        if cfg.schedule.interval != "off" {
            let _ = schedule::set(paths, &mut cfg.clone(), "off", false);
        }
        let files = [
            paths.config_file(),
            paths.secret_file(),
            paths.model_file(),
            paths.runs_file(),
            paths.decided_file(),
            paths.suggestions_file(),
            paths.alert_file(),
            paths.lock_file(),
            paths.log_file(),
            paths.ollama_log(),
        ];
        for f in files.iter().filter(|f| f.exists()) {
            std::fs::remove_file(f)?;
            ui::ok(&format!("Deleted {}", f.display()));
        }
        for dir in [
            paths.ollama_dir(),
            paths.models_dir(),
            paths.data_dir.join("downloads"),
        ] {
            // A symlinked models folder is only unlinked, never followed.
            if dir.is_symlink() {
                std::fs::remove_file(&dir)?;
            } else if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            } else {
                continue;
            }
            ui::ok(&format!("Deleted {}", dir.display()));
        }
        if paths.home_override.is_none() {
            let _ = std::fs::remove_dir(&paths.data_dir);
            let _ = std::fs::remove_dir(&paths.config_dir);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_notification_text_is_escaped() {
        assert_eq!(
            macos_notification_script("Run: \"sort\" \\ now\nplease"),
            "display notification \"Run: \\\"sort\\\" \\\\ now please\" with title \"Sleepy Mail Sorter\""
        );
    }
}

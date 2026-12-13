//! `setup`: the 6-step wizard. Every step can be skipped and the wizard can be run again
//! at any time. Each step is also its own command, for scripts.

use crate::ai_install;
use crate::bridge_install;
use crate::cli::{ConnectArgs, InstallAiArgs, InstallBridgeArgs, SortArgs};
use crate::commands;
use crate::config::{Config, DEFAULT_MODEL, SMALL_MODEL};
use crate::connect;
use crate::imap::conn::BridgeDown;
use crate::paths::Paths;
use crate::schedule;
use crate::session;
use crate::ui;
use anyhow::Result;

const STEPS: usize = 6;

/// Report a failed step and carry on with the next one (the wizard never just dies
/// half-way; the user can re-run a single step as a command). Failed steps are
/// remembered in `failed`, so the wizard doesn't end with "All set" when it isn't.
fn soft(failed: &mut Vec<&'static str>, step: &'static str, r: Result<()>) -> Result<()> {
    match r {
        Ok(()) => Ok(()),
        Err(e) if e.downcast_ref::<ui::NeedsInput>().is_some() => Err(e),
        Err(e) => {
            ui::warn(&format!("{step} didn't work: {e:#}"));
            ui::info(
                "You can try this step again later on its own (see `sleepy-mail-sorter --help`).",
            );
            failed.push(step);
            Ok(())
        }
    }
}

pub fn run(paths: &Paths) -> Result<()> {
    if !ui::interactive() {
        return Err(ui::NeedsInput(
            "The setup wizard needs a terminal. Without one, run the steps as commands: \
             `install-bridge`, `connect --username <address> --password-stdin --trust-cert`, \
             `install-ai --yes`, `train`, `sort --yes`, `schedule 15m`."
                .into(),
        )
        .into());
    }
    ui::header();
    ui::say(&ui::moon(
        "I'll file the emails in your Proton Mail Inbox into the folders and labels you already made, \
         right here on this computer. Nothing is sent anywhere, nothing is ever deleted, and `undo` \
         puts the last run back.",
    ));
    ui::info(
        "Six short steps. You can skip any of them and run `sleepy-mail-sorter setup` again later.",
    );

    let mut failed = Vec::new();
    soft(&mut failed, "Installing Bridge", step_bridge(paths))?;
    soft(&mut failed, "Connecting", step_connect(paths))?;
    if Config::load(paths)?.is_some_and(|c| c.is_connected()) {
        soft(&mut failed, "Choosing folders", step_choose(paths))?;
        soft(&mut failed, "The local AI", step_ai(paths))?;
        soft(&mut failed, "Learning", step_learn(paths))?;
        soft(&mut failed, "Automatic sorting", step_schedule(paths))?;
    } else {
        ui::blank();
        ui::warn("I'm not connected to your mail, so the other steps have to wait.");
        ui::info("When Bridge is set up, run `sleepy-mail-sorter setup` again.");
        return Ok(());
    }
    ui::blank();
    ui::rule();
    if failed.is_empty() {
        ui::ok("All set.");
    } else {
        ui::warn(&format!(
            "Not quite done: {} didn't work (the reason is shown above).",
            failed.join(", ")
        ));
    }
    if !session::load_config(paths)?.sorting.first_run_confirmed {
        ui::info(
            "Nothing has been sorted yet. Run `sleepy-mail-sorter sort`, check the plan and say yes; \
             until then automatic runs change nothing.",
        );
    }
    for (cmd, what) in [
        ("sleepy-mail-sorter sort", "sort the Inbox now"),
        ("sleepy-mail-sorter undo", "put the last run back"),
        ("sleepy-mail-sorter history", "what was done, and why"),
        ("sleepy-mail-sorter status", "is everything running?"),
        (
            "sleepy-mail-sorter doctor",
            "check everything if something seems wrong",
        ),
    ] {
        ui::say(&format!(
            "  {} {}",
            ui::lilac(&format!("{cmd:<30}")),
            ui::mist(what)
        ));
    }
    Ok(())
}

fn step_bridge(paths: &Paths) -> Result<()> {
    ui::step(1, STEPS, "Install Proton Mail Bridge");
    ui::info(
        "Bridge is Proton's own app that lets programs on this computer read your mail safely.",
    );
    if let Some(w) = bridge_install::detect_installed() {
        ui::ok(&format!("Bridge is already installed ({w})."));
        return Ok(());
    }
    let items = vec![
        "Install it now (recommended)".to_string(),
        "Skip this step".to_string(),
    ];
    if ui::select(
        "Bridge isn't installed yet.",
        &items,
        0,
        "Run `install-bridge`.",
    )? == 1
    {
        return Ok(());
    }
    bridge_install::run(
        paths,
        &InstallBridgeArgs {
            download_only: None,
            yes: true,
            package: "auto".into(),
        },
    )?;
    Ok(())
}

fn step_connect(paths: &Paths) -> Result<()> {
    ui::step(2, STEPS, "Connect your account");
    let cfg = Config::load_or_default(paths)?;
    if cfg.is_connected() {
        let items = vec![
            format!("Keep the connection as {}", cfg.imap.username),
            "Connect again (new password, other account or new certificate)".to_string(),
        ];
        if ui::select("You're already connected.", &items, 0, "Run `connect`.")? == 0 {
            return Ok(());
        }
    } else {
        let items = vec!["Connect now".to_string(), "Skip this step".to_string()];
        if ui::select("Ready to connect?", &items, 0, "Run `connect`.")? == 1 {
            return Ok(());
        }
    }
    connect::run(paths, &ConnectArgs::default(), true)
}

fn step_choose(paths: &Paths) -> Result<()> {
    ui::step(3, STEPS, "Choose folders and labels");
    let mut cfg = session::load_config(paths)?;
    let mut acct = match session::connect(paths, &cfg) {
        Ok(a) => a,
        Err(e) if e.downcast_ref::<BridgeDown>().is_some() => {
            ui::warn(
                "Bridge isn't running, so I can't see your folders. Open Bridge and run setup again.",
            );
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let folders = acct.boxes.folders();
    let labels = acct.boxes.labels();
    if folders.is_empty() && labels.is_empty() {
        acct.mail.logout();
        ui::warn(
            "You don't have any folders or labels yet. Make some in Proton Mail (Settings > Folders \
             and labels) and put a few emails in each, then run setup again.",
        );
        return Ok(());
    }
    ui::info("Counting the emails in each one...");
    let mut all = acct.counts(&folders);
    all.extend(acct.counts(&labels));
    acct.mail.logout();

    let mut items = Vec::new();
    let mut checked = Vec::new();
    for (d, n) in &all {
        let is_label = d.real.starts_with("Labels");
        let excluded = if is_label {
            !cfg.sorting.use_labels || cfg.sorting.exclude_labels.contains(&d.friendly)
        } else {
            cfg.sorting.exclude_folders.contains(&d.friendly)
        };
        let kind = if is_label { "label " } else { "folder" };
        let few = match (*n < 5, cfg.ai.enabled) {
            (true, true) => "  (few examples: the AI will help)",
            (true, false) => "  (few examples)",
            _ => "",
        };
        items.push(format!(
            "{kind}  {:<30} {n:>5} emails{few}",
            ui::trim_to(&d.friendly, 30)
        ));
        checked.push(!excluded);
    }
    ui::say(&ui::moon(
        "Folders: an email moves there (out of the Inbox). Labels: a tag is added and the email stays \
         where it is. Untick any you don't want me to use (Space ticks/unticks, Enter saves).",
    ));
    let picked = ui::multi_select(
        "Use these",
        &items,
        &checked,
        "Edit exclude_folders/exclude_labels in config.toml.",
    )?;
    let mut ex_folders = Vec::new();
    let mut ex_labels = Vec::new();
    for (i, (d, _)) in all.iter().enumerate() {
        if !picked.contains(&i) {
            if d.real.starts_with("Labels") {
                ex_labels.push(d.friendly.clone());
            } else {
                ex_folders.push(d.friendly.clone());
            }
        }
    }
    let n_labels = all
        .iter()
        .filter(|(d, _)| d.real.starts_with("Labels"))
        .count();
    cfg.sorting.use_labels = n_labels == 0 || ex_labels.len() < n_labels;
    if !cfg.sorting.use_labels {
        ex_labels.clear();
    }
    cfg.sorting.exclude_folders = ex_folders;
    cfg.sorting.exclude_labels = ex_labels;
    cfg.save(paths)?;
    ui::ok(&format!(
        "Saved: {} folder(s) and {} label(s) to sort into.",
        all.len() - n_labels - cfg.sorting.exclude_folders.len(),
        if cfg.sorting.use_labels {
            n_labels - cfg.sorting.exclude_labels.len()
        } else {
            0
        }
    ));
    Ok(())
}

fn step_ai(paths: &Paths) -> Result<()> {
    ui::step(4, STEPS, "Local AI (optional)");
    let mut cfg = session::load_config(paths)?;
    ui::say(&ui::moon(
        "The built-in learner handles most emails. For the ones it isn't sure about, a small AI can \
         help. It runs only on this computer (Ollama) and only while sorting.",
    ));
    let mut items = vec![
        format!(
            "Yes, the normal model ({}, {})",
            DEFAULT_MODEL,
            ai_install::model_size_hint(DEFAULT_MODEL)
        ),
        format!(
            "Yes, the small model ({}, {}) for slower or older computers",
            SMALL_MODEL,
            ai_install::model_size_hint(SMALL_MODEL)
        ),
        "No thanks, the learner alone is fine".to_string(),
    ];
    if cfg.ai.enabled {
        items.push(format!("Keep it as it is (on, {})", cfg.ai.model));
    }
    let default = if cfg.ai.enabled { 3 } else { 0 };
    ui::info("If Ollama isn't installed yet, I'll also download it (about 1.7 GB).");
    let pick = ui::select(
        "Turn on the local AI?",
        &items,
        default,
        "Run `install-ai`.",
    )?;
    match pick {
        0 | 1 => {
            let small = pick == 1;
            ai_install::run(
                paths,
                &mut cfg,
                &InstallAiArgs {
                    model: (!small).then(|| DEFAULT_MODEL.to_string()),
                    small,
                    yes: true,
                },
            )?;
        }
        2 => {
            if cfg.ai.enabled {
                cfg.ai.enabled = false;
                cfg.save(paths)?;
            }
            ui::ok(
                "OK: the learner works alone. `sleepy-mail-sorter install-ai` turns the AI on later.",
            );
        }
        _ => {}
    }
    Ok(())
}

fn step_learn(paths: &Paths) -> Result<()> {
    ui::step(5, STEPS, "Learn and preview");
    ui::info(
        "I'll learn from the mail already in your folders and labels, then show you what I'd do.",
    );
    commands::run_train(paths)?;
    let cfg = session::load_config(paths)?;
    if cfg.sorting.first_run_confirmed {
        ui::info("Nothing changes unless you say yes below.");
    }
    commands::sort_with(paths, &SortArgs::default(), true)?;
    Ok(())
}

fn step_schedule(paths: &Paths) -> Result<()> {
    ui::step(6, STEPS, "Automatic sorting");
    let mut cfg = session::load_config(paths)?;
    let names = ["15m", "30m", "1h", "6h", "daily", "off"];
    let items: Vec<String> = names
        .iter()
        .map(|n| match *n {
            "15m" => "Every 15 minutes (recommended)".to_string(),
            "off" => "Off: I'll run `sleepy-mail-sorter sort` myself".to_string(),
            n => {
                let f = schedule::friendly(n);
                let mut c = f.chars();
                c.next()
                    .map(|x| x.to_uppercase().collect::<String>() + c.as_str())
                    .unwrap_or(f)
            }
        })
        .collect();
    // Pre-select the current interval; when it's off, pre-select the recommended one
    // (Enter on a first setup should give the recommended choice).
    let current = names
        .iter()
        .position(|n| *n == cfg.schedule.interval && *n != "off")
        .unwrap_or(0);
    ui::info(
        "Automatic runs are quiet: they skip when Bridge isn't running, and only notify you when they moved something.",
    );
    let pick = ui::select(
        "How often should I sort?",
        &items,
        current,
        "Run `schedule <interval>`.",
    )?;
    schedule::set(paths, &mut cfg, names[pick], false)
}

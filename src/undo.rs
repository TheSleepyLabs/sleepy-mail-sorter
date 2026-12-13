//! `undo`: put the last sort run back. Moved emails go back to the Inbox; labels it added
//! are removed. Emails are found again by Message-ID in the folder/label they were put
//! in; anything you moved yourself since then is left alone.

use crate::history::{Action, ActionKind, Decided, EndSummary, Run, RunKind, RunLog, Status};
use crate::imap::store::{IdIndex, MailStore, same_message_id};
use crate::train::Account;
use crate::ui;
use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct UndoOutcome {
    pub moved_back: usize,
    /// Labels taken off (one email can lose several).
    pub labels_removed: usize,
    /// How many different emails had a label taken off.
    pub unlabelled_emails: usize,
    pub not_found: usize,
    pub failed: usize,
}

pub fn describe(run: &Run) -> String {
    let acts = run.undoable();
    let moves = acts.iter().filter(|a| a.kind == ActionKind::Move).count();
    let labels = acts.iter().filter(|a| a.kind == ActionKind::Label).count();
    let labelled: std::collections::HashSet<&str> = acts
        .iter()
        .filter(|a| a.kind == ActionKind::Label)
        .map(|a| a.message_id.as_str())
        .collect();
    format!(
        "the run from {}: {moves} email(s) back to the Inbox, and {labels} label(s) taken off {} email(s)",
        run.local_time(),
        labelled.len()
    )
}

/// Read once which emails are in a folder/label (by Message-ID), instead of one slow
/// header search per email.
fn index_of<S: MailStore>(acct: &mut Account<S>, mailbox: &str) -> Result<IdIndex> {
    acct.mail.examine(mailbox)?;
    acct.mail.index_ids()
}

/// Find each action's email in its destination: returns (action, uid) pairs, and logs
/// the ones that can't be found. The UID from the index is only used if that email
/// still has the same Message-ID now.
fn locate<'a, S: MailStore>(
    acct: &mut Account<S>,
    mailbox: &str,
    index: &mut IdIndex,
    actions: &[&'a Action],
    run_id: &str,
    log: &mut RunLog,
    out: &mut UndoOutcome,
) -> Result<Vec<(&'a Action, u32)>> {
    acct.mail.select(mailbox)?;
    if acct.mail.uid_validity() != index.validity {
        // Bridge renumbered it since it was read: read it again.
        *index = acct.mail.index_ids()?;
    }
    let candidates: Vec<(&'a Action, Option<u32>)> = actions
        .iter()
        .map(|a| (*a, index.uid(&a.message_id)))
        .collect();
    let uids: Vec<u32> = candidates.iter().filter_map(|(_, u)| *u).collect();
    let now: std::collections::HashMap<u32, Option<String>> =
        acct.mail.fetch_ids(&uids)?.into_iter().collect();
    let mut found = Vec::new();
    for (a, uid) in candidates {
        let still = uid.filter(|u| {
            now.get(u)
                .and_then(|id| id.as_deref())
                .is_some_and(|id| same_message_id(id, &a.message_id))
        });
        match still {
            Some(uid) => found.push((a, uid)),
            None => {
                log.set_status(run_id, a.seq, Status::NotFound, None)?;
                out.not_found += 1;
            }
        }
    }
    Ok(found)
}

pub fn undo_run<S: MailStore>(
    acct: &mut Account<S>,
    run: &Run,
    log: &mut RunLog,
    decided: &mut Decided,
    batch_size: usize,
) -> Result<UndoOutcome> {
    let mut out = UndoOutcome::default();
    let inbox = acct.inbox.clone();
    let mut moves: BTreeMap<String, Vec<&Action>> = BTreeMap::new();
    let mut labels: BTreeMap<String, Vec<&Action>> = BTreeMap::new();
    for a in run.undoable() {
        match a.kind {
            ActionKind::Move => moves.entry(a.dest.clone()).or_default().push(a),
            ActionKind::Label => labels.entry(a.dest.clone()).or_default().push(a),
        }
    }
    let bar = ui::progress_bar(run.undoable().len() as u64, "Putting it back");

    // Moves first: emails go back to the Inbox.
    for (folder, actions) in &moves {
        let mut index = match index_of(acct, folder) {
            Ok(i) => i,
            Err(e) => {
                ui::warn(&format!("Couldn't open {folder}: {e:#}"));
                for a in actions {
                    log.set_status(&run.id, a.seq, Status::UndoFailed, Some(e.to_string()))?;
                }
                out.failed += actions.len();
                bar.inc(actions.len() as u64);
                continue;
            }
        };
        for batch in actions.chunks(batch_size.max(1)) {
            let found = match locate(acct, folder, &mut index, batch, &run.id, log, &mut out) {
                Ok(f) => f,
                Err(e) => {
                    ui::warn(&format!("Couldn't open {folder}: {e:#}"));
                    for a in batch {
                        log.set_status(&run.id, a.seq, Status::UndoFailed, Some(e.to_string()))?;
                    }
                    out.failed += batch.len();
                    continue;
                }
            };
            let uids: Vec<u32> = found.iter().map(|(_, u)| *u).collect();
            match acct.mail.move_back_to_inbox(&uids, &inbox) {
                Ok(()) => {
                    for (a, _) in &found {
                        log.set_status(&run.id, a.seq, Status::Undone, None)?;
                        // Don't sort it straight back on the next run.
                        decided.ids.insert(a.message_id.clone());
                    }
                    out.moved_back += found.len();
                }
                Err(e) => {
                    ui::warn(&format!("Couldn't move mail back from {folder}: {e:#}"));
                    for (a, _) in &found {
                        log.set_status(&run.id, a.seq, Status::UndoFailed, Some(e.to_string()))?;
                    }
                    out.failed += found.len();
                }
            }
            bar.inc(batch.len() as u64);
        }
    }

    // Then labels: remove the label copy (the email itself stays where it is).
    let mut unlabelled: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (label, actions) in &labels {
        let mut index = match index_of(acct, label) {
            Ok(i) => i,
            Err(e) => {
                ui::warn(&format!("Couldn't open {label}: {e:#}"));
                for a in actions {
                    log.set_status(&run.id, a.seq, Status::UndoFailed, Some(e.to_string()))?;
                }
                out.failed += actions.len();
                bar.inc(actions.len() as u64);
                continue;
            }
        };
        for batch in actions.chunks(batch_size.max(1)) {
            let found = match locate(acct, label, &mut index, batch, &run.id, log, &mut out) {
                Ok(f) => f,
                Err(e) => {
                    ui::warn(&format!("Couldn't open {label}: {e:#}"));
                    for a in batch {
                        log.set_status(&run.id, a.seq, Status::UndoFailed, Some(e.to_string()))?;
                    }
                    out.failed += batch.len();
                    continue;
                }
            };
            let uids: Vec<u32> = found.iter().map(|(_, u)| *u).collect();
            match acct.mail.remove_label(&uids) {
                Ok(()) => {
                    for (a, _) in &found {
                        log.set_status(&run.id, a.seq, Status::Undone, None)?;
                        unlabelled.insert(a.message_id.clone());
                    }
                    out.labels_removed += found.len();
                }
                Err(e) => {
                    ui::warn(&format!("Couldn't remove the label {label}: {e:#}"));
                    for (a, _) in &found {
                        log.set_status(&run.id, a.seq, Status::UndoFailed, Some(e.to_string()))?;
                    }
                    out.failed += found.len();
                }
            }
            bar.inc(batch.len() as u64);
        }
    }
    bar.finish_and_clear();
    out.unlabelled_emails = unlabelled.len();
    log.end(EndSummary {
        looked_at: run.undoable().len(),
        moved: out.moved_back,
        labelled: out.labels_removed,
        stayed: out.not_found,
        failed: out.failed,
        note: Some(format!("undo of {}", run.id)),
    })?;
    Ok(out)
}

pub fn start_log(path: &std::path::Path, run: &Run) -> Result<RunLog> {
    RunLog::start(path, RunKind::Undo, Some(run.id.clone()), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::history::{last_undoable, read_runs};
    use crate::sorter::tests::fake_with_inbox;
    use crate::sorter::{LazyAi, PlanOptions, apply, make_plan};
    use crate::testutil::temp_dir;
    use crate::train::{open_account, train};
    use std::time::Duration;

    #[test]
    fn sort_then_undo_restores_the_mailbox() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let snapshot = |acct: &mut Account<crate::testutil::FakeStore>| {
            let f = acct.mail.inner_mut();
            f.boxes
                .keys()
                .map(|k| (k.clone(), f.ids(k)))
                .collect::<Vec<_>>()
        };
        let before = snapshot(&mut acct);

        let dir = temp_dir("undo");
        let runs_path = dir.join("runs.jsonl");
        let mut decided = Decided::default();
        let opts = PlanOptions {
            limit: 150,
            recheck: false,
            thresholds: Default::default(),
        };
        let plan = make_plan(&mut acct, &model, &decided, &opts, &mut LazyAi::off()).unwrap();
        let mut log = RunLog::start(&runs_path, RunKind::Sort, None, false).unwrap();
        apply(&mut acct, &plan, 10, Duration::ZERO, &mut log, &mut decided).unwrap();
        assert_ne!(snapshot(&mut acct), before);

        let runs = read_runs(&runs_path).unwrap();
        let run = last_undoable(&runs).unwrap().clone();
        let mut ulog = start_log(&runs_path, &run).unwrap();
        let out = undo_run(&mut acct, &run, &mut ulog, &mut decided, 10).unwrap();
        assert_eq!(out.moved_back, 2);
        assert_eq!(out.labels_removed, 1);
        assert_eq!(out.failed + out.not_found, 0);
        assert_eq!(snapshot(&mut acct), before, "mailbox is exactly as before");
        // Moved-back emails won't be re-sorted by the next scheduled run.
        assert!(decided.ids.contains("<n1@x>") && decided.ids.contains("<n2@x>"));
        // Undo only expunged inside Labels/ and only moved Folders/ -> INBOX.
        for op in &acct.mail.inner_mut().ops {
            if op.starts_with("STORE") || op.starts_with("UID EXPUNGE") {
                assert!(op.contains("in Labels/"), "{op}");
            }
        }
        let runs = read_runs(&runs_path).unwrap();
        assert!(last_undoable(&runs).is_none(), "nothing left to undo");
    }

    #[test]
    fn undo_skips_mail_you_moved_since() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let dir = temp_dir("undo2");
        let runs_path = dir.join("runs.jsonl");
        let mut decided = Decided::default();
        let opts = PlanOptions {
            limit: 150,
            recheck: false,
            thresholds: Default::default(),
        };
        let plan = make_plan(&mut acct, &model, &decided, &opts, &mut LazyAi::off()).unwrap();
        let mut log = RunLog::start(&runs_path, RunKind::Sort, None, false).unwrap();
        apply(&mut acct, &plan, 10, Duration::ZERO, &mut log, &mut decided).unwrap();

        // The user moves n2 from Gaming to Work by hand.
        let f = acct.mail.inner_mut();
        f.boxes
            .get_mut("Folders/Gaming")
            .unwrap()
            .retain(|m| m.message_id.as_deref() != Some("<n2@x>"));
        f.add(
            "Folders/Work",
            "<n2@x>",
            "new@games.example",
            "Raid this weekend",
            "x",
        );

        let runs = read_runs(&runs_path).unwrap();
        let run = last_undoable(&runs).unwrap().clone();
        let mut ulog = start_log(&runs_path, &run).unwrap();
        let out = undo_run(&mut acct, &run, &mut ulog, &mut decided, 10).unwrap();
        assert_eq!(out.not_found, 1);
        assert_eq!(out.moved_back, 1);
        assert_eq!(
            acct.mail.inner_mut().where_is("<n2@x>").0,
            vec!["Folders/Work".to_string()]
        );
    }

    #[test]
    fn undo_never_trusts_a_stale_uid() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let dir = temp_dir("undo3");
        let runs_path = dir.join("runs.jsonl");
        let mut decided = Decided::default();
        let opts = PlanOptions {
            limit: 150,
            recheck: false,
            thresholds: Default::default(),
        };
        let plan = make_plan(&mut acct, &model, &decided, &opts, &mut LazyAi::off()).unwrap();
        let mut log = RunLog::start(&runs_path, RunKind::Sort, None, false).unwrap();
        apply(&mut acct, &plan, 10, Duration::ZERO, &mut log, &mut decided).unwrap();
        let runs = read_runs(&runs_path).unwrap();
        let run = last_undoable(&runs).unwrap().clone();
        let actions: Vec<&Action> = run
            .undoable()
            .into_iter()
            .filter(|a| a.dest == "Folders/Gaming")
            .collect();
        assert!(!actions.is_empty());

        let mut index = index_of(&mut acct, "Folders/Gaming").unwrap();
        // Bridge renumbers the folder after the index was read: every old UID now
        // points at a different email.
        acct.mail.inner_mut().renumber("Folders/Gaming", false);
        let mut ulog = start_log(&runs_path, &run).unwrap();
        let mut out = UndoOutcome::default();
        let found = locate(
            &mut acct,
            "Folders/Gaming",
            &mut index,
            &actions,
            &run.id,
            &mut ulog,
            &mut out,
        )
        .unwrap();
        let now = acct
            .mail
            .fetch_ids(&found.iter().map(|(_, u)| *u).collect::<Vec<_>>())
            .unwrap();
        for (a, uid) in &found {
            let id = now
                .iter()
                .find(|(u, _)| u == uid)
                .and_then(|(_, i)| i.clone());
            assert_eq!(id.as_deref(), Some(a.message_id.as_str()), "wrong email");
        }
        assert_eq!(found.len() + out.not_found, actions.len());
        assert!(
            out.not_found > 0,
            "the renumbered email wasn't found at its old UID"
        );
    }

    #[test]
    fn undo_rereads_a_renumbered_folder_and_ignores_noisy_fetches() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let dir = temp_dir("undo4");
        let runs_path = dir.join("runs.jsonl");
        let mut decided = Decided::default();
        let opts = PlanOptions {
            limit: 150,
            recheck: false,
            thresholds: Default::default(),
        };
        let plan = make_plan(&mut acct, &model, &decided, &opts, &mut LazyAi::off()).unwrap();
        let mut log = RunLog::start(&runs_path, RunKind::Sort, None, false).unwrap();
        apply(&mut acct, &plan, 10, Duration::ZERO, &mut log, &mut decided).unwrap();
        let runs = read_runs(&runs_path).unwrap();
        let run = last_undoable(&runs).unwrap().clone();
        let actions: Vec<&Action> = run
            .undoable()
            .into_iter()
            .filter(|a| a.dest == "Folders/Gaming")
            .collect();
        assert!(!actions.is_empty());

        let mut index = index_of(&mut acct, "Folders/Gaming").unwrap();
        // Renumbered with a new UIDVALIDITY, and the server sends flags-only FETCHes too.
        acct.mail.inner_mut().renumber("Folders/Gaming", true);
        acct.mail.inner_mut().noisy_fetches = true;
        let mut ulog = start_log(&runs_path, &run).unwrap();
        let mut out = UndoOutcome::default();
        let found = locate(
            &mut acct,
            "Folders/Gaming",
            &mut index,
            &actions,
            &run.id,
            &mut ulog,
            &mut out,
        )
        .unwrap();
        assert_eq!(out.not_found, 0, "re-read after the renumbering");
        assert_eq!(found.len(), actions.len());
        acct.mail.inner_mut().noisy_fetches = false;
        let now = acct
            .mail
            .fetch_ids(&found.iter().map(|(_, u)| *u).collect::<Vec<_>>())
            .unwrap();
        for (a, uid) in &found {
            let id = now
                .iter()
                .find(|(u, _)| u == uid)
                .and_then(|(_, i)| i.clone());
            assert_eq!(id.as_deref(), Some(a.message_id.as_str()), "wrong email");
        }
    }
}

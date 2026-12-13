//! Sorting the Inbox: make a plan (read-only), show it, then carry it out in small
//! batches, logging every action before and after it happens.
//!
//! The plan remembers the Inbox's UIDVALIDITY and each email's Message-ID. Before every
//! batch the Inbox is opened again: if UIDVALIDITY changed (Bridge renumbered it) the
//! run stops without doing anything more, and each UID is fetched again so an email is
//! only touched if it still has the Message-ID we planned for.
//!
//! Folder moves that only the local AI wanted are suggestions: the caller decides which
//! of them are carried out (`Plan::hold_back`).

use crate::ai::{AiInput, Classifier};
use crate::decide::{self, Pick, Thresholds, Verdict};
use crate::history::{ActionKind, Decided, EndSummary, RunLog, Status, Suggestion};
use crate::imap::mailbox::Dest;
use crate::imap::store::{IdIndex, MailStore, same_message_id};
use crate::learner::Model;
use crate::train::{Account, FETCH_CHUNK};
use crate::ui;
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Item {
    pub uid: u32,
    pub message_id: String,
    pub from: String,
    pub subject: String,
    pub verdict: Verdict,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub items: Vec<Item>,
    pub inbox_total: usize,
    /// Message-IDs of everything in the Inbox right now.
    pub inbox_ids: HashSet<String>,
    /// Message-ID -> UID in the Inbox (for suggestions saved by earlier runs).
    pub inbox_uids: HashMap<String, u32>,
    /// The Inbox's UIDVALIDITY when the plan was made.
    pub inbox_uidvalidity: Option<u32>,
    pub skipped_decided: usize,
    pub skipped_no_id: usize,
    /// Labels the learner or AI picked that the email already had (left out of the plan).
    pub labels_already: usize,
    /// What was in each label the plan adds, when the plan was made (apply only reads
    /// what arrived since).
    pub label_index: HashMap<String, IdIndex>,
    pub ai_asked: usize,
    pub ai_note: Option<String>,
}

impl Plan {
    /// Moves the learner is sure about (AI suggestions not counted).
    pub fn to_move(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.verdict.folder.is_some() && !i.verdict.is_ai_suggestion())
            .count()
    }
    /// Folder moves only the local AI wanted.
    pub fn suggestions(&self) -> Vec<&Item> {
        self.items
            .iter()
            .filter(|i| i.verdict.is_ai_suggestion())
            .collect()
    }
    /// Does anything change if the AI's suggestions are left out?
    pub fn learner_changes_anything(&self) -> bool {
        self.items.iter().any(|i| {
            !i.verdict.labels.is_empty()
                || (i.verdict.folder.is_some() && !i.verdict.is_ai_suggestion())
        })
    }
    /// Take back the AI's folder suggestions whose Message-ID is not in `accept`: those
    /// emails stay in the Inbox (their labels, if any, are still added). Returns them.
    pub fn hold_back(&mut self, accept: &HashSet<String>) -> Vec<Item> {
        let mut held = Vec::new();
        for i in &mut self.items {
            if i.verdict.is_ai_suggestion() && !accept.contains(&i.message_id) {
                held.push(i.clone());
                i.verdict.folder = None;
            }
        }
        held
    }
    /// Add suggestions saved by earlier (scheduled) runs for emails still in the Inbox,
    /// if their folder is still allowed and the email isn't in the plan already.
    pub fn add_saved_suggestions(&mut self, saved: &[Suggestion], folders: &[Dest]) {
        for sg in saved {
            if self.items.iter().any(|i| i.message_id == sg.message_id) {
                continue;
            }
            let Some(&uid) = self.inbox_uids.get(&sg.message_id) else {
                continue;
            };
            let Some(dest) = folders.iter().find(|d| d.real == sg.folder) else {
                continue;
            };
            self.items.push(Item {
                uid,
                message_id: sg.message_id.clone(),
                from: sg.from.clone(),
                subject: sg.subject.clone(),
                verdict: Verdict {
                    folder: Some(Pick {
                        dest: dest.clone(),
                        source: decide::Source::Ai,
                        confidence: 1.0,
                    }),
                    ..Default::default()
                },
            });
        }
    }
    pub fn to_label(&self) -> usize {
        self.items
            .iter()
            .filter(|i| !i.verdict.labels.is_empty())
            .count()
    }
    pub fn staying(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.verdict.folder.is_none())
            .count()
    }
    pub fn changes_anything(&self) -> bool {
        self.items.iter().any(|i| i.verdict.changes_anything())
    }
}

/// The local AI, started only when the first unsure email shows up (so runs where the
/// learner is sure about everything never start it).
type AiStarter<'a> = Box<dyn FnOnce() -> Result<Option<Box<dyn Classifier + 'a>>> + 'a>;

pub struct LazyAi<'a> {
    start: Option<AiStarter<'a>>,
    ai: Option<Box<dyn Classifier + 'a>>,
    errors_in_a_row: u32,
    pub note: Option<String>,
}

impl<'a> LazyAi<'a> {
    pub fn off() -> Self {
        Self {
            start: None,
            ai: None,
            errors_in_a_row: 0,
            note: None,
        }
    }

    pub fn new(start: impl FnOnce() -> Result<Option<Box<dyn Classifier + 'a>>> + 'a) -> Self {
        Self {
            start: Some(Box::new(start)),
            ..Self::off()
        }
    }

    #[cfg(test)]
    pub fn ready(ai: Box<dyn Classifier + 'a>) -> Self {
        Self {
            ai: Some(ai),
            ..Self::off()
        }
    }

    fn ask(
        &mut self,
        email: &AiInput,
        folders: &[Dest],
        labels: &[Dest],
    ) -> Option<decide::AiAnswer> {
        if let Some(start) = self.start.take() {
            ui::debug("starting the local AI");
            match start() {
                Ok(Some(ai)) => self.ai = Some(ai),
                Ok(None) => {
                    self.note = Some("the local AI isn't installed (run `install-ai`)".into())
                }
                Err(e) => self.note = Some(format!("the local AI couldn't start: {e}")),
            }
        }
        let ai = self.ai.as_mut()?;
        match ai.classify(email, folders, labels) {
            Ok(a) => {
                self.errors_in_a_row = 0;
                Some(a)
            }
            Err(e) => {
                ui::debug(&format!("AI error: {e:#}"));
                self.errors_in_a_row += 1;
                if self.errors_in_a_row >= 3 {
                    self.note = Some(format!("the local AI stopped answering: {e:#}"));
                    self.ai = None;
                }
                None
            }
        }
    }
}

pub struct PlanOptions {
    pub limit: usize,
    pub recheck: bool,
    pub thresholds: Thresholds,
}

/// The distinct label mailboxes these items would add.
fn labels_used<'a>(items: impl Iterator<Item = &'a Item>) -> Vec<String> {
    let mut v: Vec<String> = items
        .flat_map(|i| i.verdict.labels.iter().map(|p| p.dest.real.clone()))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Make sure `have` knows what is in each of these labels right now: a label read before
/// only has its new emails fetched. Leaves a label mailbox open read-only. Returns the
/// labels that couldn't be read (they are not added this time).
fn refresh_labels<S: MailStore>(
    acct: &mut Account<S>,
    have: &mut HashMap<String, IdIndex>,
    labels: &[String],
) -> HashSet<String> {
    let mut failed = HashSet::new();
    for label in labels {
        if let Err(e) = refresh_label(acct, have, label) {
            ui::warn(&format!(
                "Couldn't read the label {label}, so it isn't added now: {e:#}"
            ));
            failed.insert(label.clone());
        }
    }
    failed
}

fn refresh_label<S: MailStore>(
    acct: &mut Account<S>,
    have: &mut HashMap<String, IdIndex>,
    label: &str,
) -> Result<()> {
    let count = acct.mail.examine(label)?;
    match have.get_mut(label) {
        // Emptied since: nothing new to read (and no search for UIDs that aren't there).
        Some(idx) if count == 0 => {
            if acct.mail.uid_validity() != idx.validity {
                *idx = IdIndex {
                    validity: acct.mail.uid_validity(),
                    ..IdIndex::default()
                };
            }
        }
        Some(idx) => acct.mail.refresh_index(idx)?,
        None => {
            let idx = acct.mail.index_ids()?;
            have.insert(label.to_string(), idx);
        }
    }
    Ok(())
}

fn has_label(have: &HashMap<String, IdIndex>, label: &str, message_id: &str) -> bool {
    have.get(label).is_some_and(|idx| idx.has(message_id))
}

/// Look at the newest Inbox emails (read-only) and decide about each.
pub fn make_plan<S: MailStore>(
    acct: &mut Account<S>,
    model: &Model,
    decided: &Decided,
    opts: &PlanOptions,
    ai: &mut LazyAi,
) -> Result<Plan> {
    let mut plan = Plan::default();
    let inbox = acct.inbox.clone();
    acct.mail.examine(&inbox)?;
    plan.inbox_uidvalidity = acct.mail.uid_validity();
    let mut uids = acct.mail.search_all()?;
    uids.sort_unstable_by(|a, b| b.cmp(a)); // newest first
    plan.inbox_total = uids.len();

    // Cheap pass: Message-IDs only, to skip what we already decided about.
    let mut todo: Vec<(u32, String)> = Vec::new();
    for chunk in uids.chunks(200) {
        let mut ids = acct.mail.fetch_ids(chunk)?;
        ids.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        for (uid, id) in ids {
            match id {
                None => plan.skipped_no_id += 1,
                Some(id) => {
                    plan.inbox_ids.insert(id.clone());
                    plan.inbox_uids.insert(id.clone(), uid);
                    if !opts.recheck && decided.ids.contains(&id) {
                        plan.skipped_decided += 1;
                    } else if todo.len() < opts.limit {
                        todo.push((uid, id));
                    }
                }
            }
        }
    }

    let bar = ui::progress_bar(todo.len() as u64, "Looking at your Inbox");
    let want: Vec<u32> = todo.iter().map(|(u, _)| *u).collect();
    for chunk in want.chunks(FETCH_CHUNK) {
        let mut fetched = acct.fetch_parsed(chunk)?;
        fetched.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        for (uid, m) in fetched {
            bar.inc(1);
            // Undo finds emails again by Message-ID, so one without it is never touched.
            let Some(id) = m.message_id.clone() else {
                plan.skipped_no_id += 1;
                continue;
            };
            let feats = crate::mail::features(&m);
            if ui::is_verbose() {
                let post = model.folder_posteriors(&feats);
                let top: Vec<String> = post
                    .iter()
                    .take(3)
                    .map(|(n, p)| format!("{}={p:.3}", if n.is_empty() { "(other)" } else { n }))
                    .collect();
                let labs: Vec<String> = model
                    .labels
                    .keys()
                    .filter_map(|l| {
                        model
                            .label_probability(l, &feats, opts.thresholds.label_min_negatives)
                            .map(|p| format!("{l}={p:.3}"))
                    })
                    .collect();
                ui::debug(&format!(
                    "plan {id} folders [{}] labels [{}]",
                    top.join(" "),
                    labs.join(" ")
                ));
            }
            let mut v = decide::learner_verdict(
                model,
                &feats,
                &m.from_addr,
                &acct.folders,
                &acct.labels,
                &opts.thresholds,
            );
            if v.needs_ai() && (!acct.folders.is_empty() || !acct.labels.is_empty()) {
                let input = AiInput {
                    from: if m.from_name.is_empty() {
                        m.from_addr.clone()
                    } else {
                        format!("{} <{}>", m.from_name, m.from_addr)
                    },
                    subject: m.subject.clone(),
                    snippet: m.snippet(),
                };
                if let Some(answer) = ai.ask(&input, &acct.folders, &acct.labels) {
                    plan.ai_asked += 1;
                    v = decide::combine_with_ai(
                        v,
                        &answer,
                        &acct.folders,
                        &acct.labels,
                        &opts.thresholds,
                    );
                }
            }
            ui::debug(&format!(
                "verdict {id} folder={} labels=[{}]",
                v.folder
                    .as_ref()
                    .map(|p| p.dest.friendly.as_str())
                    .unwrap_or("-"),
                v.labels
                    .iter()
                    .map(|p| p.dest.friendly.as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            ));
            plan.items.push(Item {
                uid,
                message_id: id,
                from: m.from_addr.clone(),
                subject: m.subject.clone(),
                verdict: v,
            });
        }
    }
    bar.finish_and_clear();
    plan.ai_note = ai.note.clone();

    // Proton shows labelled mail in the Inbox too, so the learner often "suggests" a
    // label the email already has. Leave those out: they change nothing.
    for label in labels_used(plan.items.iter()) {
        let idx = acct
            .mail
            .examine(&label)
            .and_then(|_| acct.mail.index_ids());
        match idx {
            Ok(idx) => {
                plan.label_index.insert(label, idx);
            }
            Err(e) => {
                // E.g. deleted in Proton since we connected: don't add it this run.
                ui::warn(&format!(
                    "Couldn't read the label {label}, so it's left out: {e:#}"
                ));
                for i in &mut plan.items {
                    i.verdict.labels.retain(|p| p.dest.real != label);
                }
            }
        }
    }
    let have = plan.label_index.clone();
    for i in &mut plan.items {
        let before = i.verdict.labels.len();
        let id = i.message_id.clone();
        i.verdict
            .labels
            .retain(|p| !has_label(&have, &p.dest.real, &id));
        plan.labels_already += before - i.verdict.labels.len();
    }
    ui::debug(&format!(
        "{} label(s) left out: the email already has them",
        plan.labels_already
    ));
    Ok(plan)
}

pub fn show_plan(plan: &Plan) {
    let mut by_folder: BTreeMap<String, Vec<&Item>> = BTreeMap::new();
    let mut labels: BTreeMap<String, Vec<&Item>> = BTreeMap::new();
    for i in &plan.items {
        if let Some(p) = i
            .verdict
            .folder
            .as_ref()
            .filter(|_| !i.verdict.is_ai_suggestion())
        {
            by_folder
                .entry(p.dest.friendly.clone())
                .or_default()
                .push(i);
        }
        for l in &i.verdict.labels {
            labels.entry(l.dest.friendly.clone()).or_default().push(i);
        }
    }
    let line = |i: &Item, extra: String| {
        ui::say(&format!(
            "    {}  {}{}",
            ui::moon(&ui::trim_to(
                if i.subject.is_empty() {
                    "(no subject)"
                } else {
                    &i.subject
                },
                48
            )),
            ui::mist(&ui::trim_to(&i.from, 32)),
            extra
        ));
    };
    for (folder, items) in &by_folder {
        ui::say(&format!(
            "  {} {}",
            ui::lilac_bold(&format!("Move to {folder}")),
            ui::mist(&format!("({})", items.len()))
        ));
        for i in items {
            let why = i
                .verdict
                .folder
                .as_ref()
                .map(Pick::reason)
                .unwrap_or_default();
            line(i, ui::mist(&format!("  - {why}")));
        }
    }
    for (label, items) in &labels {
        ui::say(&format!(
            "  {} {}",
            ui::lilac_bold(&format!("Add label {label}")),
            ui::mist(&format!("({})", items.len()))
        ));
        for i in items {
            line(i, String::new());
        }
    }
    let suggested = plan.suggestions();
    if !suggested.is_empty() {
        ui::say(&format!(
            "  {} {}",
            ui::lilac_bold("The local AI suggests these"),
            ui::mist(&format!("({}, only moved if you say yes)", suggested.len()))
        ));
        for i in &suggested {
            let to = i
                .verdict
                .folder
                .as_ref()
                .map(|p| p.dest.friendly.clone())
                .unwrap_or_default();
            line(i, ui::mist(&format!("  -> {to}")));
        }
    }
    let stay: Vec<&Item> = plan
        .items
        .iter()
        .filter(|i| i.verdict.folder.is_none())
        .collect();
    if !stay.is_empty() {
        ui::say(&format!(
            "  {} {}",
            ui::moon_bold("Stays in the Inbox"),
            ui::mist(&format!(
                "({}, not sure enough or not for a folder)",
                stay.len()
            ))
        ));
        for i in stay.iter().take(15) {
            let guess = match &i.verdict.best_guess {
                Some((d, p)) => ui::mist(&format!("  - maybe {} ({:.0}%)", d.friendly, p * 100.0)),
                None => String::new(),
            };
            line(i, guess);
        }
        if stay.len() > 15 {
            ui::info(&format!("    ...and {} more", stay.len() - 15));
        }
    }
    ui::blank();
    let mut summary = format!(
        "Looked at {} of {} emails in your Inbox: {} to move, {} to label, {} stay.",
        plan.items.len(),
        plan.inbox_total,
        plan.to_move(),
        plan.to_label(),
        plan.staying()
    );
    if !suggested.is_empty() {
        summary.push_str(&format!(
            " The local AI suggests moving {} more.",
            suggested.len()
        ));
    }
    if plan.skipped_decided > 0 {
        summary.push_str(&format!(
            " ({} looked at before were skipped; `--recheck` looks again.)",
            plan.skipped_decided
        ));
    }
    ui::info(&summary);
    if plan.ai_asked > 0 {
        ui::info(&format!(
            "The local AI helped with {} of them.",
            plan.ai_asked
        ));
    }
    if plan.labels_already > 0 {
        ui::info(&format!(
            "{} label(s) left out because the email already has them.",
            plan.labels_already
        ));
    }
    if let Some(n) = &plan.ai_note {
        ui::warn(&format!("Note: {n}. The learner worked alone."));
    }
}

/// Actions grouped by destination: real name -> (destination, emails + why).
type Groups<'p> = BTreeMap<String, (Dest, Vec<(&'p Item, &'p Pick)>)>;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Outcome {
    pub moved: usize,
    pub labelled: usize,
    pub stayed: usize,
    pub failed: usize,
    /// Gone from the Inbox before we got to them (moved by hand, deleted...).
    pub gone: usize,
    /// The UID now belongs to a different email (the server renumbered): skipped.
    pub changed: usize,
    /// Why the run stopped early (the Inbox was renumbered); nothing after that was done.
    pub aborted: Option<String>,
}

/// Which planned emails are still exactly where we planned: `now` is a fresh UID FETCH of
/// their Message-IDs. Returns (still the same, gone, now a different email).
pub fn still_the_same<'p>(
    planned: &[&'p Item],
    now: &[(u32, Option<String>)],
) -> (Vec<&'p Item>, usize, usize) {
    let current: HashMap<u32, Option<&str>> =
        now.iter().map(|(u, id)| (*u, id.as_deref())).collect();
    let (mut same, mut gone, mut changed) = (Vec::new(), 0, 0);
    for i in planned {
        match current.get(&i.uid) {
            None => gone += 1,
            Some(Some(id)) if same_message_id(id, &i.message_id) => same.push(*i),
            Some(_) => {
                ui::debug(&format!(
                    "UID {} is no longer {}: skipped",
                    i.uid, i.message_id
                ));
                changed += 1;
            }
        }
    }
    (same, gone, changed)
}

pub const RENUMBERED: &str = "Bridge renumbered your Inbox while I was working (this happens when it \
re-syncs), so I stopped to be safe";

/// Carry out the plan. Labels first (copy, the email stays in the Inbox), then moves.
pub fn apply<S: MailStore>(
    acct: &mut Account<S>,
    plan: &Plan,
    batch_size: usize,
    pause: Duration,
    log: &mut RunLog,
    decided: &mut Decided,
) -> Result<Outcome> {
    let mut out = Outcome::default();
    let inbox = acct.inbox.clone();
    let todo: Vec<&Item> = plan
        .items
        .iter()
        .filter(|i| i.verdict.changes_anything())
        .collect();
    // Never add a label the email already has: undo would then remove YOUR label. The
    // plan read the labels; before each batch only what arrived since is read again, in
    // case you labelled something by hand meanwhile.
    let mut have = plan.label_index.clone();
    let bar = ui::progress_bar(todo.len() as u64, "Sorting");

    for (n, batch) in todo.chunks(batch_size.max(1)).enumerate() {
        if n > 0 {
            std::thread::sleep(pause);
        }
        let unreadable = refresh_labels(acct, &mut have, &labels_used(batch.iter().copied()));

        acct.mail.select(&inbox)?;
        if plan.inbox_uidvalidity.is_some() && acct.mail.uid_validity() != plan.inbox_uidvalidity {
            ui::debug(&format!(
                "Inbox UIDVALIDITY {:?} -> {:?}",
                plan.inbox_uidvalidity,
                acct.mail.uid_validity()
            ));
            out.aborted = Some(RENUMBERED.into());
            break;
        }
        let now = acct
            .mail
            .fetch_ids(&batch.iter().map(|i| i.uid).collect::<Vec<_>>())?;
        let (live, gone, changed) = still_the_same(batch, &now);
        out.gone += gone;
        out.changed += changed;

        // Labels, grouped by label.
        let mut label_groups: Groups<'_> = BTreeMap::new();
        for i in &live {
            for p in &i.verdict.labels {
                if has_label(&have, &p.dest.real, &i.message_id) {
                    continue;
                }
                if unreadable.contains(&p.dest.real) {
                    out.failed += 1;
                    continue;
                }
                label_groups
                    .entry(p.dest.real.clone())
                    .or_insert_with(|| (p.dest.clone(), Vec::new()))
                    .1
                    .push((i, p));
            }
        }
        let mut labelled: HashSet<u32> = HashSet::new();
        for (dest, members) in label_groups.values() {
            let seqs = begin_all(log, ActionKind::Label, &inbox, dest, members)?;
            let uids: Vec<u32> = members.iter().map(|(i, _)| i.uid).collect();
            match acct.mail.add_label(&uids, &dest.real) {
                Ok(()) => {
                    finish_all(log, &seqs, Status::Done, None)?;
                    labelled.extend(uids);
                }
                Err(e) => {
                    ui::warn(&format!("Couldn't add the label {}: {e:#}", dest.friendly));
                    finish_all(log, &seqs, Status::Failed, Some(e.to_string()))?;
                    out.failed += members.len();
                }
            }
        }
        out.labelled += labelled.len();

        // Moves, grouped by folder.
        let mut move_groups: Groups<'_> = BTreeMap::new();
        for i in &live {
            if let Some(p) = &i.verdict.folder {
                move_groups
                    .entry(p.dest.real.clone())
                    .or_insert_with(|| (p.dest.clone(), Vec::new()))
                    .1
                    .push((i, p));
            }
        }
        for (dest, members) in move_groups.values() {
            let seqs = begin_all(log, ActionKind::Move, &inbox, dest, members)?;
            let uids: Vec<u32> = members.iter().map(|(i, _)| i.uid).collect();
            match acct.mail.move_to_folder(&uids, &dest.real) {
                Ok(()) => {
                    finish_all(log, &seqs, Status::Done, None)?;
                    out.moved += members.len();
                }
                Err(e) => {
                    ui::warn(&format!("Couldn't move to {}: {e:#}", dest.friendly));
                    finish_all(log, &seqs, Status::Failed, Some(e.to_string()))?;
                    out.failed += members.len();
                }
            }
        }
        bar.inc(batch.len() as u64);
    }
    bar.finish_and_clear();
    if out.aborted.is_some() {
        // The plan no longer fits the Inbox: remember nothing from it.
        return Ok(out);
    }

    // Remember what stays, so the next runs don't ask again.
    decided.keep_only(&plan.inbox_ids);
    for i in plan.items.iter().filter(|i| i.verdict.folder.is_none()) {
        decided.ids.insert(i.message_id.clone());
        out.stayed += 1;
    }
    Ok(out)
}

fn begin_all(
    log: &mut RunLog,
    kind: ActionKind,
    src: &str,
    dest: &Dest,
    members: &[(&Item, &Pick)],
) -> Result<Vec<u32>> {
    members
        .iter()
        .map(|(i, p)| {
            log.begin(
                kind,
                &i.message_id,
                &i.from,
                &i.subject,
                src,
                &dest.real,
                &dest.friendly,
                p.source,
                p.confidence,
            )
        })
        .collect()
}

fn finish_all(log: &mut RunLog, seqs: &[u32], status: Status, err: Option<String>) -> Result<()> {
    for s in seqs {
        log.finish(*s, status, err.clone())?;
    }
    Ok(())
}

pub fn end_summary(plan: &Plan, out: &Outcome, note: Option<String>) -> EndSummary {
    EndSummary {
        looked_at: plan.items.len(),
        moved: out.moved,
        labelled: out.labelled,
        stayed: out.stayed,
        failed: out.failed,
        note,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::Config;
    use crate::decide::AiAnswer;
    use crate::history::{RunKind, read_runs};
    use crate::testutil::{FakeStore, temp_dir};
    use crate::train::{open_account, tests::trained_fake, train};

    pub struct FakeAi {
        pub answer: AiAnswer,
        pub calls: usize,
    }
    impl Classifier for FakeAi {
        fn classify(&mut self, _: &AiInput, _: &[Dest], _: &[Dest]) -> Result<AiAnswer> {
            self.calls += 1;
            Ok(self.answer.clone())
        }
    }

    fn opts() -> PlanOptions {
        PlanOptions {
            limit: 150,
            recheck: false,
            thresholds: Thresholds::default(),
        }
    }

    pub fn fake_with_inbox() -> FakeStore {
        let mut f = trained_fake();
        f.add(
            "INBOX",
            "<n1@x>",
            "bills@power.example",
            "Power bill December",
            "amount due",
        );
        f.add(
            "INBOX",
            "<n2@x>",
            "new@games.example",
            "Raid this weekend",
            "guild raid loot dungeon party",
        );
        f.add(
            "INBOX",
            "<n3@x>",
            "aunt@family.example",
            "Lunch?",
            "see you sunday",
        );
        f.add(
            "INBOX",
            "",
            "nobody@x.example",
            "No id",
            "power bill amount due",
        );
        f
    }

    #[test]
    fn plan_then_apply_then_everything_is_accounted_for() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let before_total = acct.mail.inner_mut().total_messages();
        let mut decided = Decided::default();
        let plan = make_plan(&mut acct, &model, &decided, &opts(), &mut LazyAi::off()).unwrap();
        assert_eq!(plan.inbox_total, 4);
        assert_eq!(
            plan.skipped_no_id, 1,
            "email without Message-ID is never touched"
        );
        let find = |id: &str| plan.items.iter().find(|i| i.message_id == id).unwrap();
        assert_eq!(
            find("<n1@x>").verdict.folder.as_ref().unwrap().dest.real,
            "Folders/Bills"
        );
        assert_eq!(
            find("<n1@x>").verdict.labels[0].dest.real,
            "Labels/Receipts"
        );
        assert_eq!(
            find("<n2@x>").verdict.folder.as_ref().unwrap().dest.real,
            "Folders/Gaming"
        );
        assert!(find("<n3@x>").verdict.folder.is_none());

        let dir = temp_dir("apply");
        let mut log = RunLog::start(&dir.join("runs.jsonl"), RunKind::Sort, None, false).unwrap();
        let out = apply(&mut acct, &plan, 2, Duration::ZERO, &mut log, &mut decided).unwrap();
        assert_eq!(out.moved, 2);
        assert_eq!(out.labelled, 1);
        assert_eq!(out.stayed, 1);
        assert_eq!(out.failed, 0);
        let fake = acct.mail.inner_mut();
        assert_eq!(
            fake.where_is("<n1@x>"),
            (vec!["Folders/Bills".into()], vec!["Labels/Receipts".into()])
        );
        assert_eq!(fake.where_is("<n3@x>").0, vec!["INBOX".to_string()]);
        assert_eq!(
            fake.total_messages(),
            before_total,
            "nothing lost or duplicated"
        );
        assert!(decided.ids.contains("<n3@x>"));
        // Every change is in the log as done.
        let runs = read_runs(&dir.join("runs.jsonl")).unwrap();
        assert_eq!(runs[0].actions.len(), 3);
        assert!(runs[0].actions.iter().all(|a| a.status == Status::Done));
        // No command touched anything but INBOX -> Folders and INBOX -> Labels.
        for op in &fake.ops {
            assert!(
                op.contains("INBOX -> Folders/") || op.contains("INBOX -> Labels/"),
                "{op}"
            );
        }

        // Next run: the decided email is skipped, nothing left to do.
        let plan2 = make_plan(&mut acct, &model, &decided, &opts(), &mut LazyAi::off()).unwrap();
        assert_eq!(plan2.skipped_decided, 1);
        assert!(plan2.items.is_empty());
        let recheck = PlanOptions {
            recheck: true,
            ..opts()
        };
        let plan3 = make_plan(&mut acct, &model, &decided, &recheck, &mut LazyAi::off()).unwrap();
        assert_eq!(plan3.items.len(), 1);
    }

    #[test]
    fn ai_only_for_unsure_and_validated() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let fake_ai = FakeAi {
            answer: AiAnswer {
                folder: "Work".into(),
                labels: vec!["Receipts".into(), "Family".into(), "Trash".into()],
                sure: true,
            },
            calls: 0,
        };
        let mut ai = LazyAi::ready(Box::new(fake_ai));
        let plan = make_plan(&mut acct, &model, &Decided::default(), &opts(), &mut ai).unwrap();
        assert_eq!(plan.ai_asked, 1, "only the unsure email went to the AI");
        let n3 = plan
            .items
            .iter()
            .find(|i| i.message_id == "<n3@x>")
            .unwrap();
        assert_eq!(
            n3.verdict.folder.as_ref().unwrap().dest.real,
            "Folders/Work"
        );
        // Receipts has learner support (score >= 0.3), Family has no examples at all
        // (no score) and Trash isn't a label: only Receipts is kept.
        let labels: Vec<&str> = n3
            .verdict
            .labels
            .iter()
            .map(|p| p.dest.real.as_str())
            .collect();
        assert_eq!(labels, vec!["Labels/Receipts"]);
        let score = |l: &str| {
            n3.verdict
                .label_scores
                .iter()
                .find(|(r, _)| r == l)
                .map(|(_, p)| *p)
        };
        assert!(score("Labels/Receipts").unwrap() >= 0.3);
        assert!(score("Labels/Family").is_none());
        // A folder only the AI picked is a suggestion, not a planned move.
        assert!(n3.verdict.is_ai_suggestion());
        assert_eq!(plan.to_move(), 2);
        let sugg: Vec<&str> = plan
            .suggestions()
            .iter()
            .map(|i| i.message_id.as_str())
            .collect();
        assert_eq!(sugg, vec!["<n3@x>"]);
        assert!(plan.learner_changes_anything());

        // Not accepted: the folder is taken back (the email stays in the Inbox).
        let mut held_plan = Plan {
            items: plan.items.clone(),
            ..Default::default()
        };
        let held = held_plan.hold_back(&HashSet::new());
        assert_eq!(held.len(), 1);
        assert!(held_plan.suggestions().is_empty());
        assert!(
            held_plan
                .items
                .iter()
                .find(|i| i.message_id == "<n3@x>")
                .unwrap()
                .verdict
                .folder
                .is_none()
        );
        // Accepted: it stays in the plan.
        let mut ok_plan = Plan {
            items: plan.items.clone(),
            ..Default::default()
        };
        assert!(
            ok_plan
                .hold_back(&HashSet::from(["<n3@x>".to_string()]))
                .is_empty()
        );
        assert_eq!(ok_plan.suggestions().len(), 1);
    }

    #[test]
    fn saved_suggestions_come_back_only_while_still_in_the_inbox() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let mut decided = Decided::default();
        decided.ids.insert("<n3@x>".into());
        let mut plan = make_plan(&mut acct, &model, &decided, &opts(), &mut LazyAi::off()).unwrap();
        assert!(plan.items.iter().all(|i| i.message_id != "<n3@x>"));
        let sg = |id: &str, folder: &str| Suggestion {
            message_id: id.into(),
            from: "aunt@family.example".into(),
            subject: "Lunch?".into(),
            folder: folder.into(),
            folder_friendly: folder.trim_start_matches("Folders/").into(),
            reason: "the local AI".into(),
            at: chrono::Utc::now(),
        };
        plan.add_saved_suggestions(
            &[
                sg("<n3@x>", "Folders/Work"),
                sg("<gone@x>", "Folders/Work"),
                sg("<n3@x>", "Folders/NoLongerThere"),
                sg("<n1@x>", "Folders/Work"),
            ],
            &acct.folders,
        );
        let added: Vec<&Item> = plan.suggestions();
        assert_eq!(
            added.len(),
            1,
            "only n3: n1 is planned already, the others are gone"
        );
        assert_eq!(added[0].message_id, "<n3@x>");
        assert_eq!(added[0].uid, plan.inbox_uids["<n3@x>"]);
    }

    #[test]
    fn renumbered_inbox_with_new_uidvalidity_stops_before_touching_anything() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let mut decided = Decided::default();
        let plan = make_plan(&mut acct, &model, &decided, &opts(), &mut LazyAi::off()).unwrap();
        assert_eq!(plan.inbox_uidvalidity, Some(1));
        assert!(plan.changes_anything());
        acct.mail.inner_mut().renumber("INBOX", true);
        acct.mail.inner_mut().ops.clear();

        let dir = temp_dir("renumbered");
        let mut log = RunLog::start(&dir.join("runs.jsonl"), RunKind::Sort, None, false).unwrap();
        let out = apply(&mut acct, &plan, 50, Duration::ZERO, &mut log, &mut decided).unwrap();
        assert_eq!(out.aborted.as_deref(), Some(RENUMBERED));
        assert_eq!((out.moved, out.labelled, out.failed), (0, 0, 0));
        assert_eq!(out.stayed, 0);
        assert!(
            decided.ids.is_empty(),
            "nothing from a stale plan is remembered"
        );
        assert!(
            acct.mail.inner_mut().ops.is_empty(),
            "{:?}",
            acct.mail.inner_mut().ops
        );
        assert_eq!(acct.mail.inner_mut().count("INBOX"), 4);
        let runs = read_runs(&dir.join("runs.jsonl")).unwrap();
        assert!(runs[0].actions.is_empty());
    }

    #[test]
    fn reused_uids_are_caught_by_the_message_id_check() {
        // A server that renumbers WITHOUT changing UIDVALIDITY (against the rules):
        // every planned UID now points at a different email, so nothing is touched.
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let mut decided = Decided::default();
        let plan = make_plan(&mut acct, &model, &decided, &opts(), &mut LazyAi::off()).unwrap();
        let planned = plan
            .items
            .iter()
            .filter(|i| i.verdict.changes_anything())
            .count();
        acct.mail.inner_mut().renumber("INBOX", false);
        acct.mail.inner_mut().ops.clear();

        let dir = temp_dir("reused");
        let mut log = RunLog::start(&dir.join("runs.jsonl"), RunKind::Sort, None, false).unwrap();
        let out = apply(&mut acct, &plan, 50, Duration::ZERO, &mut log, &mut decided).unwrap();
        assert!(out.aborted.is_none());
        assert_eq!(out.changed, planned);
        assert_eq!((out.moved, out.labelled), (0, 0));
        assert!(
            acct.mail.inner_mut().ops.is_empty(),
            "{:?}",
            acct.mail.inner_mut().ops
        );
    }

    #[test]
    fn message_id_matching_before_each_batch() {
        let item = |uid: u32, id: &str| Item {
            uid,
            message_id: id.into(),
            from: String::new(),
            subject: String::new(),
            verdict: Verdict::default(),
        };
        let a = item(1, "<a@x>");
        let b = item(2, "<b@x>");
        let c = item(3, "<c@x>");
        let d = item(4, "<d@x>");
        let now = vec![
            (1, Some(" <a@x> ".to_string())),
            (2, Some("<other@x>".to_string())),
            (4, None),
        ];
        let (same, gone, changed) = still_the_same(&[&a, &b, &c, &d], &now);
        assert_eq!(
            same.iter().map(|i| i.uid).collect::<Vec<_>>(),
            vec![1],
            "only the UID that still holds the planned Message-ID"
        );
        assert_eq!(gone, 1, "uid 3 isn't there any more");
        assert_eq!(
            changed, 2,
            "uid 2 is another email, uid 4 has no Message-ID"
        );
    }

    #[test]
    fn limit_and_lazy_ai_start_failure() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let mut ai = LazyAi::new(|| Ok(None));
        let o = PlanOptions { limit: 2, ..opts() };
        let plan = make_plan(&mut acct, &model, &Decided::default(), &o, &mut ai).unwrap();
        assert_eq!(plan.items.len(), 2);
        // Newest first: n3 and n2 (the email without an id is newest but skipped).
        assert_eq!(plan.items[0].message_id, "<n3@x>");
        assert!(
            plan.ai_note
                .as_deref()
                .unwrap_or("")
                .contains("isn't installed")
        );
    }

    #[test]
    fn plan_leaves_out_labels_the_email_has_and_apply_rechecks() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let plan = make_plan(
            &mut acct,
            &model,
            &Decided::default(),
            &opts(),
            &mut LazyAi::off(),
        )
        .unwrap();
        assert_eq!(plan.labels_already, 0);
        let labelled: Vec<(String, String)> = plan
            .items
            .iter()
            .flat_map(|i| {
                i.verdict
                    .labels
                    .iter()
                    .map(|p| (p.dest.real.clone(), i.message_id.clone()))
            })
            .collect();
        assert!(!labelled.is_empty(), "the fake inbox should get a label");
        // The user adds every planned label by hand before the plan is carried out
        // (Message-ID written without the angle brackets: still the same email).
        for (label, id) in &labelled {
            let bare = id.trim_matches(|c| c == '<' || c == '>');
            acct.mail
                .inner_mut()
                .add(label, bare, "x@y.example", "s", "b");
        }
        let before: Vec<usize> = labelled
            .iter()
            .map(|(l, _)| acct.mail.inner_mut().count(l))
            .collect();
        let dir = temp_dir("apply-recheck");
        let mut log = RunLog::start(&dir.join("runs.jsonl"), RunKind::Sort, None, false).unwrap();
        let out = apply(
            &mut acct,
            &plan,
            10,
            Duration::ZERO,
            &mut log,
            &mut Decided::default(),
        )
        .unwrap();
        assert_eq!(out.labelled, 0, "every label was there by apply time");
        for ((label, _), n) in labelled.iter().zip(before) {
            assert_eq!(
                acct.mail.inner_mut().count(label),
                n,
                "no second copy in {label}"
            );
        }
    }

    #[test]
    fn a_label_that_vanished_is_left_out_not_fatal() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let full = make_plan(
            &mut acct,
            &model,
            &Decided::default(),
            &opts(),
            &mut LazyAi::off(),
        )
        .unwrap();
        let gone = labels_used(full.items.iter());
        assert!(!gone.is_empty());
        // Deleted in Proton after we connected.
        for l in &gone {
            acct.mail.inner_mut().boxes.remove(l);
        }
        let plan = make_plan(
            &mut acct,
            &model,
            &Decided::default(),
            &opts(),
            &mut LazyAi::off(),
        )
        .unwrap();
        assert!(plan.items.iter().all(|i| i.verdict.labels.is_empty()));
        assert_eq!(plan.to_move(), full.to_move(), "folder moves still planned");
    }

    #[test]
    fn existing_label_is_not_added_again_and_failures_are_logged() {
        let cfg = Config::default();
        let mut fake = fake_with_inbox();
        // The user already labelled n1 themselves.
        fake.add(
            "Labels/Receipts",
            "<n1@x>",
            "bills@power.example",
            "Power bill December",
            "amount due",
        );
        fake.fail_moves = 1;
        let mut acct = open_account(fake, &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let plan = make_plan(
            &mut acct,
            &model,
            &Decided::default(),
            &opts(),
            &mut LazyAi::off(),
        )
        .unwrap();
        assert_eq!(plan.labels_already, 1, "n1 already had Receipts");
        let dir = temp_dir("apply2");
        let mut log = RunLog::start(&dir.join("runs.jsonl"), RunKind::Sort, None, false).unwrap();
        let mut decided = Decided::default();
        let out = apply(&mut acct, &plan, 10, Duration::ZERO, &mut log, &mut decided).unwrap();
        assert_eq!(out.labelled, 0, "label was already there");
        assert_eq!(out.failed, 1);
        assert_eq!(out.moved, 1);
        let runs = read_runs(&dir.join("runs.jsonl")).unwrap();
        assert!(runs[0].actions.iter().all(|a| a.kind == ActionKind::Move));
        assert_eq!(
            runs[0]
                .actions
                .iter()
                .filter(|a| a.status == Status::Failed)
                .count(),
            1
        );
    }

    #[test]
    fn email_moved_away_meanwhile_is_skipped() {
        let cfg = Config::default();
        let mut acct = open_account(fake_with_inbox(), &cfg).unwrap();
        let model = train(&mut acct, &cfg).unwrap();
        let plan = make_plan(
            &mut acct,
            &model,
            &Decided::default(),
            &opts(),
            &mut LazyAi::off(),
        )
        .unwrap();
        // The user files n1 by hand before we act.
        let fake = acct.mail.inner_mut();
        let uid = plan
            .items
            .iter()
            .find(|i| i.message_id == "<n1@x>")
            .unwrap()
            .uid;
        fake.boxes
            .get_mut("INBOX")
            .unwrap()
            .retain(|m| m.uid != uid);
        fake.add(
            "Folders/Work",
            "<n1@x>",
            "bills@power.example",
            "Power bill December",
            "amount due",
        );
        let dir = temp_dir("apply3");
        let mut log = RunLog::start(&dir.join("runs.jsonl"), RunKind::Sort, None, false).unwrap();
        let out = apply(
            &mut acct,
            &plan,
            10,
            Duration::ZERO,
            &mut log,
            &mut Decided::default(),
        )
        .unwrap();
        assert_eq!(out.gone, 1);
        assert_eq!(
            acct.mail.inner_mut().where_is("<n1@x>").0,
            vec!["Folders/Work".to_string()]
        );
    }
}

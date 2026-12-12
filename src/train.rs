//! Opening the account (which folders/labels exist and may be used) and training the
//! learner from the mail already in your folders and labels.

use crate::config::Config;
use crate::imap::mailbox::{Dest, MailboxSet, without_excluded};
use crate::imap::store::{MailStore, SafeMail};
use crate::learner::{self, Model, TrainingDoc};
use crate::mail;
use crate::paths::{Paths, write_private};
use crate::ui;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use std::collections::HashMap;

pub const FETCH_CHUNK: usize = 50;
const RETRAIN_AFTER_HOURS: i64 = 24;

pub struct Account<S: MailStore> {
    pub mail: SafeMail<S>,
    pub boxes: MailboxSet,
    /// Folders we may sort into (after the user's exclusions).
    pub folders: Vec<Dest>,
    /// Labels we may add (after exclusions; empty if labels are turned off).
    pub labels: Vec<Dest>,
    /// Every folder, including excluded ones (the learner still learns them, so mail
    /// that belongs in an excluded folder stays in the Inbox instead of going elsewhere).
    pub all_folders: Vec<Dest>,
    pub inbox: String,
}

pub fn open_account<S: MailStore>(store: S, cfg: &Config) -> Result<Account<S>> {
    let mut mail = SafeMail::new(store)?;
    let boxes = mail.list()?;
    let all_folders = boxes.folders();
    let folders = without_excluded(all_folders.clone(), &cfg.sorting.exclude_folders);
    let labels = if cfg.sorting.use_labels {
        without_excluded(boxes.labels(), &cfg.sorting.exclude_labels)
    } else {
        Vec::new()
    };
    let inbox = boxes.inbox_name();
    Ok(Account {
        mail,
        boxes,
        folders,
        labels,
        all_folders,
        inbox,
    })
}

impl<S: MailStore> Account<S> {
    pub fn signature(&self) -> String {
        let f: Vec<String> = self.all_folders.iter().map(|d| d.real.clone()).collect();
        let l: Vec<String> = self.labels.iter().map(|d| d.real.clone()).collect();
        learner::signature(&f, &l)
    }

    /// The newest `n` UIDs of a mailbox (opened read-only).
    pub fn newest_uids(&mut self, mailbox: &str, n: usize) -> Result<Vec<u32>> {
        self.mail.examine(mailbox)?;
        let mut uids = self.mail.search_all()?;
        uids.sort_unstable_by(|a, b| b.cmp(a));
        uids.truncate(n);
        Ok(uids)
    }

    /// Fetch and parse emails in chunks (BODY.PEEK: nothing is marked read).
    pub fn fetch_parsed(&mut self, uids: &[u32]) -> Result<Vec<(u32, mail::ParsedMail)>> {
        let mut out = Vec::with_capacity(uids.len());
        for chunk in uids.chunks(FETCH_CHUNK) {
            for f in self.mail.fetch(chunk)? {
                out.push((f.uid, mail::parse(&f.header, &f.text)));
            }
        }
        Ok(out)
    }

    /// How many emails each folder/label holds (for the setup wizard).
    pub fn counts(&mut self, dests: &[Dest]) -> Vec<(Dest, u32)> {
        dests
            .iter()
            .map(|d| (d.clone(), self.mail.examine(&d.real).unwrap_or(0)))
            .collect()
    }
}

fn add_doc(
    docs: &mut Vec<TrainingDoc>,
    index: &mut HashMap<String, usize>,
    m: &mail::ParsedMail,
    folder: Option<&str>,
    label: Option<&str>,
) {
    let key = m.message_id.clone();
    if let Some(k) = &key
        && let Some(&i) = index.get(k)
    {
        // Same email seen again (a label copy, or Archive): merge, never overwrite a folder.
        if let Some(l) = label {
            docs[i].labels.insert(l.to_string());
        }
        if docs[i].folder.is_none() {
            docs[i].folder = folder.map(String::from);
        }
        return;
    }
    let mut d = TrainingDoc {
        features: mail::features(m),
        from_addr: m.from_addr.clone(),
        subject: m.subject.clone(),
        folder: folder.map(String::from),
        labels: Default::default(),
    };
    if let Some(l) = label {
        d.labels.insert(l.to_string());
    }
    if let Some(k) = key {
        index.insert(k, docs.len());
    }
    docs.push(d);
}

/// Read up to `train_per_box` newest emails from every folder, Archive and every label,
/// and train a new model.
pub fn train<S: MailStore>(acct: &mut Account<S>, cfg: &Config) -> Result<Model> {
    let per_box = cfg.sorting.train_per_box;
    let mut docs: Vec<TrainingDoc> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    let folders = acct.all_folders.clone();
    let labels = acct.labels.clone();
    let archive = acct.boxes.archive().map(|m| m.name.clone());
    let steps = folders.len() + labels.len() + usize::from(archive.is_some());
    let bar = ui::progress_bar(steps as u64, "Learning from your folders");

    for d in &folders {
        let uids = acct.newest_uids(&d.real, per_box)?;
        for (_, m) in acct.fetch_parsed(&uids)? {
            add_doc(&mut docs, &mut index, &m, Some(&d.real), None);
        }
        bar.inc(1);
    }
    // Archive: extra examples of mail that belongs in no folder.
    if let Some(a) = &archive {
        let uids = acct.newest_uids(a, per_box)?;
        for (_, m) in acct.fetch_parsed(&uids)? {
            add_doc(&mut docs, &mut index, &m, None, None);
        }
        bar.inc(1);
    }
    for d in &labels {
        let uids = acct.newest_uids(&d.real, per_box)?;
        for (_, m) in acct.fetch_parsed(&uids)? {
            add_doc(&mut docs, &mut index, &m, None, Some(&d.real));
        }
        bar.inc(1);
    }
    bar.finish_and_clear();

    let f: Vec<String> = folders.iter().map(|d| d.real.clone()).collect();
    let l: Vec<String> = labels.iter().map(|d| d.real.clone()).collect();
    let model = learner::train(&docs, &f, &l);
    ui::debug(&format!("trained on {} emails", docs.len()));
    Ok(model)
}

pub fn load_model(paths: &Paths) -> Option<Model> {
    let bytes = std::fs::read(paths.model_file()).ok()?;
    let m: Model = serde_json::from_slice(&bytes).ok()?;
    (m.version == learner::MODEL_VERSION).then_some(m)
}

pub fn save_model(paths: &Paths, m: &Model) -> Result<()> {
    write_private(&paths.model_file(), &serde_json::to_vec(m)?).context("saving the learned model")
}

/// Why the model needs retraining, or None if it's fine.
pub fn retrain_reason(model: Option<&Model>, signature: &str) -> Option<&'static str> {
    match model {
        None => Some("nothing learned yet"),
        Some(m) if m.signature != signature => Some("your folders or labels changed"),
        Some(m) if (Utc::now() - m.trained_at).num_hours() >= RETRAIN_AFTER_HOURS => {
            Some("it's been a day since I last learned")
        }
        _ => None,
    }
}

/// Load the model, retraining first if needed (or if `force`).
pub fn ensure_model<S: MailStore>(
    acct: &mut Account<S>,
    cfg: &Config,
    paths: &Paths,
    force: bool,
) -> Result<Model> {
    let existing = load_model(paths);
    let reason = if force {
        Some("you asked me to")
    } else {
        retrain_reason(existing.as_ref(), &acct.signature())
    };
    match (reason, existing) {
        (None, Some(m)) => Ok(m),
        (reason, _) => {
            ui::info(&format!(
                "Learning from the mail in your folders and labels ({})...",
                reason.unwrap_or("")
            ));
            let m = train(acct, cfg)?;
            save_model(paths, &m)?;
            Ok(m)
        }
    }
}

/// Print what the learner knows (after `train` or in the wizard).
pub fn print_summary(model: &Model, acct_folders: &[Dest], labels: &[Dest]) {
    ui::heading("What I learned");
    for d in acct_folders {
        let n = model.folder_docs(&d.real);
        let note = if n >= 5 {
            ui::green("ready")
        } else if n == 0 {
            ui::ember(
                "empty: add a few emails to it so I can learn it, or the local AI will handle it",
            )
        } else {
            ui::ember("only a few examples: add some more, or the local AI will help")
        };
        ui::say(&format!(
            "  {} {} {}",
            ui::moon(&format!("{:<28}", ui::trim_to(&d.friendly, 28))),
            ui::mist(&format!("{n:>4} emails ")),
            note
        ));
    }
    for d in labels {
        let n = model.label_docs(&d.real);
        let note = if n >= 5 {
            ui::green("ready")
        } else {
            ui::ember("too few examples for the learner")
        };
        ui::say(&format!(
            "  {} {} {}",
            ui::lilac(&format!(
                "{:<28}",
                ui::trim_to(&format!("label: {}", d.friendly), 28)
            )),
            ui::mist(&format!("{n:>4} emails ")),
            note
        ));
    }
}

pub fn require_folders<S: MailStore>(acct: &Account<S>) -> Result<()> {
    if acct.folders.is_empty() && acct.labels.is_empty() {
        bail!(
            "I can't find any folders or labels to sort into (or you excluded them all). Make some \
             in Proton Mail (Settings > Folders and labels), then run `sleepy-mail-sorter setup`."
        );
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::FakeStore;

    /// A small mailbox: Bills and Gaming folders with known senders, a Receipts label.
    pub fn trained_fake() -> FakeStore {
        let mut f = FakeStore::proton_like();
        for i in 0..8 {
            let id = format!("<bill{i}@power.example>");
            f.add(
                "Folders/Bills",
                &id,
                "bills@power.example",
                &format!("Your power bill {i}"),
                "amount due invoice payment",
            );
            f.add(
                "Labels/Receipts",
                &id,
                "bills@power.example",
                &format!("Your power bill {i}"),
                "amount due invoice payment",
            );
            f.add(
                "Folders/Gaming",
                &format!("<game{i}@games.example>"),
                &format!("p{i}@games.example"),
                "Raid tonight",
                "guild raid loot dungeon",
            );
            f.add(
                "Archive",
                &format!("<arch{i}@x.example>"),
                "news@misc.example",
                "Weekly digest",
                "articles reading",
            );
        }
        f
    }

    #[test]
    fn training_merges_labels_by_message_id() {
        let mut acct = open_account(trained_fake(), &Config::default()).unwrap();
        let m = train(&mut acct, &Config::default()).unwrap();
        assert_eq!(m.folder_docs("Folders/Bills"), 8);
        assert_eq!(m.folder_docs("Folders/Gaming"), 8);
        assert_eq!(m.folder_docs("Folders/Work"), 0);
        assert_eq!(m.label_docs("Labels/Receipts"), 8);
        // 8 bills (with label) + 8 games + 8 archive = 24 docs, label copies merged.
        assert_eq!(m.all.docs, 24);
        assert!(retrain_reason(Some(&m), &acct.signature()).is_none());
        assert!(retrain_reason(Some(&m), "other").is_some());
        assert!(retrain_reason(None, "x").is_some());
    }

    #[test]
    fn exclusions_and_labels_off() {
        let mut cfg = Config::default();
        cfg.sorting.exclude_folders = vec!["gaming".into()];
        cfg.sorting.use_labels = false;
        let acct = open_account(trained_fake(), &cfg).unwrap();
        assert!(acct.folders.iter().all(|d| d.friendly != "Gaming"));
        assert!(acct.all_folders.iter().any(|d| d.friendly == "Gaming"));
        assert!(acct.labels.is_empty());
    }
}

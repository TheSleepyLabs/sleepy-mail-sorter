//! The tiny built-in learner: sender memory + naive Bayes for folders and labels.
//! Trained on the mail already in your folders and labels; saved as `model.json`.

use crate::mail::Features;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const MODEL_VERSION: u32 = 2;
/// A folder needs at least this many training emails before the learner uses it at all.
pub const MIN_DOCS_TO_LEARN: u32 = 3;
const EXAMPLES_PER_BOX: usize = 3;
/// Name of the "in none of your folders" class in `folder_posteriors` (never a real
/// mailbox name, so it can never become a destination).
pub const OTHER: &str = "";

/// Word counts for one class (a folder, or "has this label").
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClassStats {
    pub docs: u32,
    pub total: f64,
    pub tokens: HashMap<String, f64>,
}

impl ClassStats {
    fn add(&mut self, f: &Features) {
        self.docs += 1;
        for (t, w) in f {
            *self.tokens.entry(t.clone()).or_insert(0.0) += w;
            self.total += w;
        }
    }

    fn log_likelihood(&self, f: &Features, vocab: &HashMap<String, f64>) -> (f64, f64) {
        log_likelihood(
            |t| self.tokens.get(t).copied().unwrap_or(0.0),
            self.total,
            f,
            vocab,
        )
    }
}

/// (sum of weight * log P(token | class), sum of weights), Laplace smoothed. Tokens never
/// seen in training are skipped (they say nothing about any class).
fn log_likelihood(
    count: impl Fn(&str) -> f64,
    total: f64,
    f: &Features,
    vocab: &HashMap<String, f64>,
) -> (f64, f64) {
    let denom = (total + vocab.len() as f64).ln();
    f.iter()
        .filter(|(t, _)| vocab.contains_key(*t))
        .fold((0.0, 0.0), |(s, n), (t, w)| {
            (s + w * ((count(t) + 1.0).ln() - denom), n + w)
        })
}

/// Naive Bayes treats every word as independent evidence, so a long email "proves" its
/// class many times over, and with a few hundred training emails a handful of shared
/// words already gives 99% for mail unlike anything it has seen. We keep the average
/// evidence per word but count at most `EVIDENCE_WORDS` words of it, each at
/// `EVIDENCE_SCALE` strength, so the 85%/90% thresholds mean "clearly like that folder".
/// (Tuned on the test mailbox for zero wrong moves; unsure mail stays or goes to the AI.)
pub const EVIDENCE_WORDS: f64 = 10.0;
pub const EVIDENCE_SCALE: f64 = 0.5;

fn tempered((sum, weight): (f64, f64)) -> f64 {
    if weight <= 0.0 {
        0.0
    } else {
        EVIDENCE_SCALE * sum / weight * weight.min(EVIDENCE_WORDS)
    }
}

/// One training email after merging all mailboxes it appears in (by Message-ID).
#[derive(Debug, Clone, Default)]
pub struct TrainingDoc {
    pub features: Features,
    pub from_addr: String,
    pub subject: String,
    /// Real folder name, if it sits in one of your folders.
    pub folder: Option<String>,
    /// Real label mailbox names it carries.
    pub labels: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Model {
    pub version: u32,
    pub trained_at: DateTime<Utc>,
    /// Which folders and labels existed when trained; a change triggers retraining.
    pub signature: String,
    pub folders: BTreeMap<String, ClassStats>,
    /// Positive counts per label; negatives = `all` minus positives.
    pub labels: BTreeMap<String, ClassStats>,
    /// Every training email together (its token list is also the vocabulary).
    pub all: ClassStats,
    /// Training mail that is in none of your folders (Archive, label-only mail): the
    /// "leave it in the Inbox" class.
    #[serde(default)]
    pub other: ClassStats,
    /// sender address -> real folder -> how many training emails.
    pub senders: HashMap<String, BTreeMap<String, u32>>,
    /// Up to 3 example subjects per folder/label (shown to the local AI).
    pub examples: BTreeMap<String, Vec<String>>,
}

/// "Folders and labels that exist", sorted, so a change can be noticed.
pub fn signature(folders: &[String], labels: &[String]) -> String {
    let mut all: Vec<String> = folders
        .iter()
        .map(|f| format!("F:{f}"))
        .chain(labels.iter().map(|l| format!("L:{l}")))
        .collect();
    all.sort();
    all.join("\n")
}

pub fn train(docs: &[TrainingDoc], folders: &[String], labels: &[String]) -> Model {
    let mut m = Model {
        version: MODEL_VERSION,
        trained_at: Utc::now(),
        signature: signature(folders, labels),
        folders: folders
            .iter()
            .map(|f| (f.clone(), ClassStats::default()))
            .collect(),
        labels: labels
            .iter()
            .map(|l| (l.clone(), ClassStats::default()))
            .collect(),
        all: ClassStats::default(),
        other: ClassStats::default(),
        senders: HashMap::new(),
        examples: BTreeMap::new(),
    };
    for d in docs {
        m.all.add(&d.features);
        if let Some(f) = d.folder.as_ref().filter(|f| m.folders.contains_key(*f)) {
            if let Some(c) = m.folders.get_mut(f) {
                c.add(&d.features);
            }
            if !d.from_addr.is_empty() {
                *m.senders
                    .entry(d.from_addr.clone())
                    .or_default()
                    .entry(f.clone())
                    .or_insert(0) += 1;
            }
            add_example(&mut m.examples, f, &d.subject);
        } else {
            m.other.add(&d.features);
        }
        for l in &d.labels {
            if let Some(c) = m.labels.get_mut(l) {
                c.add(&d.features);
                add_example(&mut m.examples, l, &d.subject);
            }
        }
    }
    m
}

fn add_example(ex: &mut BTreeMap<String, Vec<String>>, boxname: &str, subject: &str) {
    let list = ex.entry(boxname.to_string()).or_default();
    let s = subject.trim();
    if list.len() < EXAMPLES_PER_BOX && !s.is_empty() && !list.iter().any(|x| x == s) {
        list.push(crate::ui::trim_to(s, 80));
    }
}

impl Model {
    /// Folders the learner can actually use (enough training mail).
    pub fn learnable_folders(&self) -> Vec<&String> {
        self.folders
            .iter()
            .filter(|(_, c)| c.docs >= MIN_DOCS_TO_LEARN)
            .map(|(n, _)| n)
            .collect()
    }

    pub fn folder_docs(&self, folder: &str) -> u32 {
        self.folders.get(folder).map(|c| c.docs).unwrap_or(0)
    }

    pub fn label_docs(&self, label: &str) -> u32 {
        self.labels.get(label).map(|c| c.docs).unwrap_or(0)
    }

    /// P(folder | email) for every learnable folder, highest first. Empty if fewer
    /// than two folders are learnable (one folder would "win" every email).
    /// The "in none of your folders" class (`OTHER`) competes too when there is enough
    /// such mail; when it wins, the email stays in the Inbox.
    pub fn folder_posteriors(&self, f: &Features) -> Vec<(String, f64)> {
        let mut eligible: Vec<(&str, &ClassStats)> = self
            .folders
            .iter()
            .filter(|(_, c)| c.docs >= MIN_DOCS_TO_LEARN)
            .map(|(n, c)| (n.as_str(), c))
            .collect();
        if eligible.len() < 2 {
            return Vec::new();
        }
        if self.other.docs >= MIN_DOCS_TO_LEARN {
            eligible.push((OTHER, &self.other));
        }
        let n: f64 = eligible.iter().map(|(_, c)| f64::from(c.docs)).sum();
        let scores: Vec<f64> = eligible
            .iter()
            .map(|(_, c)| {
                (f64::from(c.docs) / n).ln() + tempered(c.log_likelihood(f, &self.all.tokens))
            })
            .collect();
        let probs = softmax(&scores);
        let mut out: Vec<(String, f64)> = eligible
            .iter()
            .zip(probs)
            .map(|((name, _), p)| ((*name).to_string(), p))
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        out
    }

    /// P(email has this label). None if there isn't enough data either way.
    pub fn label_probability(&self, label: &str, f: &Features, min_neg: u32) -> Option<f64> {
        let pos = self.labels.get(label)?;
        let neg_docs = self.all.docs.saturating_sub(pos.docs);
        if pos.docs == 0 || neg_docs < min_neg {
            return None;
        }
        let vocab = &self.all.tokens;
        // Negatives = all training mail minus the mail with this label.
        let neg_count = |t: &str| {
            (vocab.get(t).copied().unwrap_or(0.0) - pos.tokens.get(t).copied().unwrap_or(0.0))
                .max(0.0)
        };
        let neg_total = (self.all.total - pos.total).max(0.0);
        let n = f64::from(pos.docs + neg_docs);
        let sp = (f64::from(pos.docs) / n).ln() + tempered(pos.log_likelihood(f, vocab));
        let sn = (f64::from(neg_docs) / n).ln()
            + tempered(log_likelihood(neg_count, neg_total, f, vocab));
        Some(1.0 / (1.0 + (sn - sp).exp()))
    }

    /// The sender-memory rule: (folder, share) if this sender was seen at least
    /// `min_count` times and `min_share` of those were in one folder.
    pub fn sender_folder(
        &self,
        addr: &str,
        min_count: u32,
        min_share: f64,
    ) -> Option<(String, f64)> {
        let counts = self.senders.get(addr)?;
        let total: u32 = counts.values().sum();
        let (best, n) = counts.iter().max_by_key(|(_, n)| **n)?;
        let share = f64::from(*n) / f64::from(total);
        (total >= min_count && share >= min_share).then(|| (best.clone(), share))
    }
}

pub fn softmax(scores: &[f64]) -> Vec<f64> {
    let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let exps: Vec<f64> = scores.iter().map(|s| (s - max).exp()).collect();
    let sum: f64 = exps.iter().sum();
    exps.iter().map(|e| e / sum).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mail::{ParsedMail, features};

    pub fn doc(
        from: &str,
        subject: &str,
        body: &str,
        folder: Option<&str>,
        labels: &[&str],
    ) -> TrainingDoc {
        let m = ParsedMail {
            from_addr: from.into(),
            subject: subject.into(),
            body: body.into(),
            ..Default::default()
        };
        TrainingDoc {
            features: features(&m),
            from_addr: from.into(),
            subject: subject.into(),
            folder: folder.map(String::from),
            labels: labels.iter().map(|s| s.to_string()).collect(),
        }
    }

    pub fn sample_model() -> Model {
        let mut docs = Vec::new();
        for i in 0..8 {
            docs.push(doc(
                "bills@power.example",
                &format!("Your power bill {i}"),
                "amount due invoice payment kwh",
                Some("Folders/Bills"),
                &["Labels/Receipts"],
            ));
            docs.push(doc(
                &format!("friend{i}@games.example"),
                "New raid tonight",
                "guild raid loot dungeon party",
                Some("Folders/Gaming"),
                &[],
            ));
            docs.push(doc(
                "news@misc.example",
                "Weekly digest",
                "articles digest weekly reading",
                None,
                &[],
            ));
        }
        train(
            &docs,
            &[
                "Folders/Bills".into(),
                "Folders/Gaming".into(),
                "Folders/Empty".into(),
            ],
            &["Labels/Receipts".into()],
        )
    }

    #[test]
    fn learns_folders() {
        let m = sample_model();
        let f = features(&ParsedMail {
            from_addr: "someone@new.example".into(),
            subject: "invoice".into(),
            body: "payment amount due".into(),
            ..Default::default()
        });
        let post = m.folder_posteriors(&f);
        assert_eq!(post[0].0, "Folders/Bills");
        assert!(post[0].1 > 0.9);
        // Bills, Gaming and "none of your folders" (the 8 unfiled digests); the empty
        // folder isn't learnable.
        assert_eq!(post.len(), 3);
        assert!(post.iter().any(|(n, _)| n == OTHER));
        assert!(!post.iter().any(|(n, _)| n == "Folders/Empty"));
        let total: f64 = post.iter().map(|p| p.1).sum();
        assert!((total - 1.0).abs() < 1e-9);
    }

    #[test]
    fn one_shared_word_is_not_enough_to_be_sure() {
        let m = sample_model();
        // A long email about something else that happens to say "invoice" once.
        let f = features(&ParsedMail {
            from_addr: "stranger@elsewhere.example".into(),
            subject: "Garden club meeting".into(),
            body: "seedlings compost tomatoes watering roster invoice sunday morning".into(),
            ..Default::default()
        });
        let post = m.folder_posteriors(&f);
        assert!(post[0].1 < 0.85, "{post:?}");
    }

    #[test]
    fn sender_memory() {
        let m = sample_model();
        let (f, share) = m.sender_folder("bills@power.example", 3, 0.9).unwrap();
        assert_eq!(f, "Folders/Bills");
        assert_eq!(share, 1.0);
        assert!(
            m.sender_folder("friend1@games.example", 3, 0.9).is_none(),
            "seen once"
        );
        assert!(m.sender_folder("nobody@x.example", 3, 0.9).is_none());
    }

    #[test]
    fn labels_need_negatives() {
        let m = sample_model();
        let f = features(&ParsedMail {
            from_addr: "bills@power.example".into(),
            subject: "Your power bill".into(),
            body: "invoice amount due".into(),
            ..Default::default()
        });
        let p = m.label_probability("Labels/Receipts", &f, 5).unwrap();
        assert!(p > 0.9, "{p}");
        let g = features(&ParsedMail {
            from_addr: "x@games.example".into(),
            subject: "raid".into(),
            body: "guild loot".into(),
            ..Default::default()
        });
        assert!(m.label_probability("Labels/Receipts", &g, 5).unwrap() < 0.1);
        assert!(m.label_probability("Labels/Receipts", &f, 1000).is_none());
        assert!(m.label_probability("Labels/Unknown", &f, 5).is_none());
    }

    #[test]
    fn single_folder_never_wins_everything() {
        let docs = vec![doc("a@b.c", "x", "y", Some("Folders/Only"), &[]); 10];
        let m = train(&docs, &["Folders/Only".into()], &[]);
        assert!(m.folder_posteriors(&docs[0].features).is_empty());
    }

    #[test]
    fn model_survives_json() {
        let m = sample_model();
        let back: Model = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(back.folders, m.folders);
        assert_eq!(back.examples["Folders/Bills"].len(), 3);
    }

    #[test]
    fn softmax_is_stable() {
        let p = softmax(&[-10000.0, -10001.0]);
        assert!((p[0] + p[1] - 1.0).abs() < 1e-12);
        assert!(p[0] > p[1]);
    }
}

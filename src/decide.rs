//! Deciding where one email goes. Pure functions only (no IMAP, no files), so every rule
//! is unit-tested:
//!
//! 1. Sender memory: a sender filed in one folder (3+ times, 90%+) goes there.
//! 2. Folder learner: naive Bayes, accept p >= 0.85 if that folder has 5+ training emails.
//! 3. Label learners: add a label if p >= 0.90 and it has 5+ examples.
//!    The email is kept in the Inbox WITHOUT asking the AI when the learner is sure it
//!    looks like mail you keep in no folder, or when the sender or the best match points
//!    to a folder you excluded.
//! 4. Local AI, only when 1 and 2 weren't sure: accepted only if it says `sure` and the
//!    names are real, current destinations. Its labels also need the label learner to
//!    give them at least 0.3. Its folder picks are suggestions (`Source::Ai`): the caller
//!    decides whether they are carried out (see `sorter`).
//! 5. Otherwise the email stays in the Inbox.

use crate::imap::mailbox::Dest;
use crate::learner::Model;
use crate::mail::Features;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub sender_min_count: u32,
    pub sender_min_share: f64,
    pub folder_min_p: f64,
    pub folder_min_docs: u32,
    pub label_min_p: f64,
    pub label_min_docs: u32,
    /// A label also needs this many training emails WITHOUT it, or "has label" can't be
    /// told apart from "any email" and it would be added to everything.
    pub label_min_negatives: u32,
    /// A label the local AI picks is only added if the label learner gives it at least
    /// this much (the AI alone added wrong labels in tests).
    pub ai_label_min_score: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            sender_min_count: 3,
            sender_min_share: 0.90,
            folder_min_p: 0.85,
            folder_min_docs: 5,
            label_min_p: 0.90,
            label_min_docs: 5,
            label_min_negatives: 5,
            ai_label_min_score: 0.3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Sender,
    Learner,
    Ai,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    pub dest: Dest,
    pub source: Source,
    pub confidence: f64,
}

impl Pick {
    pub fn reason(&self) -> String {
        match self.source {
            Source::Sender => "you always file this sender there".into(),
            Source::Learner => format!(
                "looks like your other mail there ({:.0}% sure)",
                self.confidence * 100.0
            ),
            Source::Ai => "the local AI was sure".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    pub folder: Option<Pick>,
    pub labels: Vec<Pick>,
    /// The learner's best folder guess even when not sure (for the preview).
    pub best_guess: Option<(Dest, f64)>,
    /// Keep it in the Inbox and don't ask the AI: the learner is sure it looks like mail
    /// you keep in no folder, or it belongs in a folder you excluded (the AI would then
    /// pick the next-best allowed folder, which is wrong).
    pub keep_in_inbox: bool,
    /// The label learner's score for each label it has enough examples for (real name).
    pub label_scores: Vec<(String, f64)>,
}

impl Verdict {
    /// Ask the local AI only when the learner had no confident answer (a folder, or
    /// "keep it in the Inbox").
    pub fn needs_ai(&self) -> bool {
        self.folder.is_none() && !self.keep_in_inbox
    }

    /// The folder move came from the local AI alone: a suggestion, not carried out
    /// automatically unless the user agrees (or turned on `ai.auto_move`).
    pub fn is_ai_suggestion(&self) -> bool {
        self.folder.as_ref().is_some_and(|p| p.source == Source::Ai)
    }

    pub fn changes_anything(&self) -> bool {
        self.folder.is_some() || !self.labels.is_empty()
    }
}

fn find<'a>(dests: &'a [Dest], real: &str) -> Option<&'a Dest> {
    dests.iter().find(|d| d.real == real)
}

/// Steps 1-3. `folders`/`labels` are the CURRENT allowed destinations (excluded and
/// deleted ones are not in them), so a stale model can never send mail somewhere gone.
pub fn learner_verdict(
    model: &Model,
    features: &Features,
    from_addr: &str,
    folders: &[Dest],
    labels: &[Dest],
    th: &Thresholds,
) -> Verdict {
    let mut v = Verdict::default();

    // Sender memory. A sender you always file in a folder you excluded stays in the
    // Inbox: no other folder is tried for it.
    let mut sender_excluded = false;
    if let Some((real, share)) =
        model.sender_folder(from_addr, th.sender_min_count, th.sender_min_share)
    {
        match find(folders, &real) {
            Some(dest) => {
                v.folder = Some(Pick {
                    dest: dest.clone(),
                    source: Source::Sender,
                    confidence: share,
                })
            }
            None => sender_excluded = true,
        }
    }

    let post = model.folder_posteriors(features);
    if let Some((real, p)) = post.first() {
        let is_other = real == crate::learner::OTHER;
        if is_other && *p >= th.folder_min_p && v.folder.is_none() {
            v.keep_in_inbox = true;
        }
        // If the best match is an excluded/removed folder, it stays: we never fall back to
        // the second-best guess (or the AI), which would be a confident-looking wrong answer.
        if !is_other && v.folder.is_none() && find(folders, real).is_none() {
            v.keep_in_inbox = true;
        }
        if sender_excluded {
            v.keep_in_inbox = true;
        }
        if let Some(dest) = find(folders, real) {
            v.best_guess = Some((dest.clone(), *p));
            if v.folder.is_none()
                && !sender_excluded
                && *p >= th.folder_min_p
                && model.folder_docs(real) >= th.folder_min_docs
            {
                v.folder = Some(Pick {
                    dest: dest.clone(),
                    source: Source::Learner,
                    confidence: *p,
                });
            }
        }
    }

    if sender_excluded {
        v.keep_in_inbox = true;
    }

    for dest in labels {
        let Some(p) = model.label_probability(&dest.real, features, th.label_min_negatives) else {
            continue;
        };
        v.label_scores.push((dest.real.clone(), p));
        if model.label_docs(&dest.real) < th.label_min_docs {
            continue;
        }
        if p >= th.label_min_p {
            v.labels.push(Pick {
                dest: dest.clone(),
                source: Source::Learner,
                confidence: p,
            });
        }
    }
    v
}

/// What the local AI answered, with names exactly as it was shown them (friendly).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AiAnswer {
    pub folder: String,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub sure: bool,
}

/// Step 4: add the AI's answer to the learner's verdict. Only accepted when the AI is
/// sure and every name is one of the real current destinations; unknown names are
/// dropped (never created). A label also needs the label learner's score to be at
/// least `th.ai_label_min_score` (labels the learner knows too little about are never
/// added by the AI).
pub fn combine_with_ai(
    mut v: Verdict,
    ai: &AiAnswer,
    folders: &[Dest],
    labels: &[Dest],
    th: &Thresholds,
) -> Verdict {
    if !ai.sure {
        return v;
    }
    if v.folder.is_none()
        && !v.keep_in_inbox
        && let Some(dest) = folders.iter().find(|d| d.friendly == ai.folder)
    {
        v.folder = Some(Pick {
            dest: dest.clone(),
            source: Source::Ai,
            confidence: 1.0,
        });
    }
    for name in &ai.labels {
        let Some(dest) = labels.iter().find(|d| &d.friendly == name) else {
            continue;
        };
        if v.labels.iter().any(|p| p.dest.real == dest.real) {
            continue;
        }
        let score = v
            .label_scores
            .iter()
            .find(|(real, _)| *real == dest.real)
            .map(|(_, p)| *p);
        if score.is_none_or(|p| p < th.ai_label_min_score) {
            continue;
        }
        v.labels.push(Pick {
            dest: dest.clone(),
            source: Source::Ai,
            confidence: 1.0,
        });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learner::tests::sample_model;
    use crate::mail::{ParsedMail, features};

    fn d(real: &str) -> Dest {
        Dest {
            real: real.into(),
            friendly: crate::imap::mailbox::friendly_name(real, '/'),
        }
    }

    fn f(from: &str, subject: &str, body: &str) -> Features {
        features(&ParsedMail {
            from_addr: from.into(),
            subject: subject.into(),
            body: body.into(),
            ..Default::default()
        })
    }

    fn folders() -> Vec<Dest> {
        vec![d("Folders/Bills"), d("Folders/Gaming")]
    }
    fn labels() -> Vec<Dest> {
        vec![d("Labels/Receipts")]
    }

    #[test]
    fn known_sender_goes_to_its_folder() {
        let m = sample_model();
        let v = learner_verdict(
            &m,
            &f("bills@power.example", "hello", "nothing"),
            "bills@power.example",
            &folders(),
            &labels(),
            &Thresholds::default(),
        );
        let pick = v.folder.unwrap();
        assert_eq!(pick.dest.real, "Folders/Bills");
        assert_eq!(pick.source, Source::Sender);
    }

    #[test]
    fn learner_needs_confidence_and_examples() {
        let m = sample_model();
        let feats = f("new@x.example", "invoice", "payment amount due kwh");
        let v = learner_verdict(
            &m,
            &feats,
            "new@x.example",
            &folders(),
            &labels(),
            &Thresholds::default(),
        );
        assert_eq!(v.folder.as_ref().unwrap().source, Source::Learner);

        let strict = Thresholds {
            folder_min_docs: 100,
            ..Default::default()
        };
        let v = learner_verdict(&m, &feats, "new@x.example", &folders(), &labels(), &strict);
        assert!(v.folder.is_none() && v.needs_ai());
        assert_eq!(v.best_guess.unwrap().0.real, "Folders/Bills");

        let unsure = Thresholds {
            folder_min_p: 1.01,
            ..Default::default()
        };
        assert!(
            learner_verdict(&m, &feats, "", &folders(), &labels(), &unsure)
                .folder
                .is_none()
        );
    }

    #[test]
    fn sure_it_belongs_in_no_folder_means_stay_without_ai() {
        let m = sample_model();
        let feats = f(
            "news@digest.example",
            "Weekly digest",
            "articles digest weekly reading",
        );
        let v = learner_verdict(
            &m,
            &feats,
            "",
            &folders(),
            &labels(),
            &Thresholds::default(),
        );
        assert!(v.folder.is_none());
        assert!(v.keep_in_inbox, "{:?}", m.folder_posteriors(&feats));
        assert!(
            !v.needs_ai(),
            "the AI must not be asked to find it a folder anyway"
        );
        assert!(!v.changes_anything());
    }

    #[test]
    fn excluded_folder_means_stay_not_second_best() {
        let m = sample_model();
        let feats = f("new@x.example", "invoice", "payment amount due kwh");
        let only_gaming = vec![d("Folders/Gaming")];
        let v = learner_verdict(
            &m,
            &feats,
            "new@x.example",
            &only_gaming,
            &[],
            &Thresholds::default(),
        );
        assert!(v.folder.is_none());
        assert!(
            v.keep_in_inbox && !v.needs_ai(),
            "the AI must not pick another folder for mail that belongs in an excluded one"
        );
        // The sender rule respects exclusions too.
        let v = learner_verdict(
            &m,
            &f("bills@power.example", "x", "y"),
            "bills@power.example",
            &only_gaming,
            &[],
            &Thresholds::default(),
        );
        assert!(v.folder.is_none());
        assert!(v.keep_in_inbox && !v.needs_ai());
        // And an AI answer can't move it anyway.
        let a = AiAnswer {
            folder: "Gaming".into(),
            labels: vec![],
            sure: true,
        };
        assert!(
            combine_with_ai(v, &a, &only_gaming, &[], &Thresholds::default())
                .folder
                .is_none()
        );
    }

    #[test]
    fn ai_labels_need_some_support_from_the_label_learner() {
        let base = Verdict {
            label_scores: vec![("Labels/Receipts".into(), 0.31)],
            ..Default::default()
        };
        let a = AiAnswer {
            folder: "none".into(),
            labels: vec!["Receipts".into()],
            sure: true,
        };
        let th = Thresholds::default();
        let v = combine_with_ai(base.clone(), &a, &folders(), &labels(), &th);
        assert_eq!(v.labels.len(), 1);
        assert_eq!(v.labels[0].source, Source::Ai);
        let weak = Verdict {
            label_scores: vec![("Labels/Receipts".into(), 0.1)],
            ..Default::default()
        };
        assert!(
            combine_with_ai(weak, &a, &folders(), &labels(), &th)
                .labels
                .is_empty()
        );
        // No score at all (too few examples): the AI alone isn't enough.
        assert!(
            combine_with_ai(Verdict::default(), &a, &folders(), &labels(), &th)
                .labels
                .is_empty()
        );
    }

    #[test]
    fn labels_are_added_when_sure() {
        let m = sample_model();
        let feats = f(
            "bills@power.example",
            "Your power bill",
            "invoice amount due",
        );
        let v = learner_verdict(
            &m,
            &feats,
            "bills@power.example",
            &folders(),
            &labels(),
            &Thresholds::default(),
        );
        assert_eq!(v.labels.len(), 1);
        assert_eq!(v.labels[0].dest.real, "Labels/Receipts");
        // Excluded label: never added.
        let v = learner_verdict(
            &m,
            &feats,
            "bills@power.example",
            &folders(),
            &[],
            &Thresholds::default(),
        );
        assert!(v.labels.is_empty());
    }

    #[test]
    fn ai_answer_is_validated() {
        let empty = Verdict::default();
        let sure = AiAnswer {
            folder: "Gaming".into(),
            labels: vec!["Receipts".into(), "Made Up".into()],
            sure: true,
        };
        let th = Thresholds::default();
        let with_scores = Verdict {
            label_scores: vec![("Labels/Receipts".into(), 0.9)],
            ..Default::default()
        };
        let v = combine_with_ai(with_scores, &sure, &folders(), &labels(), &th);
        assert_eq!(v.folder.as_ref().unwrap().dest.real, "Folders/Gaming");
        assert_eq!(v.folder.as_ref().unwrap().source, Source::Ai);
        assert!(v.is_ai_suggestion());
        assert_eq!(v.labels.len(), 1, "made-up label dropped");

        let not_sure = AiAnswer {
            sure: false,
            ..sure.clone()
        };
        assert_eq!(
            combine_with_ai(empty.clone(), &not_sure, &folders(), &labels(), &th),
            empty
        );

        for bad in ["none", "Trash", "Folders/Gaming", "INBOX", ""] {
            let a = AiAnswer {
                folder: bad.into(),
                labels: vec![],
                sure: true,
            };
            assert!(
                combine_with_ai(empty.clone(), &a, &folders(), &labels(), &th)
                    .folder
                    .is_none(),
                "{bad}"
            );
        }
    }

    #[test]
    fn ai_never_overrides_the_learner_folder() {
        let v = Verdict {
            folder: Some(Pick {
                dest: d("Folders/Bills"),
                source: Source::Sender,
                confidence: 1.0,
            }),
            ..Default::default()
        };
        let a = AiAnswer {
            folder: "Gaming".into(),
            labels: vec![],
            sure: true,
        };
        let out = combine_with_ai(v, &a, &folders(), &labels(), &Thresholds::default());
        assert!(!out.is_ai_suggestion());
        assert_eq!(out.folder.unwrap().dest.real, "Folders/Bills");
    }
}

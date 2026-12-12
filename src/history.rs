//! `runs.jsonl`: every action is written down BEFORE it is done (status "pending") and
//! again after (done / failed). `undo` and `history` read it back. One JSON object per
//! line, so a crash mid-run never corrupts earlier lines.
//!
//! Also `decided.json`: Message-IDs we looked at and left in the Inbox, so scheduled runs
//! don't keep asking the AI about the same emails (`--recheck` clears it).

use crate::decide::Source;
use crate::paths::{open_private, write_private};
use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunKind {
    Sort,
    Undo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionKind {
    /// Moved from the Inbox into a folder.
    Move,
    /// Label added (copied into Labels/...).
    Label,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Written before the IMAP command; still "pending" afterwards = we crashed mid-way.
    Pending,
    Done,
    Failed,
    /// Put back by `undo`.
    Undone,
    /// `undo` couldn't find it any more (you moved or deleted it yourself).
    NotFound,
    UndoFailed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Event {
    Run {
        run: String,
        at: DateTime<Utc>,
        kind: RunKind,
        /// For undo runs: which sort run is being put back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        undoes: Option<String>,
        #[serde(default)]
        scheduled: bool,
    },
    Action {
        run: String,
        seq: u32,
        kind: ActionKind,
        message_id: String,
        from: String,
        subject: String,
        src: String,
        dest: String,
        dest_friendly: String,
        source: Source,
        confidence: f64,
        status: Status,
    },
    Status {
        run: String,
        seq: u32,
        status: Status,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    End {
        run: String,
        at: DateTime<Utc>,
        looked_at: usize,
        moved: usize,
        labelled: usize,
        stayed: usize,
        failed: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub seq: u32,
    pub kind: ActionKind,
    pub message_id: String,
    pub from: String,
    pub subject: String,
    pub src: String,
    pub dest: String,
    pub dest_friendly: String,
    pub source: Source,
    pub confidence: f64,
    pub status: Status,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: String,
    pub at: DateTime<Utc>,
    pub kind: RunKind,
    pub undoes: Option<String>,
    pub scheduled: bool,
    pub actions: Vec<Action>,
    pub end: Option<EndSummary>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EndSummary {
    pub looked_at: usize,
    pub moved: usize,
    pub labelled: usize,
    pub stayed: usize,
    pub failed: usize,
    pub note: Option<String>,
}

impl Run {
    /// Actions that may have changed the mailbox and haven't been put back yet.
    /// "Pending" and "Failed" count too: a command can fail after the server already did
    /// it (a timeout, a lost connection), so undo looks for the email and reports
    /// "not found" when it really didn't happen.
    pub fn undoable(&self) -> Vec<&Action> {
        self.actions
            .iter()
            .filter(|a| {
                matches!(
                    a.status,
                    Status::Done | Status::Pending | Status::Failed | Status::UndoFailed
                )
            })
            .collect()
    }

    /// Has an undo run already put this run back (fully or partly)?
    pub fn was_undone(&self) -> bool {
        self.actions.iter().any(|a| a.status == Status::Undone)
    }

    pub fn local_time(&self) -> String {
        self.at
            .with_timezone(&Local)
            .format("%a %d %b %Y %H:%M")
            .to_string()
    }
}

/// Unique per run: time + process id + a counter (two runs can start in the same
/// millisecond inside one process, e.g. a sort and its undo in tests).
pub fn new_run_id() -> String {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "{}-{:04x}{:02x}",
        Utc::now().format("%Y%m%dT%H%M%S%.3fZ"),
        std::process::id() & 0xffff,
        n & 0xff
    )
}

/// Appends events to runs.jsonl, flushing every line (the log must be on disk before the
/// IMAP command it describes is sent).
pub struct RunLog {
    path: PathBuf,
    pub run: String,
    seq: u32,
}

impl RunLog {
    pub fn start(
        path: &Path,
        kind: RunKind,
        undoes: Option<String>,
        scheduled: bool,
    ) -> Result<Self> {
        let mut log = Self {
            path: path.to_path_buf(),
            run: new_run_id(),
            seq: 0,
        };
        log.write(&Event::Run {
            run: log.run.clone(),
            at: Utc::now(),
            kind,
            undoes,
            scheduled,
        })?;
        Ok(log)
    }

    fn write(&mut self, ev: &Event) -> Result<()> {
        let mut f = open_private(&self.path, false)?;
        let mut line = serde_json::to_string(ev)?;
        line.push('\n');
        f.write_all(line.as_bytes())
            .with_context(|| format!("writing {}", self.path.display()))?;
        f.sync_data().ok();
        Ok(())
    }

    /// Log an action as pending; returns its sequence number for `finish`.
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &mut self,
        kind: ActionKind,
        message_id: &str,
        from: &str,
        subject: &str,
        src: &str,
        dest: &str,
        dest_friendly: &str,
        source: Source,
        confidence: f64,
    ) -> Result<u32> {
        self.seq += 1;
        let seq = self.seq;
        self.write(&Event::Action {
            run: self.run.clone(),
            seq,
            kind,
            message_id: message_id.into(),
            from: crate::ui::trim_to(from, 120),
            subject: crate::ui::trim_to(subject, 120),
            src: src.into(),
            dest: dest.into(),
            dest_friendly: dest_friendly.into(),
            source,
            confidence: (confidence * 1000.0).round() / 1000.0,
            status: Status::Pending,
        })?;
        Ok(seq)
    }

    pub fn finish(&mut self, seq: u32, status: Status, error: Option<String>) -> Result<()> {
        self.set_status(&self.run.clone(), seq, status, error)
    }

    /// Update an action of ANOTHER run (undo marks the sort run's actions as undone).
    pub fn set_status(
        &mut self,
        run: &str,
        seq: u32,
        status: Status,
        error: Option<String>,
    ) -> Result<()> {
        self.write(&Event::Status {
            run: run.into(),
            seq,
            status,
            error,
        })
    }

    pub fn end(&mut self, s: EndSummary) -> Result<()> {
        self.write(&Event::End {
            run: self.run.clone(),
            at: Utc::now(),
            looked_at: s.looked_at,
            moved: s.moved,
            labelled: s.labelled,
            stayed: s.stayed,
            failed: s.failed,
            note: s.note,
        })
    }
}

/// Read every run (oldest first). Broken lines are skipped, not fatal.
pub fn read_runs(path: &Path) -> Result<Vec<Run>> {
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut runs: Vec<Run> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for line in BufReader::new(f).lines() {
        let Ok(line) = line else { continue };
        let Ok(ev) = serde_json::from_str::<Event>(&line) else {
            continue;
        };
        match ev {
            Event::Run {
                run,
                at,
                kind,
                undoes,
                scheduled,
            } => {
                index.insert(run.clone(), runs.len());
                runs.push(Run {
                    id: run,
                    at,
                    kind,
                    undoes,
                    scheduled,
                    actions: Vec::new(),
                    end: None,
                });
            }
            Event::Action {
                run,
                seq,
                kind,
                message_id,
                from,
                subject,
                src,
                dest,
                dest_friendly,
                source,
                confidence,
                status,
            } => {
                if let Some(&i) = index.get(&run) {
                    runs[i].actions.push(Action {
                        seq,
                        kind,
                        message_id,
                        from,
                        subject,
                        src,
                        dest,
                        dest_friendly,
                        source,
                        confidence,
                        status,
                        error: None,
                    });
                }
            }
            Event::Status {
                run,
                seq,
                status,
                error,
            } => {
                if let Some(&i) = index.get(&run)
                    && let Some(a) = runs[i].actions.iter_mut().find(|a| a.seq == seq)
                {
                    a.status = status;
                    a.error = error;
                }
            }
            Event::End {
                run,
                looked_at,
                moved,
                labelled,
                stayed,
                failed,
                note,
                ..
            } => {
                if let Some(&i) = index.get(&run) {
                    runs[i].end = Some(EndSummary {
                        looked_at,
                        moved,
                        labelled,
                        stayed,
                        failed,
                        note,
                    });
                }
            }
        }
    }
    Ok(runs)
}

/// The newest sort run (or None).
pub fn last_sort(runs: &[Run]) -> Option<&Run> {
    runs.iter().rev().find(|r| r.kind == RunKind::Sort)
}

/// The newest sort run that still has something to put back.
pub fn last_undoable(runs: &[Run]) -> Option<&Run> {
    runs.iter()
        .rev()
        .filter(|r| r.kind == RunKind::Sort)
        .find(|r| !r.undoable().is_empty())
}

// ---- suggestions.json ----

/// A folder move only the local AI wanted, waiting for the user to say yes (saved by
/// runs that couldn't ask: scheduled runs, `--yes` without `--accept-ai`, no terminal).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub message_id: String,
    pub from: String,
    pub subject: String,
    /// Real folder name, e.g. "Folders/Recipes".
    pub folder: String,
    pub folder_friendly: String,
    pub reason: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Suggestions {
    pub items: Vec<Suggestion>,
}

impl Suggestions {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_private(path, &serde_json::to_vec_pretty(self)?)
    }

    /// Forget suggestions for emails that left the Inbox.
    pub fn keep_only(&mut self, inbox_ids: &HashSet<String>) {
        self.items.retain(|s| inbox_ids.contains(&s.message_id));
    }

    pub fn remove(&mut self, ids: &HashSet<String>) {
        self.items.retain(|s| !ids.contains(&s.message_id));
    }

    /// Add or replace (one suggestion per email). Returns true if it is new.
    pub fn put(&mut self, sg: Suggestion) -> bool {
        let new = !self.items.iter().any(|s| s.message_id == sg.message_id);
        self.items.retain(|s| s.message_id != sg.message_id);
        self.items.push(sg);
        new
    }
}

// ---- decided.json ----

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Decided {
    /// Message-IDs looked at and left in the Inbox (or put back by undo).
    pub ids: HashSet<String>,
}

/// Keep the file small: emails that left the Inbox no longer need remembering.
const DECIDED_MAX: usize = 20_000;

impl Decided {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_private(path, &serde_json::to_vec(self)?)
    }

    /// Forget IDs that are no longer in the Inbox (sorted by hand, deleted...).
    pub fn keep_only(&mut self, inbox_ids: &HashSet<String>) {
        self.ids.retain(|id| inbox_ids.contains(id));
        if self.ids.len() > DECIDED_MAX {
            self.ids.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    #[test]
    fn log_round_trip_and_undoable() {
        let dir = temp_dir("runs");
        let path = dir.join("runs.jsonl");
        let mut log = RunLog::start(&path, RunKind::Sort, None, false).unwrap();
        let a = log
            .begin(
                ActionKind::Move,
                "<a@x>",
                "a@x",
                "Hi",
                "INBOX",
                "Folders/W",
                "W",
                Source::Sender,
                1.0,
            )
            .unwrap();
        log.finish(a, Status::Done, None).unwrap();
        let b = log
            .begin(
                ActionKind::Label,
                "<b@x>",
                "b@x",
                "Yo",
                "INBOX",
                "Labels/L",
                "L",
                Source::Ai,
                1.0,
            )
            .unwrap();
        log.finish(b, Status::Failed, Some("boom".into())).unwrap();
        let c = log
            .begin(
                ActionKind::Move,
                "<c@x>",
                "c@x",
                "Crash",
                "INBOX",
                "Folders/W",
                "W",
                Source::Learner,
                0.9,
            )
            .unwrap();
        let _ = c; // never finished: simulates a crash
        log.end(EndSummary {
            looked_at: 3,
            moved: 1,
            labelled: 0,
            stayed: 0,
            failed: 1,
            note: None,
        })
        .unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"not json\n")
            .unwrap();

        let runs = read_runs(&path).unwrap();
        assert_eq!(runs.len(), 1);
        let r = &runs[0];
        assert_eq!(r.actions.len(), 3);
        assert_eq!(r.actions[1].error.as_deref(), Some("boom"));
        let und: Vec<u32> = r.undoable().iter().map(|a| a.seq).collect();
        assert_eq!(
            und,
            vec![1, 2, 3],
            "done, failed (the server may have done it anyway) and pending"
        );
        assert_eq!(last_undoable(&runs).unwrap().id, r.id);

        let mut undo = RunLog::start(&path, RunKind::Undo, Some(r.id.clone()), false).unwrap();
        undo.set_status(&r.id, 1, Status::Undone, None).unwrap();
        undo.set_status(&r.id, 2, Status::NotFound, None).unwrap();
        undo.set_status(&r.id, 3, Status::NotFound, None).unwrap();
        let runs = read_runs(&path).unwrap();
        assert!(last_undoable(&runs).is_none());
        assert!(runs[0].was_undone());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn suggestions_store() {
        let dir = temp_dir("sugg");
        let p = dir.join("suggestions.json");
        let mut s = Suggestions::load(&p);
        let sg = |id: &str| Suggestion {
            message_id: id.into(),
            from: "a@x".into(),
            subject: "Hi".into(),
            folder: "Folders/Recipes".into(),
            folder_friendly: "Recipes".into(),
            reason: "the local AI was sure".into(),
            at: Utc::now(),
        };
        assert!(s.put(sg("<a@x>")));
        assert!(!s.put(sg("<a@x>")), "one per email");
        assert!(s.put(sg("<b@x>")));
        s.save(&p).unwrap();
        let mut s = Suggestions::load(&p);
        assert_eq!(s.items.len(), 2);
        s.keep_only(&["<a@x>".to_string()].into_iter().collect());
        assert_eq!(s.items.len(), 1);
        s.remove(&["<a@x>".to_string()].into_iter().collect());
        assert!(s.items.is_empty());
    }

    #[test]
    fn decided_set() {
        let dir = temp_dir("decided");
        let p = dir.join("decided.json");
        let mut d = Decided::load(&p);
        d.ids.insert("<a@x>".into());
        d.ids.insert("<b@x>".into());
        d.save(&p).unwrap();
        let mut d = Decided::load(&p);
        assert_eq!(d.ids.len(), 2);
        d.keep_only(&["<a@x>".to_string()].into_iter().collect());
        assert_eq!(d.ids.len(), 1);
    }
}

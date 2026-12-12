//! What kind of mailbox a name is (Proton's IMAP layout through Bridge):
//! `INBOX`, `Folders/<name>` (can nest), `Labels/<name>`, and system mailboxes
//! (`Archive`, `Sent`, `Drafts`, `Trash`, `Spam`, `All Mail`, `Starred`, `Scheduled`).
//! Real names always come from the server's LIST, never from a hard-coded list.

use serde::{Deserialize, Serialize};

pub const FOLDERS_ROOT: &str = "Folders";
pub const LABELS_ROOT: &str = "Labels";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Inbox,
    /// A user folder under `Folders/`.
    Folder,
    /// A user label under `Labels/`.
    Label,
    Archive,
    /// `Folders` or `Labels` themselves (containers, not real mailboxes).
    Container,
    /// Sent, Drafts, Trash, Spam, All Mail, Starred, Scheduled or anything unknown.
    Other,
}

pub fn classify(name: &str, delim: char) -> Kind {
    if name.eq_ignore_ascii_case("INBOX") {
        return Kind::Inbox;
    }
    if name == FOLDERS_ROOT || name == LABELS_ROOT {
        return Kind::Container;
    }
    if let Some(rest) = strip_root(name, FOLDERS_ROOT, delim) {
        return if rest.is_empty() {
            Kind::Container
        } else {
            Kind::Folder
        };
    }
    if let Some(rest) = strip_root(name, LABELS_ROOT, delim) {
        return if rest.is_empty() {
            Kind::Container
        } else {
            Kind::Label
        };
    }
    if name == "Archive" {
        return Kind::Archive;
    }
    Kind::Other
}

fn strip_root<'a>(name: &'a str, root: &str, delim: char) -> Option<&'a str> {
    name.strip_prefix(root)?.strip_prefix(delim)
}

/// "Folders/Receipts" -> "Receipts", "Labels/Work_" -> "Work" (Bridge sometimes adds a
/// trailing underscore; seen 5 Nov 2026). Nested folders keep their path: "Bills/Power".
pub fn friendly_name(name: &str, delim: char) -> String {
    let rest = strip_root(name, FOLDERS_ROOT, delim)
        .or_else(|| strip_root(name, LABELS_ROOT, delim))
        .unwrap_or(name);
    let trimmed = rest.strip_suffix('_').unwrap_or(rest);
    if trimmed.is_empty() {
        rest.to_string()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxInfo {
    /// Real (decoded UTF-8) name as the server lists it.
    pub name: String,
    pub delim: char,
    pub kind: Kind,
    /// False for `\Noselect` entries (containers).
    pub selectable: bool,
}

/// A destination we may sort into: the real name plus the name people see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dest {
    pub real: String,
    pub friendly: String,
}

#[derive(Debug, Clone, Default)]
pub struct MailboxSet {
    pub all: Vec<MailboxInfo>,
}

impl MailboxSet {
    pub fn new(all: Vec<MailboxInfo>) -> Self {
        Self { all }
    }

    pub fn delim(&self) -> char {
        self.all.first().map(|m| m.delim).unwrap_or('/')
    }

    fn dests(&self, kind: Kind) -> Vec<Dest> {
        let boxes: Vec<&MailboxInfo> = self
            .all
            .iter()
            .filter(|m| m.kind == kind && m.selectable)
            .collect();
        let mut out: Vec<Dest> = boxes
            .iter()
            .map(|m| Dest {
                real: m.name.clone(),
                friendly: friendly_name(&m.name, m.delim),
            })
            .collect();
        // If stripping "_" made two names equal ("Work" and "Work_"), show both in full.
        for i in 0..out.len() {
            let dup = out
                .iter()
                .enumerate()
                .any(|(j, d)| j != i && d.friendly == out[i].friendly);
            if dup {
                let m = boxes[i];
                let full = strip_root(&m.name, FOLDERS_ROOT, m.delim)
                    .or_else(|| strip_root(&m.name, LABELS_ROOT, m.delim))
                    .unwrap_or(&m.name)
                    .to_string();
                out[i].friendly = full;
            }
        }
        out.sort_by_key(|a| a.friendly.to_lowercase());
        out
    }

    pub fn folders(&self) -> Vec<Dest> {
        self.dests(Kind::Folder)
    }

    pub fn labels(&self) -> Vec<Dest> {
        self.dests(Kind::Label)
    }

    pub fn archive(&self) -> Option<&MailboxInfo> {
        self.all
            .iter()
            .find(|m| m.kind == Kind::Archive && m.selectable)
    }

    pub fn inbox_name(&self) -> String {
        self.all
            .iter()
            .find(|m| m.kind == Kind::Inbox)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| "INBOX".into())
    }
}

/// Remove excluded names (matched on the friendly or the real name, ignoring case).
pub fn without_excluded(dests: Vec<Dest>, excluded: &[String]) -> Vec<Dest> {
    dests
        .into_iter()
        .filter(|d| {
            !excluded
                .iter()
                .any(|e| e.eq_ignore_ascii_case(&d.friendly) || e.eq_ignore_ascii_case(&d.real))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mb(name: &str) -> MailboxInfo {
        MailboxInfo {
            name: name.into(),
            delim: '/',
            kind: classify(name, '/'),
            selectable: !matches!(name, "Folders" | "Labels"),
        }
    }

    #[test]
    fn classification() {
        assert_eq!(classify("INBOX", '/'), Kind::Inbox);
        assert_eq!(classify("Inbox", '/'), Kind::Inbox);
        assert_eq!(classify("Folders/Receipts", '/'), Kind::Folder);
        assert_eq!(classify("Folders/Bills/Power", '/'), Kind::Folder);
        assert_eq!(classify("Labels/Work", '/'), Kind::Label);
        assert_eq!(classify("Folders", '/'), Kind::Container);
        assert_eq!(classify("Folders/", '/'), Kind::Container);
        assert_eq!(classify("Labels", '/'), Kind::Container);
        assert_eq!(classify("Archive", '/'), Kind::Archive);
        for other in [
            "Sent",
            "Drafts",
            "Trash",
            "Spam",
            "All Mail",
            "Starred",
            "Scheduled",
        ] {
            assert_eq!(classify(other, '/'), Kind::Other, "{other}");
        }
        // Look-alikes are not folders or labels.
        assert_eq!(classify("FoldersX/a", '/'), Kind::Other);
        assert_eq!(classify("folders/a", '/'), Kind::Other);
        assert_eq!(classify("Labels.Work", '/'), Kind::Other);
        assert_eq!(classify("Labels.Work", '.'), Kind::Label);
    }

    #[test]
    fn friendly_names() {
        assert_eq!(friendly_name("Folders/Receipts", '/'), "Receipts");
        assert_eq!(friendly_name("Labels/Work_", '/'), "Work");
        assert_eq!(friendly_name("Folders/Bills/Power", '/'), "Bills/Power");
        assert_eq!(friendly_name("Labels/_", '/'), "_");
        assert_eq!(friendly_name("INBOX", '/'), "INBOX");
    }

    #[test]
    fn destinations_and_duplicates() {
        let set = MailboxSet::new(vec![
            mb("INBOX"),
            mb("Folders"),
            mb("Folders/Work"),
            mb("Folders/Work_"),
            mb("Folders/Receipts"),
            mb("Labels"),
            mb("Labels/Family"),
            mb("Trash"),
            mb("Archive"),
        ]);
        let f = set.folders();
        let names: Vec<&str> = f.iter().map(|d| d.friendly.as_str()).collect();
        assert_eq!(names, vec!["Receipts", "Work", "Work_"]);
        assert_eq!(set.labels()[0].friendly, "Family");
        assert!(set.archive().is_some());
        let kept = without_excluded(f, &["receipts".into()]);
        assert_eq!(kept.len(), 2);
    }
}

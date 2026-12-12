//! The safety gate. Every IMAP call that changes where mail is, or could remove
//! anything, is checked here first (see `SafeMail` in `store.rs`, the only caller of the
//! raw commands). These are pure functions so the rules are unit-tested.
//!
//! The rules:
//! - Sorting only moves mail OUT OF the Inbox INTO a `Folders/...` mailbox.
//! - Undo only moves mail OUT OF a `Folders/...` mailbox back INTO the Inbox.
//! - Labels are only ever added by COPY INTO a `Labels/...` mailbox.
//! - `\Deleted` + `UID EXPUNGE` are only allowed INSIDE a `Labels/...` mailbox, where
//!   Bridge just removes the label (the email itself stays). Never anywhere else:
//!   not Inbox, Trash, Spam, Drafts, Sent, All Mail, Archive or any folder.

use super::mailbox::{Kind, classify};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovePurpose {
    Sort,
    Undo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "safety rule: {}", self.0)
    }
}
impl std::error::Error for Refused {}

/// Allowed before `UID STORE +FLAGS (\Deleted)` and `UID EXPUNGE`.
pub fn assert_label_mailbox(name: &str, delim: char) -> Result<(), Refused> {
    match classify(name, delim) {
        Kind::Label => Ok(()),
        _ => Err(Refused(format!(
            "won't remove or expunge anything in \"{name}\" (only label mailboxes are allowed)"
        ))),
    }
}

/// Allowed before `UID MOVE`.
pub fn assert_move_allowed(
    src: &str,
    dst: &str,
    delim: char,
    purpose: MovePurpose,
) -> Result<(), Refused> {
    let (s, d) = (classify(src, delim), classify(dst, delim));
    let ok = match purpose {
        MovePurpose::Sort => s == Kind::Inbox && d == Kind::Folder,
        MovePurpose::Undo => s == Kind::Folder && d == Kind::Inbox,
    };
    if ok {
        Ok(())
    } else {
        Err(Refused(format!(
            "won't move mail from \"{src}\" to \"{dst}\" ({purpose:?} only moves {})",
            match purpose {
                MovePurpose::Sort => "Inbox -> Folders/...",
                MovePurpose::Undo => "Folders/... -> Inbox",
            }
        )))
    }
}

/// Allowed before `UID COPY` (which adds a label in Proton).
pub fn assert_copy_allowed(src: &str, dst: &str, delim: char) -> Result<(), Refused> {
    let (s, d) = (classify(src, delim), classify(dst, delim));
    if d == Kind::Label && matches!(s, Kind::Inbox | Kind::Folder) {
        Ok(())
    } else {
        Err(Refused(format!(
            "won't copy mail from \"{src}\" to \"{dst}\" (only Inbox/folder -> Labels/...)"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYSTEM: [&str; 10] = [
        "INBOX",
        "Trash",
        "Spam",
        "Drafts",
        "Sent",
        "All Mail",
        "Archive",
        "Starred",
        "Scheduled",
        "Folders",
    ];

    #[test]
    fn expunge_only_inside_labels() {
        assert!(assert_label_mailbox("Labels/Work", '/').is_ok());
        assert!(assert_label_mailbox("Labels/Family_", '/').is_ok());
        for name in SYSTEM {
            assert!(
                assert_label_mailbox(name, '/').is_err(),
                "{name} must be refused"
            );
        }
        for name in [
            "Folders/Receipts",
            "Folders/Bills/Power",
            "Labels",
            "Labels/",
            "labels/Work",
            "LabelsX/Work",
            "Folders/Labels/Work",
            "Inbox",
        ] {
            assert!(
                assert_label_mailbox(name, '/').is_err(),
                "{name} must be refused"
            );
        }
    }

    #[test]
    fn sort_moves_only_inbox_to_folders() {
        let sort = MovePurpose::Sort;
        assert!(assert_move_allowed("INBOX", "Folders/Receipts", '/', sort).is_ok());
        assert!(assert_move_allowed("INBOX", "Folders/A/B", '/', sort).is_ok());
        for dst in SYSTEM.iter().chain(&["Labels/Work", "Folders/"]) {
            assert!(
                assert_move_allowed("INBOX", dst, '/', sort).is_err(),
                "-> {dst}"
            );
        }
        for src in [
            "Folders/A",
            "Archive",
            "Spam",
            "Trash",
            "Labels/Work",
            "All Mail",
        ] {
            assert!(
                assert_move_allowed(src, "Folders/Receipts", '/', sort).is_err(),
                "{src} ->"
            );
        }
    }

    #[test]
    fn undo_moves_only_folders_to_inbox() {
        let undo = MovePurpose::Undo;
        assert!(assert_move_allowed("Folders/Receipts", "INBOX", '/', undo).is_ok());
        for src in SYSTEM.iter().chain(&["Labels/Work"]) {
            assert!(
                assert_move_allowed(src, "INBOX", '/', undo).is_err(),
                "{src} ->"
            );
        }
        assert!(assert_move_allowed("Folders/A", "Folders/B", '/', undo).is_err());
        assert!(assert_move_allowed("Folders/A", "Trash", '/', undo).is_err());
    }

    #[test]
    fn copy_only_into_labels() {
        assert!(assert_copy_allowed("INBOX", "Labels/Work", '/').is_ok());
        assert!(assert_copy_allowed("Folders/A", "Labels/Work", '/').is_ok());
        for dst in SYSTEM.iter().chain(&["Folders/A"]) {
            assert!(assert_copy_allowed("INBOX", dst, '/').is_err(), "-> {dst}");
        }
        assert!(assert_copy_allowed("Trash", "Labels/Work", '/').is_err());
        assert!(assert_copy_allowed("Spam", "Labels/Work", '/').is_err());
    }
}

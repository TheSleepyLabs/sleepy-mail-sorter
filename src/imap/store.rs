//! `MailStore` = the raw IMAP operations we use. `SafeMail` wraps it and is the ONLY
//! code allowed to call the raw moving/copying/deleting methods: each of them goes
//! through a rule in `safety.rs` first. (A test in this file checks that no other source
//! file calls the raw methods.)

use super::mailbox::{MailboxInfo, MailboxSet};
use super::safety::{self, MovePurpose};
use anyhow::{Result, bail};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMail {
    pub uid: u32,
    /// Full header block.
    pub header: Vec<u8>,
    /// First part of the body (up to 8 KB).
    pub text: Vec<u8>,
}

pub trait MailStore {
    /// Upper-case capability names, e.g. "MOVE", "UIDPLUS".
    fn capabilities(&mut self) -> Result<Vec<String>>;
    fn list(&mut self) -> Result<Vec<MailboxInfo>>;
    /// Open read-only; returns the number of emails.
    fn examine(&mut self, mailbox: &str) -> Result<u32>;
    /// Open read-write; returns the number of emails.
    fn select(&mut self, mailbox: &str) -> Result<u32>;
    /// UIDVALIDITY of the mailbox opened last (None if the server didn't say). If it
    /// changes, every UID in that mailbox may now point at a different email.
    fn uid_validity(&self) -> Option<u32>;
    fn uid_search(&mut self, query: &str) -> Result<Vec<u32>>;
    /// Headers + first 8 KB of the body, with BODY.PEEK (never marks anything read).
    fn fetch(&mut self, uids: &[u32]) -> Result<Vec<FetchedMail>>;
    /// Just the Message-ID of each email (from the small ENVELOPE), to skip emails we
    /// already decided about without downloading them again.
    fn fetch_ids(&mut self, uids: &[u32]) -> Result<Vec<(u32, Option<String>)>>;
    fn raw_uid_move(&mut self, uids: &[u32], dest: &str) -> Result<()>;
    fn raw_uid_copy(&mut self, uids: &[u32], dest: &str) -> Result<()>;
    fn raw_uid_store_deleted(&mut self, uids: &[u32]) -> Result<()>;
    fn raw_uid_expunge(&mut self, uids: &[u32]) -> Result<()>;
    fn logout(&mut self);
}

/// "1,2,3,7" -> "1:3,7"
pub fn uid_set(uids: &[u32]) -> String {
    let mut v = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut parts = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}:{end}")
        });
        i += 1;
    }
    parts.join(",")
}

/// Message-IDs compare equal when the part between `<` and `>` is the same (servers may
/// add or drop the brackets or surrounding spaces in ENVELOPE).
pub fn same_message_id(a: &str, b: &str) -> bool {
    fn core(s: &str) -> &str {
        let s = s.trim();
        match (s.find('<'), s.rfind('>')) {
            (Some(i), Some(j)) if j > i => s[i + 1..j].trim(),
            _ => s,
        }
    }
    let (a, b) = (core(a), core(b));
    !a.is_empty() && a == b
}

/// An IMAP quoted string, or None if the value can't be sent safely as one.
pub fn imap_quote(s: &str) -> Option<String> {
    if s.is_empty() || !s.is_ascii() || s.chars().any(|c| c.is_ascii_control()) {
        return None;
    }
    Some(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

pub struct SafeMail<S: MailStore> {
    inner: S,
    caps: Vec<String>,
    delim: char,
    /// (mailbox, opened read-write)
    selected: Option<(String, bool)>,
}

impl<S: MailStore> SafeMail<S> {
    pub fn new(mut inner: S) -> Result<Self> {
        let caps = inner.capabilities()?;
        Ok(Self {
            inner,
            caps,
            delim: '/',
            selected: None,
        })
    }

    pub fn has_cap(&self, cap: &str) -> bool {
        self.caps.iter().any(|c| c.eq_ignore_ascii_case(cap))
    }

    pub fn list(&mut self) -> Result<MailboxSet> {
        let set = MailboxSet::new(self.inner.list()?);
        self.delim = set.delim();
        Ok(set)
    }

    pub fn examine(&mut self, mailbox: &str) -> Result<u32> {
        let n = self.inner.examine(mailbox)?;
        self.selected = Some((mailbox.to_string(), false));
        Ok(n)
    }

    pub fn select(&mut self, mailbox: &str) -> Result<u32> {
        let n = self.inner.select(mailbox)?;
        self.selected = Some((mailbox.to_string(), true));
        Ok(n)
    }

    pub fn uid_validity(&self) -> Option<u32> {
        self.inner.uid_validity()
    }

    pub fn search_all(&mut self) -> Result<Vec<u32>> {
        let mut v = self.inner.uid_search("ALL")?;
        v.sort_unstable();
        Ok(v)
    }

    /// UIDs of emails with exactly this Message-ID in the open mailbox (lowest first).
    /// IMAP's HEADER search matches substrings, so every hit is fetched again and only
    /// kept if its Message-ID is the same one.
    pub fn search_message_id(&mut self, message_id: &str) -> Result<Vec<u32>> {
        let Some(q) = imap_quote(message_id) else {
            return Ok(Vec::new());
        };
        let hits = self.inner.uid_search(&format!("HEADER Message-ID {q}"))?;
        if hits.is_empty() {
            return Ok(Vec::new());
        }
        let mut v: Vec<u32> = self
            .inner
            .fetch_ids(&hits)?
            .into_iter()
            .filter(|(uid, id)| {
                hits.contains(uid)
                    && id
                        .as_deref()
                        .is_some_and(|id| same_message_id(id, message_id))
            })
            .map(|(uid, _)| uid)
            .collect();
        v.sort_unstable();
        v.dedup();
        Ok(v)
    }

    pub fn fetch(&mut self, uids: &[u32]) -> Result<Vec<FetchedMail>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.inner.fetch(uids)
    }

    pub fn fetch_ids(&mut self, uids: &[u32]) -> Result<Vec<(u32, Option<String>)>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.inner.fetch_ids(uids)
    }

    fn open_rw(&self) -> Result<&str> {
        match &self.selected {
            Some((name, true)) => Ok(name),
            Some((name, false)) => bail!("internal: \"{name}\" is open read-only"),
            None => bail!("internal: no mailbox is open"),
        }
    }

    /// Sorting: move from the Inbox into a folder.
    pub fn move_to_folder(&mut self, uids: &[u32], folder: &str) -> Result<()> {
        self.checked_move(uids, folder, MovePurpose::Sort)
    }

    /// Undo: move from a folder back to the Inbox.
    pub fn move_back_to_inbox(&mut self, uids: &[u32], inbox: &str) -> Result<()> {
        self.checked_move(uids, inbox, MovePurpose::Undo)
    }

    fn checked_move(&mut self, uids: &[u32], dest: &str, purpose: MovePurpose) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let src = self.open_rw()?.to_string();
        safety::assert_move_allowed(&src, dest, self.delim, purpose)?;
        if !self.has_cap("MOVE") {
            bail!(
                "this mail server doesn't support MOVE, so I won't move anything \
                 (copying and deleting instead could lose mail if it went wrong)"
            );
        }
        self.inner.raw_uid_move(uids, dest)
    }

    /// Add a label: COPY into `Labels/...` (the email stays where it is).
    pub fn add_label(&mut self, uids: &[u32], label: &str) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let src = self.open_rw()?.to_string();
        safety::assert_copy_allowed(&src, label, self.delim)?;
        self.inner.raw_uid_copy(uids, label)
    }

    /// Remove a label: inside the open `Labels/...` mailbox only, mark and expunge just
    /// these UIDs. Bridge then removes the label; the email itself is not deleted.
    pub fn remove_label(&mut self, uids: &[u32]) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let src = self.open_rw()?.to_string();
        safety::assert_label_mailbox(&src, self.delim)?;
        if !self.has_cap("UIDPLUS") {
            bail!(
                "this mail server doesn't support UID EXPUNGE (UIDPLUS), so I can't remove \
                 a label safely; remove it by hand in Proton Mail"
            );
        }
        self.inner.raw_uid_store_deleted(uids)?;
        self.inner.raw_uid_expunge(uids)
    }

    pub fn logout(&mut self) {
        self.inner.logout();
    }

    #[cfg(test)]
    pub fn inner_mut(&mut self) -> &mut S {
        &mut self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeStore;

    #[test]
    fn uid_sets() {
        assert_eq!(uid_set(&[1, 2, 3, 7]), "1:3,7");
        assert_eq!(uid_set(&[9, 3, 4, 3]), "3:4,9");
        assert_eq!(uid_set(&[5]), "5");
    }

    #[test]
    fn message_id_comparison() {
        assert!(same_message_id("<a@x>", "<a@x>"));
        assert!(same_message_id(" <a@x> ", "a@x"));
        assert!(!same_message_id("<a@x>", "<a@x.y>"));
        assert!(!same_message_id("<xa@x>", "<a@x>"));
        assert!(!same_message_id("", ""));
        assert!(!same_message_id("<>", "<>"));
    }

    #[test]
    fn message_id_search_needs_an_exact_match() {
        let mut fake = FakeStore::proton_like();
        fake.add("Labels/Family", "<a@x.example.more>", "a@b.c", "One", "x");
        let want = fake.add("Labels/Family", "<a@x.example>", "a@b.c", "Two", "x");
        let mut m = SafeMail::new(fake).unwrap();
        m.list().unwrap();
        m.select("Labels/Family").unwrap();
        // The fake's HEADER search matches substrings, like a real IMAP server.
        assert_eq!(
            m.search_message_id("<a@x.example").unwrap(),
            Vec::<u32>::new()
        );
        assert_eq!(m.search_message_id("<a@x.example>").unwrap(), vec![want]);
    }

    #[test]
    fn quoting() {
        assert_eq!(imap_quote("<a@b>").unwrap(), "\"<a@b>\"");
        assert_eq!(imap_quote("a\"b\\").unwrap(), "\"a\\\"b\\\\\"");
        assert!(imap_quote("a\r\nb").is_none());
        assert!(imap_quote("").is_none());
        assert!(imap_quote("caf\u{e9}").is_none());
    }

    #[test]
    fn gate_blocks_wrong_moves_and_expunges() {
        let mut fake = FakeStore::proton_like();
        let uid = fake.add("INBOX", "<m1@x>", "a@b.c", "Hello", "body");
        let mut m = SafeMail::new(fake).unwrap();
        m.list().unwrap();

        // Read-only mailbox: nothing may change.
        m.examine("INBOX").unwrap();
        assert!(m.move_to_folder(&[uid], "Folders/Work").is_err());

        m.select("INBOX").unwrap();
        assert!(m.move_to_folder(&[uid], "Trash").is_err());
        assert!(m.move_to_folder(&[uid], "Labels/Family").is_err());
        assert!(m.remove_label(&[uid]).is_err(), "no expunge in INBOX");
        assert!(m.move_back_to_inbox(&[uid], "INBOX").is_err());

        for sys in [
            "Trash",
            "Spam",
            "Drafts",
            "Sent",
            "All Mail",
            "Archive",
            "Folders/Work",
        ] {
            m.select(sys).unwrap();
            assert!(m.remove_label(&[1]).is_err(), "no expunge in {sys}");
        }
        assert_eq!(m.inner_mut().total_messages(), 1, "nothing was lost");
    }

    #[test]
    fn refuses_to_move_without_move_capability() {
        let mut fake = FakeStore::proton_like();
        fake.caps.retain(|c| c != "MOVE");
        let uid = fake.add("INBOX", "<m1@x>", "a@b.c", "Hello", "body");
        let mut m = SafeMail::new(fake).unwrap();
        m.list().unwrap();
        m.select("INBOX").unwrap();
        let err = m.move_to_folder(&[uid], "Folders/Work").unwrap_err();
        assert!(err.to_string().contains("MOVE"));
        assert_eq!(m.inner_mut().count("INBOX"), 1);
    }

    #[test]
    fn label_add_and_remove_round_trip() {
        let mut fake = FakeStore::proton_like();
        let uid = fake.add("INBOX", "<m1@x>", "a@b.c", "Hello", "body");
        let mut m = SafeMail::new(fake).unwrap();
        m.list().unwrap();
        m.select("INBOX").unwrap();
        m.add_label(&[uid], "Labels/Family").unwrap();
        m.select("Labels/Family").unwrap();
        let found = m.search_message_id("<m1@x>").unwrap();
        assert_eq!(found.len(), 1);
        m.remove_label(&found).unwrap();
        assert_eq!(m.inner_mut().count("Labels/Family"), 0);
        assert_eq!(m.inner_mut().count("INBOX"), 1);
    }

    /// Only this file may call the raw changing methods (and the IMAP backend that
    /// implements them, plus the test fake).
    #[test]
    fn raw_methods_are_only_called_through_the_gate() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let allowed = ["store.rs", "conn.rs", "testutil.rs"];
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let name = p.file_name().unwrap().to_string_lossy().to_string();
                if allowed.contains(&name.as_str()) {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                for raw in [
                    "raw_uid_move",
                    "raw_uid_copy",
                    "raw_uid_store",
                    "raw_uid_expunge",
                ] {
                    assert!(!text.contains(raw), "{name} calls {raw} directly");
                }
                for imap_call in [".uid_mv(", ".uid_expunge(", ".uid_store(", ".expunge("] {
                    assert!(
                        !text.contains(imap_call),
                        "{name} calls {imap_call} directly"
                    );
                }
            }
        }
    }
}

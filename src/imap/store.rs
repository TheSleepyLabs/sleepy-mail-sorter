//! `MailStore` = the raw IMAP operations we use. `SafeMail` wraps it and is the ONLY
//! code allowed to call the raw moving/copying/deleting methods: each of them goes
//! through a rule in `safety.rs` first. (A test in this file checks that no other source
//! file calls the raw methods.)

use super::mailbox::{MailboxInfo, MailboxSet};
use super::safety::{self, MovePurpose};
use anyhow::{Result, bail};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMail {
    pub uid: u32,
    /// Full header block.
    pub header: Vec<u8>,
    /// First part of the body (up to 8 KB).
    pub text: Vec<u8>,
}

/// Which emails are in one mailbox, by Message-ID (see `message_id_key`), so many
/// emails can be looked up with one read instead of one slow header search each.
#[derive(Debug, Default, Clone)]
pub struct IdIndex {
    /// The mailbox's UIDVALIDITY when it was read.
    pub validity: Option<u32>,
    /// Emails with a UID from here on haven't been read yet.
    pub next_uid: u32,
    /// Message-ID key -> highest UID with it.
    pub ids: HashMap<String, u32>,
}

impl IdIndex {
    pub fn has(&self, message_id: &str) -> bool {
        self.uid(message_id).is_some()
    }
    pub fn uid(&self, message_id: &str) -> Option<u32> {
        let k = message_id_key(message_id);
        if k.is_empty() {
            return None;
        }
        self.ids.get(k).copied()
    }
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
    /// Just the Message-ID of each email (its raw header line), to skip emails we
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
/// add or drop the brackets or surrounding spaces).
pub fn same_message_id(a: &str, b: &str) -> bool {
    let (a, b) = (message_id_key(a), message_id_key(b));
    !a.is_empty() && a == b
}

/// The part of a Message-ID that `same_message_id` compares (between `<` and `>`,
/// trimmed), for use as a set key.
pub fn message_id_key(s: &str) -> &str {
    let s = s.trim();
    match (s.find('<'), s.rfind('>')) {
        (Some(i), Some(j)) if j > i => s[i + 1..j].trim(),
        _ => s,
    }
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

    /// Read the Message-IDs of every email in the open mailbox.
    pub fn index_ids(&mut self) -> Result<IdIndex> {
        let mut idx = IdIndex {
            validity: self.inner.uid_validity(),
            next_uid: 1,
            ids: HashMap::new(),
        };
        self.read_ids_from(&mut idx)?;
        Ok(idx)
    }

    /// Bring an index of the open mailbox up to date: only emails that arrived since it
    /// was read are fetched (new mail always gets a higher UID), unless the mailbox was
    /// renumbered, which means reading it all again. Emails that left the mailbox stay
    /// in the index: callers that act on a UID check its Message-ID again first.
    pub fn refresh_index(&mut self, idx: &mut IdIndex) -> Result<()> {
        if self.inner.uid_validity() != idx.validity {
            *idx = self.index_ids()?;
            return Ok(());
        }
        self.read_ids_from(idx)
    }

    fn read_ids_from(&mut self, idx: &mut IdIndex) -> Result<()> {
        let from = idx.next_uid.max(1);
        let mut uids = if from == 1 {
            self.inner.uid_search("ALL")?
        } else {
            self.inner.uid_search(&format!("UID {from}:*"))?
        };
        // "n:*" also returns the last email when n is past it.
        uids.retain(|&u| u >= from);
        uids.sort_unstable();
        uids.dedup();
        for chunk in uids.chunks(200) {
            for (uid, id) in self.fetch_ids(chunk)? {
                if chunk.binary_search(&uid).is_err() {
                    continue;
                }
                let Some(id) = id else { continue };
                let k = message_id_key(&id);
                if k.is_empty() {
                    continue;
                }
                let e = idx.ids.entry(k.to_string()).or_insert(uid);
                *e = (*e).max(uid);
            }
        }
        if let Some(&last) = uids.last() {
            idx.next_uid = idx.next_uid.max(last + 1);
        }
        Ok(())
    }

    pub fn fetch(&mut self, uids: &[u32]) -> Result<Vec<FetchedMail>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.inner.fetch(uids)
    }

    /// One entry per UID. A server may send an extra, unasked-for FETCH for an email (e.g.
    /// its flags changed because you read it on your phone) that has no Message-ID in it:
    /// that never hides the real one.
    pub fn fetch_ids(&mut self, uids: &[u32]) -> Result<Vec<(u32, Option<String>)>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_uid: std::collections::BTreeMap<u32, Option<String>> = Default::default();
        for (uid, id) in self.inner.fetch_ids(uids)? {
            let e = by_uid.entry(uid).or_default();
            if e.is_none() {
                *e = id;
            }
        }
        Ok(by_uid.into_iter().collect())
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
    fn id_index_needs_an_exact_match_and_keeps_the_newest_uid() {
        let mut fake = FakeStore::proton_like();
        fake.add("Labels/Family", "<a@x.example.more>", "a@b.c", "One", "x");
        let first = fake.add("Labels/Family", "<a@x.example>", "a@b.c", "Two", "x");
        let newest = fake.add("Labels/Family", "a@x.example", "a@b.c", "Three", "x");
        fake.add("Labels/Family", "<>", "a@b.c", "Empty", "x");
        let mut m = SafeMail::new(fake).unwrap();
        m.list().unwrap();
        m.examine("Labels/Family").unwrap();
        let idx = m.index_ids().unwrap();
        assert!(newest > first);
        assert_eq!(idx.uid("<a@x.example>"), Some(newest));
        assert_eq!(idx.uid(" a@x.example "), Some(newest));
        assert!(!idx.has("<a@x.example.mor>"));
        assert!(!idx.has("<x.example>"));
        assert!(!idx.has("<>"), "an empty Message-ID never matches");
    }

    #[test]
    fn id_index_refresh_reads_only_new_mail_unless_renumbered() {
        let mut fake = FakeStore::proton_like();
        fake.add("Labels/Family", "<a@x>", "a@b.c", "One", "x");
        let mut m = SafeMail::new(fake).unwrap();
        m.list().unwrap();
        m.examine("Labels/Family").unwrap();
        let mut idx = m.index_ids().unwrap();
        // Nothing new: "n:*" still answers with the last email; it isn't read twice.
        m.refresh_index(&mut idx).unwrap();
        assert_eq!(idx.ids.len(), 1);

        let b = m
            .inner_mut()
            .add("Labels/Family", "<b@x>", "a@b.c", "Two", "x");
        m.examine("Labels/Family").unwrap();
        m.refresh_index(&mut idx).unwrap();
        assert_eq!(idx.uid("<b@x>"), Some(b));
        assert_eq!(idx.next_uid, b + 1);

        // Renumbered (new UIDVALIDITY): read everything again, old UIDs are dropped.
        m.inner_mut().renumber("Labels/Family", true);
        m.examine("Labels/Family").unwrap();
        m.refresh_index(&mut idx).unwrap();
        let now: Vec<u32> = m.search_all().unwrap();
        assert_eq!(idx.ids.len(), 2);
        assert!(idx.ids.values().all(|u| now.contains(u)));
        assert_eq!(idx.validity, m.uid_validity());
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
        let found = m.index_ids().unwrap().uid("<m1@x>").unwrap();
        m.remove_label(&[found]).unwrap();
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

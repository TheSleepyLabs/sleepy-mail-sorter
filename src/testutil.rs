//! Test helpers: temporary folders and `FakeStore`, an in-memory mail server that acts
//! like Proton Bridge's IMAP (Folders/ and Labels/, MOVE, UIDPLUS).

use crate::imap::mailbox::{MailboxInfo, classify};
use crate::imap::store::{FetchedMail, MailStore};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A fresh empty folder under the system temp dir, unique per call.
pub fn temp_dir(name: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "sleepy-mail-sorter-test-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Debug, Clone)]
pub struct FakeMsg {
    pub uid: u32,
    pub message_id: Option<String>,
    pub header: Vec<u8>,
    pub text: Vec<u8>,
    pub deleted: bool,
}

#[derive(Debug, Default)]
pub struct FakeStore {
    pub caps: Vec<String>,
    pub boxes: BTreeMap<String, Vec<FakeMsg>>,
    next_uid: BTreeMap<String, u32>,
    selected: Option<String>,
    /// Every changing command, for tests that check what happened.
    pub ops: Vec<String>,
    /// Make the next N move commands fail (to test partial failures).
    pub fail_moves: u32,
    /// UIDVALIDITY per mailbox (1 unless a test renumbers a mailbox).
    validity: BTreeMap<String, u32>,
    /// Make the next N label copies "time out": the server does the copy, but we report
    /// an error (like a lost connection after the command was carried out).
    pub fail_copies_after_doing: u32,
    /// Answer every Message-ID fetch with an extra flags-only FETCH (no Message-ID) for
    /// each email, before and after the real one, like a server reporting a flag change.
    pub noisy_fetches: bool,
}

impl FakeStore {
    pub fn proton_like() -> Self {
        let mut s = Self {
            caps: ["IMAP4rev1", "IDLE", "MOVE", "UIDPLUS", "UNSELECT"]
                .iter()
                .map(|c| c.to_string())
                .collect(),
            ..Default::default()
        };
        for b in [
            "INBOX",
            "Folders",
            "Folders/Work",
            "Folders/Bills",
            "Folders/Gaming",
            "Folders/Recipes",
            "Labels",
            "Labels/Family",
            "Labels/Receipts",
            "Archive",
            "Sent",
            "Drafts",
            "Trash",
            "Spam",
            "All Mail",
            "Starred",
        ] {
            s.boxes.insert(b.into(), Vec::new());
        }
        s
    }

    pub fn add(
        &mut self,
        mailbox: &str,
        msgid: &str,
        from: &str,
        subject: &str,
        body: &str,
    ) -> u32 {
        let id_line = if msgid.is_empty() {
            String::new()
        } else {
            format!("Message-ID: {msgid}\r\n")
        };
        let header = format!(
            "From: {from}\r\nTo: me@proton.me\r\nSubject: {subject}\r\n{id_line}\
             Content-Type: text/plain; charset=utf-8\r\n\r\n"
        );
        self.add_raw(mailbox, header.into_bytes(), body.as_bytes().to_vec())
    }

    pub fn add_raw(&mut self, mailbox: &str, header: Vec<u8>, text: Vec<u8>) -> u32 {
        let uid = self.alloc_uid(mailbox);
        let message_id = crate::mail::raw_header(&header, "Message-ID");
        self.boxes.entry(mailbox.into()).or_default().push(FakeMsg {
            uid,
            message_id,
            header,
            text,
            deleted: false,
        });
        uid
    }

    fn alloc_uid(&mut self, mailbox: &str) -> u32 {
        let n = self.next_uid.entry(mailbox.into()).or_insert(1);
        let uid = *n;
        *n += 1;
        uid
    }

    /// Like a server resync: every email in the mailbox gets a new UID. With
    /// `new_validity` the mailbox's UIDVALIDITY changes too (as the IMAP rules require);
    /// without it this imitates a broken server that reuses UIDs silently. The emails
    /// come back in reverse order, so old UIDs now point at different emails.
    pub fn renumber(&mut self, mailbox: &str, new_validity: bool) {
        let mut msgs = self.boxes.remove(mailbox).unwrap_or_default();
        msgs.reverse();
        self.next_uid.insert(mailbox.into(), 1);
        for m in &mut msgs {
            m.uid = self.alloc_uid(mailbox);
        }
        self.boxes.insert(mailbox.into(), msgs);
        if new_validity {
            *self.validity.entry(mailbox.into()).or_insert(1) += 1;
        }
    }

    pub fn count(&self, mailbox: &str) -> usize {
        self.boxes.get(mailbox).map(|v| v.len()).unwrap_or(0)
    }

    /// Emails in every mailbox except labels (labels are copies).
    pub fn total_messages(&self) -> usize {
        self.boxes
            .iter()
            .filter(|(n, _)| !n.starts_with("Labels/"))
            .map(|(_, v)| v.len())
            .sum()
    }

    /// Message-IDs in one mailbox, sorted.
    pub fn ids(&self, mailbox: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .boxes
            .get(mailbox)
            .map(|b| b.iter().filter_map(|m| m.message_id.clone()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Where a Message-ID is (non-label mailboxes) and which labels it has.
    pub fn where_is(&self, msgid: &str) -> (Vec<String>, Vec<String>) {
        let mut places = Vec::new();
        let mut labels = Vec::new();
        for (name, msgs) in &self.boxes {
            if msgs.iter().any(|m| m.message_id.as_deref() == Some(msgid)) {
                if name.starts_with("Labels/") {
                    labels.push(name.clone());
                } else {
                    places.push(name.clone());
                }
            }
        }
        (places, labels)
    }

    fn sel(&self) -> Result<String> {
        match &self.selected {
            Some(s) => Ok(s.clone()),
            None => bail!("no mailbox selected"),
        }
    }

    fn take(&mut self, uids: &[u32]) -> Result<Vec<FakeMsg>> {
        let src = self.sel()?;
        let msgs = self.boxes.get_mut(&src).unwrap();
        let (taken, kept): (Vec<FakeMsg>, Vec<FakeMsg>) =
            msgs.drain(..).partition(|m| uids.contains(&m.uid));
        *msgs = kept;
        Ok(taken)
    }

    fn copies(&self, uids: &[u32]) -> Result<Vec<FakeMsg>> {
        let src = self.sel()?;
        Ok(self.boxes[&src]
            .iter()
            .filter(|m| uids.contains(&m.uid))
            .cloned()
            .collect())
    }

    fn put(&mut self, dest: &str, msgs: Vec<FakeMsg>) -> Result<()> {
        if !self.boxes.contains_key(dest) {
            bail!("NO [TRYCREATE] no such mailbox {dest}");
        }
        for mut m in msgs {
            m.uid = self.alloc_uid(dest);
            m.deleted = false;
            self.boxes.get_mut(dest).unwrap().push(m);
        }
        Ok(())
    }
}

/// A UID set like "1:3,7" or "5:*" ("*" = the highest UID in the mailbox).
fn parse_uid_set(s: &str, max: Option<u32>) -> Vec<u32> {
    let num = |t: &str| -> Option<u32> {
        if t == "*" {
            max
        } else {
            Some(t.parse().unwrap())
        }
    };
    let mut out = Vec::new();
    for part in s.split(',') {
        match part.split_once(':') {
            Some((a, b)) => {
                if let (Some(a), Some(b)) = (num(a), num(b)) {
                    out.extend(a.min(b)..=a.max(b));
                }
            }
            None => out.extend(num(part)),
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let inner = s.trim().trim_start_matches('"').trim_end_matches('"');
    inner.replace("\\\"", "\"").replace("\\\\", "\\")
}

impl MailStore for FakeStore {
    fn capabilities(&mut self) -> Result<Vec<String>> {
        Ok(self.caps.iter().map(|c| c.to_uppercase()).collect())
    }

    fn list(&mut self) -> Result<Vec<MailboxInfo>> {
        Ok(self
            .boxes
            .keys()
            .map(|n| MailboxInfo {
                name: n.clone(),
                delim: '/',
                kind: classify(n, '/'),
                selectable: n != "Folders" && n != "Labels",
            })
            .collect())
    }

    fn examine(&mut self, mailbox: &str) -> Result<u32> {
        self.select(mailbox)
    }

    fn select(&mut self, mailbox: &str) -> Result<u32> {
        match self.boxes.get(mailbox) {
            Some(v) => {
                let n = v.len() as u32;
                self.selected = Some(mailbox.into());
                Ok(n)
            }
            None => bail!("NO mailbox {mailbox} doesn't exist"),
        }
    }

    fn uid_validity(&self) -> Option<u32> {
        let sel = self.selected.as_ref()?;
        Some(self.validity.get(sel).copied().unwrap_or(1))
    }

    fn uid_search(&mut self, query: &str) -> Result<Vec<u32>> {
        let src = self.sel()?;
        let msgs = &self.boxes[&src];
        if query == "ALL" {
            return Ok(msgs.iter().map(|m| m.uid).collect());
        }
        if let Some(q) = query.strip_prefix("HEADER Message-ID ") {
            // Real IMAP servers match a substring of the header, not the whole value.
            let want = unquote(q);
            return Ok(msgs
                .iter()
                .filter(|m| m.message_id.as_deref().is_some_and(|id| id.contains(&want)))
                .map(|m| m.uid)
                .collect());
        }
        if let Some(set) = query.strip_prefix("UID ") {
            let set = parse_uid_set(set, msgs.iter().map(|m| m.uid).max());
            return Ok(msgs
                .iter()
                .filter(|m| set.contains(&m.uid))
                .map(|m| m.uid)
                .collect());
        }
        bail!("fake: unsupported search {query}")
    }

    fn fetch(&mut self, uids: &[u32]) -> Result<Vec<FetchedMail>> {
        Ok(self
            .copies(uids)?
            .into_iter()
            .map(|m| FetchedMail {
                uid: m.uid,
                header: m.header,
                text: m.text.into_iter().take(8192).collect(),
            })
            .collect())
    }

    fn fetch_ids(&mut self, uids: &[u32]) -> Result<Vec<(u32, Option<String>)>> {
        let noisy = self.noisy_fetches;
        Ok(self
            .copies(uids)?
            .into_iter()
            .flat_map(|m| {
                let real = (m.uid, m.message_id);
                if noisy {
                    vec![(real.0, None), real.clone(), (real.0, None)]
                } else {
                    vec![real]
                }
            })
            .collect())
    }

    fn raw_uid_move(&mut self, uids: &[u32], dest: &str) -> Result<()> {
        self.ops
            .push(format!("MOVE {:?} {} -> {dest}", uids, self.sel()?));
        if self.fail_moves > 0 {
            self.fail_moves -= 1;
            bail!("fake: move failed");
        }
        if !self.boxes.contains_key(dest) {
            bail!("NO [TRYCREATE] no such mailbox {dest}");
        }
        let taken = self.take(uids)?;
        self.put(dest, taken)
    }

    fn raw_uid_copy(&mut self, uids: &[u32], dest: &str) -> Result<()> {
        self.ops
            .push(format!("COPY {:?} {} -> {dest}", uids, self.sel()?));
        let c = self.copies(uids)?;
        self.put(dest, c)?;
        if self.fail_copies_after_doing > 0 {
            self.fail_copies_after_doing -= 1;
            bail!("fake: connection lost after the copy");
        }
        Ok(())
    }

    fn raw_uid_store_deleted(&mut self, uids: &[u32]) -> Result<()> {
        let src = self.sel()?;
        self.ops
            .push(format!("STORE \\Deleted {:?} in {src}", uids));
        for m in self.boxes.get_mut(&src).unwrap() {
            if uids.contains(&m.uid) {
                m.deleted = true;
            }
        }
        Ok(())
    }

    fn raw_uid_expunge(&mut self, uids: &[u32]) -> Result<()> {
        let src = self.sel()?;
        self.ops.push(format!("UID EXPUNGE {:?} in {src}", uids));
        self.boxes
            .get_mut(&src)
            .unwrap()
            .retain(|m| !(m.deleted && uids.contains(&m.uid)));
        Ok(())
    }

    fn logout(&mut self) {
        self.selected = None;
    }
}

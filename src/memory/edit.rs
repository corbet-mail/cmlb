// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing the stand-in, and what a test sets up in it: a mail that comes in, the bytes of a mail,
//! the other mailboxes, a history that is lost.

use super::{DELETED, Memory};
use crate::edit::{place, with_role};
use crate::*;
use cml::convention::id::Id;
use cml::convention::page::Open;
use cml::noun::Owner;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const NO_ORIGINAL: &str = "the stand-in was not given the bytes of this mail";

impl Memory {
    /// Names the account, as a server's account has a name: the ids of what is handed to it are
    /// made of it, and a mail is not handed to its own mailbox.
    pub fn named(mut self, account: &str) -> Memory {
        self.name = account.to_owned();
        self
    }

    /// A mail comes in, with its bytes. One with the same handle is replaced.
    pub fn arrive(&mut self, stored: Stored, original: Vec<u8>) {
        self.originals.insert(stored.handle.clone(), original);
        self.log.push(stored.handle.clone());
        self.mail.retain(|s| s.handle != stored.handle);
        self.mail.push(stored);
        self.index();
    }

    /// The bytes of a mail that is there already.
    pub fn set_original(&mut self, handle: &str, bytes: Vec<u8>) {
        self.originals.insert(handle.to_owned(), bytes);
    }

    /// Another mailbox of the same sign-in, for [`MailEdit::hand_to`].
    pub fn add_mailbox(&mut self, name: &str, mailbox: Memory) {
        self.others.insert(name.to_owned(), mailbox.named(name));
    }

    pub fn mailbox(&mut self, name: &str) -> Option<&mut Memory> {
        self.others.get_mut(name)
    }

    /// As a server does after a long time: no state given out before is known any more.
    pub fn forget_changes(&mut self) {
        self.era += 1;
        self.log.clear();
    }

    /// What every change moves on.
    pub(super) fn state(&self) -> String {
        format!("{}.{}", self.era, self.log.len())
    }

    /// How many folders, mails and other mailboxes there are.
    pub(crate) fn counts(&self) -> (usize, usize, usize) {
        (self.folders.len(), self.mail.len(), self.others.len())
    }

    /// The place of the mail with this handle; a stable id is not one.
    fn at(&self, handle: &str) -> Result<usize> {
        self.by_key
            .get(handle)
            .copied()
            .filter(|&n| self.mail[n].handle == handle)
            .ok_or_else(Error::no_message)
    }

    /// Writes the folders of one mail, and notes it if that changes them.
    fn put(&mut self, n: usize, folders: BTreeSet<cml::id::FolderId>) -> Outcome {
        let mail = &mut self.mail[n];
        if mail.message.folders == folders {
            return Outcome::Unchanged;
        }
        mail.message.folders = folders;
        self.log.push(mail.handle.clone());
        Outcome::Changed
    }

    /// Makes the folder at `path` below the `depth` levels that `found` serves.
    fn make(&mut self, found: Option<usize>, depth: usize, path: &[String]) -> usize {
        let mut names = found.map_or_else(Vec::new, |n| self.folders[n].path.clone());
        let account = match self.name.is_empty() {
            true => "stand-in",
            false => &self.name,
        }
        .to_owned();
        let owner = self
            .folders
            .first()
            .map(|f| f.owner)
            .unwrap_or_else(|| mailbox_of(&account));
        let mut last = found.unwrap_or_default();
        for name in &path[depth..] {
            names.push(name.clone());
            let id = stable_id("folder", &account, &names.join("\0"));
            self.folders.push(Folder {
                id: Id::from(id),
                owner,
                role: None,
                path: names.clone(),
            });
            last = self.folders.len() - 1;
        }
        last
    }

    /// Whether the mail lies in the trash or junk, whatever else it lies in.
    fn thrown_away(&self, s: &Stored) -> bool {
        let gone = discarded(self.folders.iter());
        s.message.folders.iter().any(|f| gone.contains(f))
    }

    /// Refuses to change where a mail lies that lies in the trash or junk.
    fn still_kept(&self, n: usize) -> Result<()> {
        match self.thrown_away(&self.mail[n]) {
            true => Err(Error::discarded()),
            false => Ok(()),
        }
    }

    /// Whether this mail is one that stays: in folders that are all known and none of them emptied
    /// by the server, and not marked for deletion.
    fn lasts(&self, s: &Stored) -> bool {
        !s.message.folders.is_empty()
            && s.message.folders.iter().all(|id| self.knows(*id))
            && !self.thrown_away(s)
            && !s.message.flags.contains(&deleted())
    }

    fn knows(&self, folder: cml::id::FolderId) -> bool {
        self.folders.iter().any(|f| f.id == folder)
    }

    /// A mail that lasts and has exactly these bytes, received in the same second: as the adapter
    /// over a server looks for a copy.
    fn copy_of(&self, mail: &Stored, bytes: &[u8]) -> Option<String> {
        let second = |s: &Stored| s.message.received_at.unix_ms().div_euclid(1000);
        self.mail
            .iter()
            .find(|s| {
                second(s) == second(mail)
                    && s.message.size == mail.message.size
                    && self.originals.get(&s.handle).is_some_and(|o| o == bytes)
                    && self.lasts(s)
            })
            .map(|s| s.handle.clone())
    }

    /// Writes a copy of a mail of another account into this one, with ids of this one.
    fn take(&mut self, mail: &Stored, bytes: Vec<u8>, path: &[String]) -> Result<String> {
        let mut copy = mail.clone();
        let mut next = 0;
        while self.by_key.contains_key(&copy.handle) {
            next += 1;
            copy.handle = format!("{}-{next}", mail.handle);
        }
        let handle = copy.handle.clone();
        let account = self.name.as_str();
        let m = &mut copy.message;
        let id = message_id(
            account,
            m.message_id.as_deref(),
            m.received_at,
            m.size,
            &m.subject,
        );
        m.id = Id::from(id);
        m.owner = mailbox_of(account);
        m.thread = Id::from(stable_id("thread", account, &copy.thread));
        for (n, attachment) in m.attachments.iter_mut().enumerate() {
            attachment.id = Id::from(stable_id("attachment", account, &format!("{id}\0{n}")));
        }
        m.flags.remove(&deleted());
        m.folders.clear();
        self.arrive(copy, bytes);
        self.file_at(&handle, path)?;
        Ok(handle)
    }

    /// Puts a mail into the folder at `path` too, making what is missing.
    fn file_at(&mut self, handle: &str, path: &[String]) -> Result<Filed> {
        let n = self.at(handle)?;
        let spot = place(&self.folders, path)?;
        let made = path.len() - spot.depth;
        let folder = match made {
            0 => spot.found.expect("a path has a level, and it was found"),
            _ => self.make(spot.found, spot.depth, path),
        };
        let mut folders = self.mail[n].message.folders.clone();
        let added = folders.insert(self.folders[folder].id);
        self.put(n, folders);
        Ok(Filed {
            path: self.folders[folder].path.clone(),
            made,
            added,
        })
    }

    /// Sets or takes away one mark; a change only if it was not so already.
    fn mark(&mut self, handle: &str, mark: Flag, wanted: bool) -> Result<Outcome> {
        let n = self.at(handle)?;
        let mail = &mut self.mail[n];
        let changed = match wanted {
            true => mail.message.flags.insert(mark.into()),
            false => mail.message.flags.remove(&mark.into()),
        };
        if !changed {
            return Ok(Outcome::Unchanged);
        }
        self.log.push(mail.handle.clone());
        Ok(Outcome::Changed)
    }
}

fn mailbox_of(account: &str) -> Owner {
    Owner::Mailbox(Id::from(stable_id("mailbox", account, "")))
}

/// `$deleted`, which a mail program sets on what it is about to remove.
fn deleted() -> Open<Flag> {
    Open::Unknown(DELETED.into())
}

impl MailEdit for Memory {
    fn arrivals(&mut self, since: Option<&str>) -> Result<Arrivals> {
        let state = self.state();
        let Some(since) = since else {
            return Ok(Arrivals {
                handles: Vec::new(),
                state,
            });
        };
        let from = since
            .split_once('.')
            .filter(|(era, _)| era.parse() == Ok(self.era))
            .and_then(|(_, n)| n.parse::<usize>().ok())
            .filter(|n| *n <= self.log.len())
            .ok_or_else(|| Error::new(ErrorKind::UnknownState, "the state is not known"))?;
        let handles: BTreeSet<&String> = self.log[from..].iter().collect();
        Ok(Arrivals {
            handles: handles.into_iter().cloned().collect(),
            state,
        })
    }

    fn rescan(&mut self) -> Result<Arrivals> {
        Ok(Arrivals {
            handles: self.mail.iter().map(|s| s.handle.clone()).collect(),
            state: self.state(),
        })
    }

    fn original(&mut self, handle: &str) -> Result<Original> {
        self.at(handle)?;
        let bytes = self
            .originals
            .get(handle)
            .cloned()
            .ok_or_else(|| Error::from(NO_ORIGINAL))?;
        let sha256 = Sha256::digest(&bytes).into();
        Ok(Original { bytes, sha256 })
    }

    fn file(&mut self, handle: &str, path: &[String]) -> Result<Filed> {
        let n = self.at(handle)?;
        self.still_kept(n)?;
        self.file_at(handle, path)
    }

    fn in_inbox(&mut self, handle: &str, inside: bool) -> Result<Outcome> {
        let n = self.at(handle)?;
        self.still_kept(n)?;
        let inbox = self.folders[with_role(&self.folders, FolderRole::Inbox)?].id;
        let mut folders = self.mail[n].message.folders.clone();
        if inside {
            folders.insert(inbox);
        } else if folders.contains(&inbox) {
            if !folders.iter().any(|f| *f != inbox && self.knows(*f)) {
                return Err(Error::not_allowed(
                    "the mail lies in no other folder that keeps it, so it stays in the inbox",
                ));
            }
            folders.remove(&inbox);
        }
        Ok(self.put(n, folders))
    }

    fn seen(&mut self, handle: &str, seen: bool) -> Result<Outcome> {
        self.mark(handle, Flag::Seen, seen)
    }

    fn notify(&mut self, handle: &str, wanted: bool) -> Result<Outcome> {
        self.mark(handle, Flag::Notify, wanted)
    }

    fn hand_to(&mut self, handle: &str, other: &str, path: &[String]) -> Result<Handed> {
        let n = self.at(handle)?;
        if other == self.name {
            return Err(Error::not_allowed(
                "a mail is not handed to its own mailbox",
            ));
        }
        let original = self.original(handle)?;
        let trash = self.folders[with_role(&self.folders, FolderRole::Trash)?].id;
        let mail = self.mail[n].clone();
        let there = self
            .others
            .get_mut(other)
            .ok_or_else(|| Error::from("this sign-in has no such mailbox"))?;
        place(&there.folders, path)?;
        let held = there.copy_of(&mail, &original.bytes);
        let copied = held.is_none();
        let handed = match held {
            Some(held) => {
                there.file_at(&held, path)?;
                held
            }
            None => there.take(&mail, original.bytes, path)?,
        };
        let trashed = self.put(n, BTreeSet::from([trash])) == Outcome::Changed;
        Ok(Handed {
            handle: handed,
            copied,
            trashed,
        })
    }
}

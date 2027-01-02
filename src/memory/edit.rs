// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing the stand-in, and what a test sets up in it: a mail that comes in, the bytes of a mail,
//! the other mailboxes, a history that is lost.

use super::{Memory, notify_mark};
use crate::edit::{place, with_role};
use crate::*;
use cml::convention::id::Id;
use cml::convention::page::Open;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const NO_ORIGINAL: &str = "the stand-in was not given the bytes of this mail";

impl Memory {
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
        self.others.insert(name.to_owned(), mailbox);
    }

    pub fn mailbox(&mut self, name: &str) -> Option<&mut Memory> {
        self.others.get_mut(name)
    }

    /// As a server does after a long time: no state given out before is known any more.
    pub fn forget_changes(&mut self) {
        self.era += 1;
        self.log.clear();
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
        let owner = self
            .folders
            .first()
            .map(|f| f.owner)
            .or_else(|| self.mail.first().map(|s| s.message.owner))
            .unwrap_or_else(|| {
                cml::noun::Owner::Mailbox(Id::from(stable_id("mailbox", "stand-in", "")))
            });
        let mut last = found.unwrap_or_default();
        for name in &path[depth..] {
            names.push(name.clone());
            let id = stable_id("folder", &format!("{owner:?}"), &names.join("\0"));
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

    /// Whether every folder of the mail is the trash or junk.
    fn gone(&self, s: &Stored) -> bool {
        let gone = discarded(self.folders.iter());
        s.message.folders.iter().all(|f| gone.contains(f))
    }
}

impl Memory {
    /// Sets or takes away one mark; a change only if it was not so already.
    fn mark(&mut self, handle: &str, mark: Open<Flag>, wanted: bool) -> Result<Outcome> {
        let n = self.at(handle)?;
        let mail = &mut self.mail[n];
        let changed = match wanted {
            true => mail.message.flags.insert(mark),
            false => mail.message.flags.remove(&mark),
        };
        if !changed {
            return Ok(Outcome::Unchanged);
        }
        self.log.push(mail.handle.clone());
        Ok(Outcome::Changed)
    }
}

impl MailEdit for Memory {
    fn arrivals(&mut self, since: Option<&str>) -> Result<Arrivals> {
        let state = format!("{}.{}", self.era, self.log.len());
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
        let handles: BTreeSet<&String> = self.log[from..]
            .iter()
            .filter(|h| self.by_key.contains_key(*h))
            .collect();
        Ok(Arrivals {
            handles: handles.into_iter().cloned().collect(),
            state,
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

    fn in_inbox(&mut self, handle: &str, inside: bool) -> Result<Outcome> {
        let n = self.at(handle)?;
        let inbox = self.folders[with_role(&self.folders, FolderRole::Inbox)?].id;
        let gone = discarded(self.folders.iter());
        let mut folders = self.mail[n].message.folders.clone();
        if inside {
            folders.retain(|f| !gone.contains(f));
            folders.insert(inbox);
        } else if folders.contains(&inbox) {
            if !folders.iter().any(|f| *f != inbox && !gone.contains(f)) {
                return Err(Error::not_allowed(
                    "the mail lies in no other folder that keeps it, so it stays in the inbox",
                ));
            }
            folders.remove(&inbox);
        }
        Ok(self.put(n, folders))
    }

    fn seen(&mut self, handle: &str, seen: bool) -> Result<Outcome> {
        self.mark(handle, Flag::Seen.into(), seen)
    }

    fn notify(&mut self, handle: &str, wanted: bool) -> Result<Outcome> {
        self.mark(handle, notify_mark(), wanted)
    }

    fn hand_to(&mut self, handle: &str, other: &str, path: &[String]) -> Result<Handed> {
        let n = self.at(handle)?;
        let original = self.original(handle)?;
        let trash = self.folders[with_role(&self.folders, FolderRole::Trash)?].id;
        let mail = self.mail[n].clone();
        let binned = mail.message.folders.iter().all(|f| *f == trash);
        let there = self
            .others
            .get_mut(other)
            .ok_or_else(|| Error::from("this sign-in has no such mailbox"))?;
        place(&there.folders, path)?;
        let held = there
            .mail
            .iter()
            .find(|s| {
                there.originals.get(&s.handle) == Some(&original.bytes)
                    && (binned || !there.gone(s))
            })
            .map(|s| s.handle.clone());
        let copied = held.is_none();
        let handed = match held {
            Some(held) => {
                if !binned {
                    there.file(&held, path)?;
                }
                held
            }
            None => {
                let mut copy = mail.clone();
                let mut next = 0;
                while there.by_key.contains_key(&copy.handle) {
                    next += 1;
                    copy.handle = format!("{}-{next}", mail.handle);
                }
                let new = copy.handle.clone();
                if let Some(owner) = there.folders.first().map(|f| f.owner) {
                    copy.message.owner = owner;
                }
                copy.message.folders.clear();
                there.arrive(copy, original.bytes.clone());
                there.file(&new, path)?;
                new
            }
        };
        if there.original(&handed)?.sha256 != original.sha256 {
            return Err(Error::from(
                "the copy is not the same as the original, which stays as it is",
            ));
        }
        let trashed = !binned && self.put(n, BTreeSet::from([trash])) == Outcome::Changed;
        Ok(Handed {
            handle: handed,
            copied,
            trashed,
        })
    }
}

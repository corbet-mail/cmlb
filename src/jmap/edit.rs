// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing a mailbox over JMAP. Nothing here destroys anything: folders are made, and a mail's
//! folders and marks are patched, one by one.
//!
//! Every write names the state it was decided on (`ifInState`, RFC 8620 section 5.3), so one decided
//! on what no longer holds is not made: it is decided again. And a write whose answer got lost is
//! looked up once; if it does not show, that is said ([`ErrorKind::Unclear`]) rather than a failure
//! that would read as "nothing happened".

use super::{Jmap, USING, failed};
use crate::edit::{place, with_role};
use crate::memory::discarded;
use crate::*;
use cml::convention::id::Id;
use cmll::{AccountId, Call, Set, Value, mail};
use serde_json::{Map, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

/// How often a change is decided anew when somebody else was quicker.
pub(super) const TRIES: usize = 5;

/// The folders of one account: the server's ids, beside each what it is, and the state they are in.
pub(super) struct Tree {
    pub ids: Vec<String>,
    pub folders: Vec<Folder>,
    pub state: String,
}

impl Tree {
    pub fn role(&self, role: FolderRole) -> Result<&str> {
        Ok(&self.ids[with_role(&self.folders, role)?])
    }

    /// The trash, junk and what lies below them.
    pub fn gone(&self) -> BTreeSet<&str> {
        let gone = discarded(self.folders.iter());
        self.ids
            .iter()
            .zip(&self.folders)
            .filter(|(_, f)| gone.contains(&f.id))
            .map(|(id, _)| id.as_str())
            .collect()
    }

    /// Refuses to change where a mail lies that lies in the trash or junk, whatever else it lies in:
    /// the server removes the whole mail after a while.
    fn still_kept(&self, mail: &Value) -> Result<()> {
        match folders_of(mail).is_disjoint(&self.gone()) {
            true => Ok(()),
            false => Err(Error::discarded()),
        }
    }
}

/// A mail as read, and the state of the account at that moment.
pub(super) struct Held {
    pub state: String,
    pub mail: Value,
}

/// The folders a mail lies in.
pub(super) fn folders_of(mail: &Value) -> BTreeSet<&str> {
    mail["mailboxIds"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, held)| *held == true)
        .map(|(id, _)| id.as_str())
        .collect()
}

/// Whether a write that ended like this may have been made all the same.
pub(super) fn lost(e: &cmll::Error) -> bool {
    match e {
        cmll::Error::Transport(_)
        | cmll::Error::Timeout
        | cmll::Error::Protocol(_)
        | cmll::Error::TooLarge { .. } => true,
        cmll::Error::Status { status, .. } => *status >= 500,
        cmll::Error::Method(m) => m.kind == "serverFail" || m.kind == "serverPartialFail",
        cmll::Error::Partial { .. } => true,
        _ => false,
    }
}

pub(super) fn unclear() -> Error {
    Error::new(
        ErrorKind::Unclear,
        "the answer to a change got lost: it may or may not have been made",
    )
}

pub(super) fn contended() -> Error {
    Error::new(
        ErrorKind::Contended,
        "the mailbox was changed by somebody else each time",
    )
}

/// Whether a mail shows what a patch of folders and keywords asked for.
fn shows(mail: &Value, patch: &Map<String, Value>) -> bool {
    patch.iter().all(|(path, value)| {
        path.split_once('/')
            .is_some_and(|(of, name)| (mail[of][name] == true) != value.is_null())
    })
}

impl Jmap {
    /// Read anew for every operation: folders come and go while a program runs.
    pub(super) fn tree_of(&self, account: &AccountId) -> Result<Tree> {
        let owner = cml::noun::Owner::Mailbox(Id::from(stable_id("mailbox", account.as_str(), "")));
        let all = mail::folders(&self.client, account).map_err(failed)?;
        let (ids, folders) = all
            .list
            .into_iter()
            .map(|f| {
                let folder = Folder {
                    id: Id::from(stable_id("folder", account.as_str(), &f.id)),
                    owner,
                    role: f
                        .role
                        .and_then(|r| serde_json::from_value::<FolderRole>(json!(r)).ok())
                        .map(Into::into),
                    path: f.path,
                };
                (f.id, folder)
            })
            .unzip();
        Ok(Tree {
            ids,
            folders,
            state: all.state,
        })
    }

    /// What an operation needs to know of one mail.
    pub(super) fn held(&self, account: &AccountId, handle: &str) -> Result<Held> {
        let args = json!({"accountId": account.as_str(), "ids": [handle],
            "properties": ["id", "blobId", "size", "mailboxIds", "keywords", "receivedAt"]});
        let answer = self
            .client
            .call(USING, &[Call::new("Email/get", args, "g")])
            .map_err(failed)?
            .swap_remove(0)
            .into_result();
        match answer {
            Ok(mut answer) => {
                let mail = answer["list"]
                    .as_array_mut()
                    .and_then(Vec::pop)
                    .ok_or_else(Error::no_message)?;
                let state = answer["state"].as_str();
                let state = state.ok_or_else(|| Error::from("the server gave no state"))?;
                Ok(Held {
                    state: state.to_owned(),
                    mail,
                })
            }
            // what is no id of this server at all
            Err(cmll::Error::Method(e)) if e.kind == "invalidArguments" => Err(Error::no_message()),
            Err(e) => Err(failed(e)),
        }
    }

    /// Patches one mail if the account is still in `state`; `false`: it is not, and nothing was
    /// done.
    pub(super) fn patch(
        &self,
        account: &AccountId,
        handle: &str,
        state: &str,
        patch: Map<String, Value>,
    ) -> Result<bool> {
        let mut change = Set {
            if_in_state: Some(state.to_owned()),
            ..Set::default()
        };
        change
            .update
            .insert(handle.to_owned(), patch.clone().into());
        match self.client.set(account, "Email", change) {
            Ok(answer) => match answer.not_updated.values().next() {
                None => Ok(true),
                // the kind is a word of the protocol; the description may quote what was sent
                Some(why) => Err(Error::from(format!(
                    "the server refused to change the mail ({})",
                    why.kind
                ))),
            },
            Err(cmll::Error::StateMismatch { .. }) => Ok(false),
            Err(e) if lost(&e) => match self.held(account, handle) {
                Ok(now) if shows(&now.mail, &patch) => Ok(true),
                _ => Err(unclear()),
            },
            Err(e) => Err(failed(e)),
        }
    }

    /// The server id and path of the folder at `path`, making what is missing; and how many levels
    /// that were.
    pub(super) fn folder_at(
        &mut self,
        account: &AccountId,
        path: &[String],
    ) -> Result<(String, Vec<String>, usize)> {
        let mut made = 0;
        // a try for each level, and some for somebody else's changes
        for _ in 0..path.len() + TRIES {
            let tree = self.tree_of(account)?;
            let spot = place(&tree.folders, path)?;
            let parent = spot.found.map(|n| tree.ids[n].clone());
            if let (true, Some(id), Some(n)) = (spot.depth == path.len(), &parent, spot.found) {
                return Ok((id.clone(), tree.folders[n].path.clone(), made));
            }
            let mut change = Set {
                if_in_state: Some(tree.state),
                ..Set::default()
            };
            // subscribed, or a mail program that lists only what is subscribed hides the folder
            change.create.insert(
                "f".into(),
                json!({"name": path[spot.depth], "parentId": parent, "isSubscribed": true}),
            );
            self.folders = None;
            match self.client.set(account, "Mailbox", change) {
                Ok(answer) if answer.created_id("f").is_some() => made += 1,
                Ok(answer) => {
                    let kind = answer.not_created.get("f").map(|r| r.kind.as_str());
                    if kind != Some("alreadyExists") {
                        return Err(Error::from(format!(
                            "the server refused to make a folder ({})",
                            kind.unwrap_or("no reason")
                        )));
                    }
                }
                Err(cmll::Error::StateMismatch { .. }) => {}
                Err(e) if lost(&e) => {
                    let now = self.tree_of(account).map_err(|_| unclear())?;
                    if place(&now.folders, path)?.depth <= spot.depth {
                        return Err(unclear());
                    }
                    made += 1;
                }
                Err(e) => return Err(failed(e)),
            }
        }
        Err(contended())
    }

    /// Puts a mail into the folder at `path` too.
    pub(super) fn add(
        &mut self,
        account: &AccountId,
        handle: &str,
        path: &[String],
    ) -> Result<Filed> {
        // looked at first: no folder is made for a mail that is left as it is
        let now = self.held(account, handle)?;
        self.tree_of(account)?.still_kept(&now.mail)?;
        let (folder, path, made) = self.folder_at(account, path)?;
        for _ in 0..TRIES {
            let now = self.held(account, handle)?;
            self.tree_of(account)?.still_kept(&now.mail)?;
            let added = !folders_of(&now.mail).contains(folder.as_str());
            let patch = Map::from_iter([(format!("mailboxIds/{folder}"), true.into())]);
            if !added || self.patch(account, handle, &now.state, patch)? {
                return Ok(Filed { path, made, added });
            }
        }
        Err(contended())
    }

    /// Sets or takes away one keyword; writes only if it was not so already.
    fn mark(&mut self, handle: &str, keyword: &str, wanted: bool) -> Result<Outcome> {
        let account = self.account.clone();
        for _ in 0..TRIES {
            let now = self.held(&account, handle)?;
            if (now.mail["keywords"][keyword] == true) == wanted {
                return Ok(Outcome::Unchanged);
            }
            let value = if wanted {
                Value::Bool(true)
            } else {
                Value::Null
            };
            let patch = Map::from_iter([(format!("keywords/{keyword}"), value)]);
            if self.patch(&account, handle, &now.state, patch)? {
                return Ok(Outcome::Changed);
            }
        }
        Err(contended())
    }

    /// The bytes of a blob of a mail, all of them or an error.
    fn download(&self, account: &AccountId, mail: &Value) -> Result<Original> {
        let (Some(blob), Some(size)) = (mail["blobId"].as_str(), mail["size"].as_u64()) else {
            return Err(Error::from("the server gave a mail without its content"));
        };
        let mut bytes = Vec::new();
        self.client
            .download(account, blob, &mut bytes, size)
            .map_err(failed)?;
        if bytes.len() as u64 != size {
            return Err(Error::from("the server gave only a part of the mail"));
        }
        let sha256 = Sha256::digest(&bytes).into();
        Ok(Original { bytes, sha256 })
    }

    /// The SHA-256 of blobs as the server computes it over what it holds (RFC 9404); `None` where
    /// the server does not offer that.
    fn server_digests(
        &self,
        account: &AccountId,
        blobs: &[String],
    ) -> Result<Option<HashMap<String, [u8; 32]>>> {
        match mail::digests(&self.client, account, blobs) {
            Ok(digests) => Ok(Some(digests)),
            Err(cmll::Error::Protocol(_)) => Ok(None),
            Err(e) => Err(failed(e)),
        }
    }

    /// The SHA-256 of what the server holds of a mail.
    pub(super) fn digest(&self, account: &AccountId, mail: &Value) -> Result<[u8; 32]> {
        let blob = mail["blobId"].as_str().unwrap_or_default().to_owned();
        let digests = self.server_digests(account, std::slice::from_ref(&blob))?;
        match digests.and_then(|d| d.get(&blob).copied()) {
            Some(digest) => Ok(digest),
            None => Ok(self.download(account, mail)?.sha256),
        }
    }

    /// The bytes of a mail, checked against a second account of them: the server's own digest, or
    /// else a second reading. What is changed on the way here would otherwise be copied, found
    /// equal to its copy, and the real mail thrown away.
    pub(super) fn bytes(&self, account: &AccountId, mail: &Value) -> Result<Original> {
        let read = self.download(account, mail)?;
        if self.digest(account, mail)? != read.sha256 {
            return Err(Error::from(
                "the mail did not read the same twice; nothing was changed",
            ));
        }
        Ok(read)
    }

    /// One page of all ids by time of receipt, and the state of that list.
    fn page(&self, position: usize) -> Result<(Vec<String>, String)> {
        let args = self.args(json!({"sort": [{"property": "receivedAt"}],
            "position": position, "limit": self.page_size()}));
        let answer = self.call(&[Call::new("Email/query", args, "q")])?;
        let answer = &answer[0];
        match (strings(&answer["ids"]), answer["queryState"].as_str()) {
            (Some(ids), Some(state)) => Ok((ids, state.to_owned())),
            _ => Err(Error::from("the server answered a query in no known form")),
        }
    }
}

/// An array of strings, or nothing: a missing or odd one is not an empty one.
fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

impl MailEdit for Jmap {
    fn arrivals(&mut self, since: Option<&str>) -> Result<Arrivals> {
        let account = self.account.clone();
        let Some(since) = since else {
            let none = self
                .client
                .get(&account, "Email", &[], &["id"])
                .map_err(failed)?;
            return Ok(Arrivals {
                handles: Vec::new(),
                state: none.state,
            });
        };
        let unknown = || {
            Error::new(
                ErrorKind::UnknownState,
                "the server does not know this state",
            )
        };
        let odd = || Error::from("the server answered a list of changes in no known form");
        let mut state = since.to_owned();
        let mut passed = HashSet::new();
        let mut handles = BTreeSet::new();
        // not `cmll`'s `changes`: that takes the state sent for the one answered from
        loop {
            if !passed.insert(state.clone()) {
                return Err(Error::from("the server's list of changes goes in a circle"));
            }
            let args = self.args(json!({"sinceState": state}));
            let answer = self
                .client
                .call(USING, &[Call::new("Email/changes", args, "c")])
                .map_err(failed)?
                .swap_remove(0)
                .into_result();
            let answer = match answer {
                Ok(answer) => answer,
                Err(cmll::Error::Method(e))
                    if e.kind == "cannotCalculateChanges" || e.kind == "invalidArguments" =>
                {
                    return Err(unknown());
                }
                Err(e) => return Err(failed(e)),
            };
            if answer["accountId"] != account.as_str() {
                return Err(odd());
            }
            // Stalwart reads some made-up states as another one and answers from there, which
            // would pass for "nothing came"
            if answer["oldState"] != state.as_str() {
                return Err(unknown());
            }
            // all or an error: a list that is missing must not pass for one with nothing in it
            let (Some(created), Some(updated), Some(destroyed), Some(next), Some(more)) = (
                strings(&answer["created"]),
                strings(&answer["updated"]),
                strings(&answer["destroyed"]),
                answer["newState"].as_str(),
                answer["hasMoreChanges"].as_bool(),
            ) else {
                return Err(odd());
            };
            handles.extend(created.into_iter().chain(updated));
            for id in &destroyed {
                handles.remove(id);
            }
            state = next.to_owned();
            if !more {
                return Ok(Arrivals {
                    handles: handles.into_iter().collect(),
                    state,
                });
            }
        }
    }

    fn rescan(&mut self) -> Result<Arrivals> {
        'again: for _ in 0..TRIES {
            // taken before reading: what changes after it is told by `arrivals`
            let state = self.arrivals(None)?.state;
            let mut handles = BTreeSet::new();
            let (mut position, mut list) = (0, None);
            loop {
                let (ids, now) = self.page(position)?;
                // pages of a list that has moved do not fit together: a mail could be in neither
                if list.get_or_insert_with(|| now.clone()) != &now {
                    continue 'again;
                }
                if ids.is_empty() {
                    return Ok(Arrivals {
                        handles: handles.into_iter().collect(),
                        state,
                    });
                }
                position += ids.len();
                handles.extend(ids);
            }
        }
        Err(contended())
    }

    fn original(&mut self, handle: &str) -> Result<Original> {
        let now = self.held(&self.account, handle)?;
        self.bytes(&self.account, &now.mail)
    }

    fn file(&mut self, handle: &str, path: &[String]) -> Result<Filed> {
        let account = self.account.clone();
        self.add(&account, handle, path)
    }

    fn in_inbox(&mut self, handle: &str, inside: bool) -> Result<Outcome> {
        let account = self.account.clone();
        for _ in 0..TRIES {
            let now = self.held(&account, handle)?;
            let tree = self.tree_of(&account)?;
            tree.still_kept(&now.mail)?;
            let inbox = tree.role(FolderRole::Inbox)?;
            let lies = folders_of(&now.mail);
            let value = if inside {
                if lies.contains(inbox) {
                    return Ok(Outcome::Unchanged);
                }
                Value::Bool(true)
            } else {
                if !lies.contains(inbox) {
                    return Ok(Outcome::Unchanged);
                }
                // a folder the tree does not know is no proof that the mail stays anywhere
                let known = |f: &str| tree.ids.iter().any(|id| id == f);
                if !lies.iter().any(|f| *f != inbox && known(f)) {
                    return Err(Error::not_allowed(
                        "the mail lies in no other folder that keeps it, so it stays in the inbox",
                    ));
                }
                Value::Null
            };
            let patch = Map::from_iter([(format!("mailboxIds/{inbox}"), value)]);
            if self.patch(&account, handle, &now.state, patch)? {
                return Ok(Outcome::Changed);
            }
        }
        Err(contended())
    }

    fn seen(&mut self, handle: &str, seen: bool) -> Result<Outcome> {
        self.mark(handle, "$seen", seen)
    }

    fn notify(&mut self, handle: &str, wanted: bool) -> Result<Outcome> {
        self.mark(handle, "$notify", wanted)
    }

    fn hand_to(&mut self, handle: &str, other: &str, path: &[String]) -> Result<Handed> {
        self.hand(handle, other, path)
    }
}

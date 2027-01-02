// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing a mailbox over JMAP. Nothing here destroys anything: folders are made, a mail's folders
//! and its read mark are patched, and a copy is written.

use super::{Jmap, USING, failed};
use crate::edit::{place, with_role};
use crate::memory::discarded;
use crate::*;
use cml::convention::id::Id;
use cmll::{AccountId, Call, Set, Value, mail};
use serde_json::{Map, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// The folders of one account: the server's ids, and beside each what it is.
struct Tree {
    ids: Vec<String>,
    folders: Vec<Folder>,
}

impl Tree {
    fn role(&self, role: FolderRole) -> Result<&str> {
        Ok(&self.ids[with_role(&self.folders, role)?])
    }

    /// The trash, junk and what lies below them.
    fn gone(&self) -> BTreeSet<&str> {
        let gone = discarded(self.folders.iter());
        self.ids
            .iter()
            .zip(&self.folders)
            .filter(|(_, f)| gone.contains(&f.id))
            .map(|(id, _)| id.as_str())
            .collect()
    }
}

/// The folders a mail lies in.
fn folders_of(mail: &Value) -> BTreeSet<&str> {
    mail["mailboxIds"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, held)| *held == true)
        .map(|(id, _)| id.as_str())
        .collect()
}

impl Jmap {
    /// Read anew for every operation: folders come and go while a program runs.
    fn tree_of(&self, account: &AccountId) -> Result<Tree> {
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
        Ok(Tree { ids, folders })
    }

    /// What an operation needs to know of one mail.
    fn held(&self, account: &AccountId, handle: &str) -> Result<Value> {
        let args = json!({"accountId": account.as_str(), "ids": [handle],
            "properties": ["id", "blobId", "size", "mailboxIds", "keywords", "receivedAt"]});
        let answer = self
            .client
            .call(USING, &[Call::new("Email/get", args, "g")])
            .map_err(failed)?
            .swap_remove(0)
            .into_result();
        match answer {
            Ok(mut answer) => answer["list"]
                .as_array_mut()
                .and_then(Vec::pop)
                .ok_or_else(Error::no_message),
            // what is no id of this server at all
            Err(cmll::Error::Method(e)) if e.kind == "invalidArguments" => Err(Error::no_message()),
            Err(e) => Err(failed(e)),
        }
    }

    /// The bytes of a mail, all of them or an error.
    fn bytes(&self, account: &AccountId, mail: &Value) -> Result<Original> {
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

    /// Patches one mail.
    fn patch(&self, account: &AccountId, handle: &str, patch: Map<String, Value>) -> Result<()> {
        let mut change = Set::default();
        change.update.insert(handle.to_owned(), patch.into());
        let answer = self.client.set(account, "Email", change).map_err(failed)?;
        match answer.not_updated.values().next() {
            None => Ok(()),
            // the kind is a word of the protocol; the description may quote what was sent
            Some(why) => Err(Error::from(format!(
                "the server refused to change the mail ({})",
                why.kind
            ))),
        }
    }

    /// The server id and path of the folder at `path`, making what is missing; and how many levels
    /// that were.
    fn folder_at(
        &mut self,
        account: &AccountId,
        path: &[String],
    ) -> Result<(String, Vec<String>, usize)> {
        let tree = self.tree_of(account)?;
        let spot = place(&tree.folders, path)?;
        let mut parent = spot.found.map(|n| tree.ids[n].clone());
        let mut names = spot
            .found
            .map_or_else(Vec::new, |n| tree.folders[n].path.clone());
        for name in &path[spot.depth..] {
            let mut change = Set::default();
            // subscribed, or a mail program that lists only what is subscribed hides the folder
            change.create.insert(
                "f".into(),
                json!({"name": name, "parentId": parent, "isSubscribed": true}),
            );
            let answer = self
                .client
                .set(account, "Mailbox", change)
                .map_err(failed)?;
            self.folders = None;
            let Some(id) = answer.created_id("f") else {
                let kind = answer.not_created.get("f").map(|r| r.kind.as_str());
                return Err(Error::from(format!(
                    "the server refused to make a folder ({})",
                    kind.unwrap_or("no reason")
                )));
            };
            parent = Some(id.to_owned());
            names.push(name.clone());
        }
        let id = parent.ok_or_else(|| Error::from("a folder path needs at least one level"))?;
        Ok((id, names, path.len() - spot.depth))
    }

    /// Puts a mail into the folder at `path` too.
    fn add(&mut self, account: &AccountId, handle: &str, path: &[String]) -> Result<Filed> {
        let mail = self.held(account, handle)?;
        let (folder, path, made) = self.folder_at(account, path)?;
        let added = !folders_of(&mail).contains(folder.as_str());
        if added {
            let patch = Map::from_iter([(format!("mailboxIds/{folder}"), true.into())]);
            self.patch(account, handle, patch)?;
        }
        Ok(Filed { path, made, added })
    }

    /// A mail in `there` with exactly these bytes. Looked for among those that arrived at the same
    /// second with the same size: the server finds no mail by a header or by its digest.
    fn copy_in(
        &self,
        there: &AccountId,
        mail: &Value,
        original: &Original,
        gone_too: bool,
    ) -> Result<Option<String>> {
        let at = mail["receivedAt"]
            .as_str()
            .and_then(|at| Instant::parse(at).ok())
            .ok_or_else(|| Error::from("the server gave a mail without a time of receipt"))?;
        let next = Instant::from_unix_ms(at.unix_ms() + 1000).map_err(|_| {
            Error::from("the server gave a mail with a time of receipt out of range")
        })?;
        let size = original.bytes.len() as u64;
        let filter = json!({"operator": "AND", "conditions": [
            {"after": super::utc(at)}, {"before": super::utc(next)},
            {"minSize": size}, {"maxSize": size + 1},
        ]});
        let ids = self
            .client
            .ids(there, "Email", filter, Value::Null)
            .map_err(failed)?;
        let tree = self.tree_of(there)?;
        let gone = tree.gone();
        for id in ids {
            let held = self.held(there, &id)?;
            if !gone_too && folders_of(&held).iter().all(|f| gone.contains(f)) {
                continue;
            }
            if self.bytes(there, &held)?.sha256 == original.sha256 {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Writes the bytes as a new mail of another account, and gives its id there.
    ///
    /// Uploaded and imported, not `Email/copy`: Stalwart refuses to copy a mail whose `Message-ID`
    /// the other account holds, also when that one has other bytes or lies in its trash, which
    /// would leave the mail nowhere that lasts.
    fn import(
        &self,
        there: &AccountId,
        original: &Original,
        mail: &Value,
        folder: &str,
    ) -> Result<String> {
        let blob = self
            .client
            .upload(there, "message/rfc822", &original.bytes)
            .map_err(failed)?;
        let email = json!({"blobId": blob, "mailboxIds": {folder: true},
            "keywords": mail["keywords"], "receivedAt": mail["receivedAt"]});
        let one = Map::from_iter([("c".to_owned(), email)]);
        let answer = mail::import(&self.client, there, one).map_err(failed)?;
        answer
            .created_id("c")
            .map(str::to_owned)
            .ok_or_else(|| Error::from("the server did not take the copy; the mail stays as it is"))
    }
}

impl Jmap {
    /// Sets or takes away one keyword; writes only if it was not so already.
    fn mark(&mut self, handle: &str, keyword: &str, wanted: bool) -> Result<Outcome> {
        let mail = self.held(&self.account, handle)?;
        if (mail["keywords"][keyword] == true) == wanted {
            return Ok(Outcome::Unchanged);
        }
        let value = if wanted {
            Value::Bool(true)
        } else {
            Value::Null
        };
        let patch = Map::from_iter([(format!("keywords/{keyword}"), value)]);
        self.patch(&self.account, handle, patch)?;
        Ok(Outcome::Changed)
    }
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
        let mut state = since.to_owned();
        let mut handles = BTreeSet::new();
        // not `cmll`'s `changes`: that takes the state sent for the one answered from
        loop {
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
            // Stalwart reads some made-up states as another one and answers from there, which
            // would pass for "nothing came"
            if answer["oldState"] != state.as_str() {
                return Err(unknown());
            }
            let ids = |key: &str| {
                answer[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
            };
            handles.extend(ids("created").chain(ids("updated")).map(str::to_owned));
            for id in ids("destroyed") {
                handles.remove(id);
            }
            let (Some(next), Some(more)) = (
                answer["newState"].as_str(),
                answer["hasMoreChanges"].as_bool(),
            ) else {
                return Err(Error::from("the server answered without a new state"));
            };
            if more && next == state {
                return Err(Error::from("the server's list of changes does not move on"));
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

    fn original(&mut self, handle: &str) -> Result<Original> {
        let mail = self.held(&self.account, handle)?;
        self.bytes(&self.account, &mail)
    }

    fn file(&mut self, handle: &str, path: &[String]) -> Result<Filed> {
        let account = self.account.clone();
        self.add(&account, handle, path)
    }

    fn in_inbox(&mut self, handle: &str, inside: bool) -> Result<Outcome> {
        let mail = self.held(&self.account, handle)?;
        let tree = self.tree_of(&self.account)?;
        let inbox = tree.role(FolderRole::Inbox)?;
        let (gone, lies) = (tree.gone(), folders_of(&mail));
        let mut patch = Map::new();
        if inside {
            if !lies.contains(inbox) {
                patch.insert(format!("mailboxIds/{inbox}"), true.into());
            }
            for left in lies.intersection(&gone) {
                patch.insert(format!("mailboxIds/{left}"), Value::Null);
            }
        } else if lies.contains(inbox) {
            if !lies.iter().any(|f| *f != inbox && !gone.contains(f)) {
                return Err(Error::not_allowed(
                    "the mail lies in no other folder that keeps it, so it stays in the inbox",
                ));
            }
            patch.insert(format!("mailboxIds/{inbox}"), Value::Null);
        }
        if patch.is_empty() {
            return Ok(Outcome::Unchanged);
        }
        self.patch(&self.account, handle, patch)?;
        Ok(Outcome::Changed)
    }

    fn seen(&mut self, handle: &str, seen: bool) -> Result<Outcome> {
        self.mark(handle, "$seen", seen)
    }

    fn notify(&mut self, handle: &str, wanted: bool) -> Result<Outcome> {
        self.mark(handle, "$notify", wanted)
    }

    fn hand_to(&mut self, handle: &str, other: &str, path: &[String]) -> Result<Handed> {
        let mail = self.held(&self.account, handle)?;
        let there = self
            .client
            .account(other)
            .map_err(|_| Error::from("this sign-in has no such mailbox"))?;
        if there == self.account {
            return Err(Error::not_allowed(
                "a mail is not handed to its own mailbox",
            ));
        }
        let tree = self.tree_of(&self.account)?;
        let trash = tree.role(FolderRole::Trash)?.to_owned();
        let binned = folders_of(&mail).iter().all(|f| *f == trash);
        // a path that will not do is refused before anything is copied
        place(&self.tree_of(&there)?.folders, path)?;
        let original = self.bytes(&self.account, &mail)?;
        let held = self.copy_in(&there, &mail, &original, binned)?;
        let copied = held.is_none();
        let handed = match held {
            Some(held) => {
                if !binned {
                    self.add(&there, &held, path)?;
                }
                held
            }
            None => {
                let (folder, _, _) = self.folder_at(&there, path)?;
                self.import(&there, &original, &mail, &folder)?
            }
        };
        let arrived = self.held(&there, &handed)?;
        if self.bytes(&there, &arrived)?.sha256 != original.sha256 {
            return Err(Error::from(
                "the copy is not the same as the original, which stays as it is",
            ));
        }
        if !binned {
            let patch = Map::from_iter([("mailboxIds".to_owned(), json!({trash: true}))]);
            self.patch(&self.account, handle, patch)?;
        }
        Ok(Handed {
            handle: handed,
            copied,
            trashed: !binned,
        })
    }
}

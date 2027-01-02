// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Handing a mail to another mailbox. The one operation that takes a mail out of where it was, so
//! the order matters: a copy that stays, checked; only then the original into the trash; then the
//! copy looked at once more, and the original taken back if the copy is gone.

use super::edit::{TRIES, Tree, contended, folders_of, lost, unclear};
use super::{Jmap, USING, failed};
use crate::edit::place;
use crate::*;
use cmll::{AccountId, Call, Value};
use serde_json::{Map, json};
use std::collections::BTreeSet;

const ALTERED: &str = "this mail cannot be carried over unchanged: the server stores other bytes than it is given; do not try again";

/// Whether this mail is one that stays: in folders that are all known and none of them emptied by
/// the server, and not marked for deletion.
fn lasts(tree: &Tree, mail: &Value) -> bool {
    let (lies, gone) = (folders_of(mail), tree.gone());
    !lies.is_empty()
        && lies
            .iter()
            .all(|f| tree.ids.iter().any(|id| id == f) && !gone.contains(f))
        && mail["keywords"]["$deleted"] != true
}

impl Jmap {
    pub(super) fn hand(&mut self, handle: &str, other: &str, path: &[String]) -> Result<Handed> {
        let own = self.account.clone();
        let mail = self.held(&own, handle)?.mail;
        let there = self
            .client
            .account(other)
            .map_err(|_| Error::from("this sign-in has no such mailbox"))?;
        if there == own {
            return Err(Error::not_allowed(
                "a mail is not handed to its own mailbox",
            ));
        }
        // a path that will not do is refused before anything is read or written
        place(&self.tree_of(&there)?.folders, path)?;
        let trash = self.tree_of(&own)?.role(FolderRole::Trash)?.to_owned();
        let original = self.bytes(&own, &mail)?;
        let (copy, copied) = self.secure_copy(&there, &mail, &original, path)?;
        let mut before = BTreeSet::new();
        let moved = self.trash_original(&own, handle, &trash, &mut before);
        if let Ok(false) = moved {
            return Ok(Handed {
                handle: copy,
                copied,
                trashed: false,
            });
        }
        let moved = match moved {
            // nothing was written
            Err(e) if e.kind() != ErrorKind::Unclear => return Err(e),
            moved => moved.map(|_| ()),
        };
        // thrown away meanwhile, by a person or by the same hand-over from the other side: then the
        // original comes back, and one of the two stays. Looked at also when it is unclear whether
        // the original was moved: the connection may be back, and the copy gone
        let stays = self.stays(&there, &copy);
        if matches!(stays, Ok(false)) || (moved.is_ok() && stays.is_err()) {
            self.take_back(&own, handle, &before, &trash)?;
            stays?;
            return Err(Error::new(
                ErrorKind::Contended,
                "the copy did not stay in the other mailbox; the original was taken back out of the trash",
            ));
        }
        moved?;
        Ok(Handed {
            handle: copy,
            copied,
            trashed: true,
        })
    }

    /// Whether the copy is still there and one that stays.
    fn stays(&self, there: &AccountId, copy: &str) -> Result<bool> {
        match self.held(there, copy) {
            Ok(now) => Ok(lasts(&self.tree_of(there)?, &now.mail)),
            Err(e) if e.kind() == ErrorKind::NoMessage => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A copy in `path` there that stays and is the original byte for byte: one that is there
    /// already, or a new one. Its id there, and whether it was made now.
    fn secure_copy(
        &mut self,
        there: &AccountId,
        mail: &Value,
        original: &Original,
        path: &[String],
    ) -> Result<(String, bool)> {
        let (folder, _, _) = self.folder_at(there, path)?;
        let mut blob = None;
        for _ in 0..TRIES {
            // read before the search, and named by the import: a copy somebody else makes between
            // the two moves the state on, and is then found instead of made twice
            let state = self
                .client
                .get(there, "Email", &[], &["id"])
                .map_err(failed)?
                .state;
            if let Some(found) = self.copy_in(there, mail, original)? {
                match self.add(there, &found, path) {
                    Ok(_) => return Ok((found, false)),
                    // thrown away just now
                    Err(e) if e.kind() == ErrorKind::Discarded => continue,
                    Err(e) => return Err(e),
                }
            }
            let blob = match &blob {
                Some(blob) => blob,
                None => blob.insert(
                    self.client
                        .upload(there, "message/rfc822", &original.bytes)
                        .map_err(failed)?,
                ),
            };
            match self.import(there, blob, mail, &folder, &state) {
                Ok(Some(new)) => {
                    self.same_or_trashed(there, &new, original)?;
                    return Ok((new, true));
                }
                Ok(None) => {}
                // one look: is it there after all? It may be one that somebody else made and put
                // elsewhere meanwhile, so it is filed like any other copy found
                Err(e) if e.kind() == ErrorKind::Unclear => {
                    let Ok(Some(found)) = self.copy_in(there, mail, original) else {
                        return Err(e);
                    };
                    match self.add(there, &found, path) {
                        // it lay in `path` already: taken for the one just made
                        Ok(filed) => return Ok((found, !filed.added)),
                        Err(e) if e.kind() == ErrorKind::Discarded => {}
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err(contended())
    }

    /// A mail in `there` that stays and has exactly these bytes. Looked for among those that arrived
    /// at the same second with the same size: the server finds no mail by a header or by its digest.
    fn copy_in(
        &self,
        there: &AccountId,
        mail: &Value,
        original: &Original,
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
        for id in ids {
            let held = match self.held(there, &id) {
                Ok(now) => now.mail,
                Err(e) if e.kind() == ErrorKind::NoMessage => continue,
                Err(e) => return Err(e),
            };
            if lasts(&tree, &held) && self.digest(there, &held)? == original.sha256 {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Writes an uploaded blob as a new mail of another account, if that is still in `state`
    /// (`None`: it is not). Its id there.
    ///
    /// Uploaded and imported, not `Email/copy`: Stalwart refuses to copy a mail whose `Message-ID`
    /// the other account holds, also when that one has other bytes or lies in its trash, which
    /// would leave the mail nowhere that lasts.
    fn import(
        &self,
        there: &AccountId,
        blob: &str,
        mail: &Value,
        folder: &str,
        state: &str,
    ) -> Result<Option<String>> {
        // `$deleted` would have the next mail program that tidies up remove the copy
        let mut keywords = mail["keywords"].as_object().cloned().unwrap_or_default();
        keywords.remove("$deleted");
        let args = json!({"accountId": there.as_str(), "ifInState": state, "emails": {"c": {
            "blobId": blob, "mailboxIds": {folder: true}, "keywords": keywords,
            "receivedAt": mail["receivedAt"]}}});
        let answer = self
            .client
            .call(USING, &[Call::new("Email/import", args, "i")])
            .and_then(|mut all| all.swap_remove(0).into_result());
        match answer {
            Ok(answer) => match answer["created"]["c"]["id"].as_str() {
                Some(id) => Ok(Some(id.to_owned())),
                None => Err(Error::from(
                    "the server did not take the copy; the mail stays as it is",
                )),
            },
            Err(cmll::Error::StateMismatch { .. }) => Ok(None),
            Err(e) if lost(&e) => Err(unclear()),
            Err(e) => Err(failed(e)),
        }
    }

    /// Checks a copy just made against the original. One that differs is put into the trash there,
    /// so that it is not taken for the mail and no second one is made.
    fn same_or_trashed(&mut self, there: &AccountId, new: &str, original: &Original) -> Result<()> {
        let now = self.held(there, new)?;
        if self.digest(there, &now.mail)? == original.sha256 {
            return Ok(());
        }
        let trash = self.tree_of(there)?.role(FolderRole::Trash)?.to_owned();
        // the answer is the same whether this works: do not try again
        let _ = self.trash_original(there, new, &trash, &mut BTreeSet::new());
        Err(Error::new(ErrorKind::Altered, ALTERED))
    }

    /// Puts a mail into the trash and takes it out of all else; `false` if it lay in nothing but
    /// the trash already. `before` is given the folders it lay in, also when this ends in an error
    /// after a write.
    fn trash_original(
        &mut self,
        account: &AccountId,
        handle: &str,
        trash: &str,
        before: &mut BTreeSet<String>,
    ) -> Result<bool> {
        for _ in 0..TRIES {
            let now = self.held(account, handle)?;
            let lies = folders_of(&now.mail);
            if lies.iter().all(|f| *f == trash) {
                return Ok(false);
            }
            let mut patch: Map<String, Value> = lies
                .iter()
                .map(|f| (format!("mailboxIds/{f}"), Value::Null))
                .collect();
            patch.insert(format!("mailboxIds/{trash}"), true.into());
            *before = lies.into_iter().map(str::to_owned).collect();
            if self.patch(account, handle, &now.state, patch)? {
                return Ok(true);
            }
        }
        Err(contended())
    }

    /// Puts a mail back into the folders it lay in. Whatever goes wrong here leaves it unclear
    /// where the mail is: it may still be in the trash.
    fn take_back(
        &mut self,
        account: &AccountId,
        handle: &str,
        before: &BTreeSet<String>,
        trash: &str,
    ) -> Result<()> {
        for _ in 0..TRIES {
            let now = self.held(account, handle).map_err(|_| unclear())?;
            let lies = folders_of(&now.mail);
            let mut patch: Map<String, Value> = before
                .iter()
                .filter(|f| !lies.contains(f.as_str()))
                .map(|f| (format!("mailboxIds/{f}"), true.into()))
                .collect();
            if lies.contains(trash) && !before.contains(trash) {
                patch.insert(format!("mailboxIds/{trash}"), Value::Null);
            }
            if patch.is_empty() {
                return Ok(());
            }
            if self
                .patch(account, handle, &now.state, patch)
                .map_err(|_| unclear())?
            {
                return Ok(());
            }
        }
        Err(unclear())
    }
}

// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing a mailbox: the interface [`MailEdit`], and the rules every store decides it by.

use crate::memory::discarded;
use crate::{Error, ErrorKind, Folder, FolderRole, MailStore, Result};

/// Changing one mailbox.
///
/// What holds for every operation:
///
/// * Run again, it changes nothing the second time, and says so.
/// * No operation deletes a mail.
/// * One that fails leaves the mail where it was; what it had already done (a folder made, a copy in
///   the other mailbox) is found and used by the next run. Except [`ErrorKind::Unclear`]: the answer
///   to a change got lost, and looking once did not show it made, so it may or may not be. After
///   [`MailEdit::hand_to`], or a program that died in it, run the same `hand_to` again.
/// * A change is made only if the mailbox is still as it was when the change was decided on, and
///   decided again if not ([`ErrorKind::Contended`] after a few times).
///
/// Run **one program at a time** on a mailbox. Without that, the last rule still holds for every
/// single change, and [`MailEdit::hand_to`] looks at the copy once more after it has put the original
/// into the trash, so that the same mail handed over from both sides at once stays in one of them,
/// as long as no connection breaks and no program dies in the middle; after either, both may lie in
/// a trash until the same `hand_to` is run again. Not promised: that a copy thrown away after that look is noticed, or that two programs make only
/// one copy on a server that does not refuse a change to a mailbox that has moved on.
///
/// A `handle` is a [`Hit::handle`](crate::Hit::handle), never a stable id: copies of one mail share
/// their id, and a change has to hit one of them.
///
/// A `path` names a folder from the outermost level down, such as `["paypal", "eur"]`. Names are
/// compared without regard to case, so an existing `Ebay` serves `ebay`; missing levels are made.
/// Levels are usually words of a sender: they are only ever names of folders, and no error repeats one.
/// A path that leads into the trash or junk is refused, because the server empties those by itself.
/// So is an empty path, an empty level, one with spaces around it or with a control character.
pub trait MailEdit: MailStore {
    /// The mails that came or changed since `since`, and the state to ask from next time. `None`
    /// gives no mail, only the state now.
    ///
    /// Changed means any change, also a move, a mark and what this program did itself. Mails that are
    /// gone are not listed, and a listed one may be gone by the time it is read
    /// ([`ErrorKind::NoMessage`]). A state the store no longer knows is [`ErrorKind::UnknownState`]:
    /// [`MailEdit::rescan`], because what changed cannot be told.
    fn arrivals(&mut self, since: Option<&str>) -> Result<Arrivals>;

    /// Every mail of the mailbox, junk and trash too, and the state to ask [`MailEdit::arrivals`]
    /// from: what to do after [`ErrorKind::UnknownState`], and the first time. It is read again
    /// from the start when the mailbox changes while it is read ([`ErrorKind::Contended`] after a
    /// few times).
    fn rescan(&mut self) -> Result<Arrivals>;

    /// The mail exactly as the store holds it.
    fn original(&mut self, handle: &str) -> Result<Original>;

    /// Puts the mail into the folder too; it stays where it was. A mail that lies in the trash or
    /// junk is left as it is ([`ErrorKind::Discarded`]).
    fn file(&mut self, handle: &str, path: &[String]) -> Result<Filed>;

    /// Puts the mail into the inbox, or takes it out.
    ///
    /// Out is refused ([`ErrorKind::NotAllowed`]) unless the mail also lies in another folder. A mail
    /// that lies in the trash or junk, whatever else it lies in, is left as it is
    /// ([`ErrorKind::Discarded`]): the server empties those, and takes the whole mail with it.
    fn in_inbox(&mut self, handle: &str, inside: bool) -> Result<Outcome>;

    /// Marks the mail read or unread.
    fn seen(&mut self, handle: &str, seen: bool) -> Result<Outcome>;

    /// Sets or takes away the mark `$notify` (RFC 9979: a client should show a notification for
    /// this mail). [`Query::notify`] finds the marked ones.
    fn notify(&mut self, handle: &str, wanted: bool) -> Result<Outcome>;

    /// Moves the mail to another mailbox of the same sign-in, named as its account: makes sure a
    /// copy is in the folder `path` there, and only when the copy has the same SHA-256 puts the
    /// original into the trash of this one. Anything else leaves the original where it is.
    ///
    /// A mail that is there already, byte for byte and with the same time of receipt, is not copied
    /// again. A copy that lies in the trash or junk, or is marked `$deleted`, is none: the server
    /// removes it. `$deleted` is not copied.
    ///
    /// A server that stores other bytes than it is given makes this [`ErrorKind::Altered`]: the
    /// changed copy is put into the trash there, and trying again would only make another one.
    ///
    /// After [`ErrorKind::Unclear`], or a program that died in here, **run the same `hand_to`
    /// again** until the answer is clear. An original found in the trash is no proof that the move
    /// is done: it may be there and the copy gone, and both are removed after a while. Run again,
    /// it makes a new copy if none stays.
    fn hand_to(&mut self, handle: &str, other: &str, path: &[String]) -> Result<Handed>;
}

/// What [`MailEdit::arrivals`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arrivals {
    /// Each once.
    pub handles: Vec<String>,
    /// Keep it only when all of `handles` are dealt with: asked from again, nothing is missed.
    pub state: String,
}

/// A mail's bytes. `Debug` shows only their number.
#[derive(Clone, PartialEq, Eq)]
pub struct Original {
    pub bytes: Vec<u8>,
    /// SHA-256 of `bytes`.
    pub sha256: [u8; 32],
}

impl std::fmt::Debug for Original {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Original")
            .field("bytes", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// What [`MailEdit::file`] did. `Debug` leaves the path out.
#[derive(Clone, PartialEq, Eq)]
pub struct Filed {
    /// The folder as the store spells it.
    pub path: Vec<String>,
    /// How many levels of it had to be made.
    pub made: usize,
    /// `false`: the mail lay there already.
    pub added: bool,
}

impl std::fmt::Debug for Filed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Filed")
            .field("made", &self.made)
            .field("added", &self.added)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Changed,
    /// It was so already.
    Unchanged,
}

/// What [`MailEdit::hand_to`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handed {
    /// The mail's handle in the other mailbox.
    pub handle: String,
    /// `false`: it was there already.
    pub copied: bool,
    /// `false`: the original was in the trash already.
    pub trashed: bool,
}

/// Where a path leads among the folders there are.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// The folder that serves the outermost levels, as many as exist: its number in the list.
    pub found: Option<usize>,
    /// How many levels of the path it serves.
    pub depth: usize,
}

/// Looks the path up, and refuses what must not be filed to.
pub(crate) fn place(folders: &[Folder], path: &[String]) -> Result<Place> {
    let bad = |level: &String| {
        level.is_empty() || level.trim() != level || level.chars().any(char::is_control)
    };
    if path.is_empty() || path.iter().any(bad) {
        return Err(Error::not_allowed(
            "a folder path needs at least one level, and no level may be empty, have spaces around it or hold a control character",
        ));
    }
    let lower: Vec<String> = path.iter().map(|l| l.to_lowercase()).collect();
    let mut found = None;
    for depth in (1..=path.len()).rev() {
        // of folders that differ only in case: the one spelt as asked, else the first by name
        let best = folders
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.path.len() == depth
                    && f.path
                        .iter()
                        .zip(&lower)
                        .all(|(have, want)| &have.to_lowercase() == want)
            })
            .min_by_key(|(_, f)| {
                let spelt_otherwise = f.path.iter().zip(path).filter(|(a, b)| a != b).count();
                (spelt_otherwise, &f.path)
            });
        if let Some((n, _)) = best {
            found = Some((n, depth));
            break;
        }
    }
    let (found, depth) = match found {
        Some((n, depth)) => (Some(n), depth),
        None => (None, 0),
    };
    if found.is_some_and(|n| discarded(folders.iter()).contains(&folders[n].id)) {
        return Err(Error::not_allowed(
            "a mail is not filed into the trash or junk: the server empties them",
        ));
    }
    Ok(Place { found, depth })
}

/// The number of the folder with this role.
pub(crate) fn with_role(folders: &[Folder], role: FolderRole) -> Result<usize> {
    folders
        .iter()
        .position(|f| f.role.as_ref().and_then(|r| r.known()) == Some(&role))
        .ok_or_else(|| Error::new(ErrorKind::Other, "the mailbox has no inbox or no trash"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cml::convention::id::Id;
    use cml::noun::Owner;

    /// A server that compares names without case has no such pair; other stores may.
    #[test]
    fn of_folders_that_differ_only_in_case_the_one_spelt_as_asked_serves() {
        let folder = |name: &str| Folder {
            id: Id::from(crate::stable_id("folder", "a", name)),
            owner: Owner::Mailbox(Id::from(crate::stable_id("mailbox", "a", ""))),
            role: None,
            path: vec![name.to_owned()],
        };
        let folders = [folder("ebay"), folder("Ebay")];
        let found = |name: &str| place(&folders, &[name.to_owned()]).unwrap().found;
        assert_eq!(found("ebay"), Some(0));
        assert_eq!(found("Ebay"), Some(1));
        // neither is spelt so: the first by name, whatever the order they are listed in
        assert_eq!(found("EBAY"), Some(1));
    }
}

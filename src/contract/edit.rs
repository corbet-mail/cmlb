// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What every [`MailEdit`] must do.

use super::{OWNER, Sample};
use crate::*;
use sha2::{Digest, Sha256};

/// The bytes of a made-up mail, for a stand-in that has to be given them.
pub fn original(s: &Sample) -> Vec<u8> {
    format!(
        "Message-ID: <{}@mail.test>\r\nFrom: {} <{}>\r\nTo: {}\r\nSubject: {}\r\n\r\n{}\r\n",
        s.key, s.from.0, s.from.1, s.to, s.subject, s.text
    )
    .into_bytes()
}

fn strings(path: &[&str]) -> Vec<String> {
    path.iter().map(|s| (*s).to_owned()).collect()
}

/// The paths of the folders a mail lies in, sorted.
fn lies_in(store: &mut dyn MailStore, handle: &str) -> Vec<String> {
    let folders = store.get(handle).expect("the mail").message.folders;
    let mut paths: Vec<String> = store
        .folders()
        .expect("folders")
        .iter()
        .filter(|f| folders.contains(&f.folder.id))
        .map(|f| path_text(&f.folder.path))
        .collect();
    paths.sort();
    paths
}

/// The handles of the mails marked to be notified of; with `unread`, only those not read.
fn marked(store: &mut dyn MailStore, unread: bool) -> Vec<String> {
    let query = Query {
        notify: true,
        unread,
        everywhere: true,
        ..Query::default()
    };
    let found = store.search(&query, 0, 10).expect("the marked");
    assert_eq!(found.total, found.items.len());
    found.items.into_iter().map(|h| h.handle).collect()
}

fn paths(store: &mut dyn MailStore) -> Vec<String> {
    let mut all: Vec<String> = store
        .folders()
        .expect("folders")
        .iter()
        .map(|f| path_text(&f.folder.path))
        .collect();
    all.sort();
    all
}

fn role_path(store: &mut dyn MailStore, role: FolderRole) -> Vec<String> {
    let all = store.folders().expect("folders");
    let folder = all
        .into_iter()
        .find(|f| f.folder.role.as_ref().and_then(|r| r.known()) == Some(&role));
    folder.expect("the folder of this role").folder.path
}

fn seen(store: &mut dyn MailStore, handle: &str) -> bool {
    let flags = store.get(handle).expect("the mail").message.flags;
    flags.iter().any(|f| f.known() == Some(&Flag::Seen))
}

fn kind<T: std::fmt::Debug>(result: Result<T>) -> ErrorKind {
    result.expect_err("a refusal").kind()
}

fn handle_of(store: &mut dyn MailStore, subject: &str) -> String {
    let all = Query {
        everywhere: true,
        ..Query::default()
    };
    let found = store.search(&all, 0, 100).expect("a search").items;
    let hit = found.into_iter().find(|h| h.message.subject == subject);
    hit.expect("the mail of that subject").handle
}

fn count(store: &mut dyn MailStore) -> usize {
    let all = Query {
        everywhere: true,
        ..Query::default()
    };
    store.search(&all, 0, 100).expect("a search").total
}

/// Panics at the first thing that differs. The store holds [`super::mails`] and their bytes, and
/// has an inbox, junk and a trash; `other` names a second, empty mailbox of the same sign-in with
/// junk and a trash of the same names, and `there` lists all that lies in it. The store is left changed.
pub fn check<S: MailEdit>(store: &mut S, other: &str, mut there: impl FnMut(&mut S) -> Vec<Hit>) {
    let start = store.arrivals(None).expect("the state");
    assert!(start.handles.is_empty());
    let nothing = store.arrivals(Some(&start.state)).expect("no change");
    assert!(nothing.handles.is_empty());

    let hello = handle_of(store, "Hello");
    let inbox = path_text(&role_path(store, FolderRole::Inbox));
    let all = count(store);

    let original = store.original(&hello).expect("the bytes");
    assert_eq!(
        original.sha256,
        <[u8; 32]>::from(Sha256::digest(&original.bytes))
    );
    let text = String::from_utf8_lossy(&original.bytes);
    assert!(text.contains("Subject: Hello") && text.contains("Greetings from the workshop."));

    // the inbox is the only folder: the mail stays there
    assert_eq!(kind(store.in_inbox(&hello, false)), ErrorKind::NotAllowed);
    assert_eq!(lies_in(store, &hello), [inbox.as_str()]);

    let filed = store
        .file(&hello, &strings(&["Shops", "Ebay"]))
        .expect("filed");
    assert_eq!((filed.made, filed.added), (2, true));
    assert_eq!(filed.path, strings(&["Shops", "Ebay"]));
    let after = store.arrivals(Some(&start.state)).expect("the changes");
    assert!(after.handles.contains(&hello), "a move is a change");

    // again, and in other letters: nothing is made, nothing changes
    let state = store.arrivals(None).expect("the state").state;
    for path in [["Shops", "Ebay"], ["shops", "EBAY"]] {
        let again = store.file(&hello, &strings(&path)).expect("filed again");
        assert_eq!((again.made, again.added), (0, false));
        assert_eq!(again.path, strings(&["Shops", "Ebay"]));
    }
    assert_eq!(
        store.in_inbox(&hello, true).expect("there"),
        Outcome::Unchanged
    );
    assert_eq!(store.seen(&hello, true).expect("read"), Outcome::Unchanged);
    let unchanged = store.arrivals(Some(&state)).expect("no change");
    assert!(unchanged.handles.is_empty(), "done twice changed something");
    assert_eq!(
        paths(store)
            .iter()
            .filter(|p| p.to_lowercase() == "shops/ebay")
            .count(),
        1
    );
    // a level more below what exists is the only one made
    let below = store
        .file(&hello, &strings(&["SHOPS", "ebay", "de"]))
        .expect("filed below");
    assert_eq!((below.made, below.added), (1, true));
    assert_eq!(below.path, strings(&["Shops", "Ebay", "de"]));

    assert_eq!(
        store.in_inbox(&hello, false).expect("out"),
        Outcome::Changed
    );
    assert_eq!(
        store.in_inbox(&hello, false).expect("out"),
        Outcome::Unchanged
    );
    assert_eq!(lies_in(store, &hello), ["Shops/Ebay", "Shops/Ebay/de"]);
    assert_eq!(
        store.in_inbox(&hello, true).expect("back"),
        Outcome::Changed
    );

    assert_eq!(store.seen(&hello, false).expect("unread"), Outcome::Changed);
    assert_eq!(
        store.seen(&hello, false).expect("unread"),
        Outcome::Unchanged
    );
    assert!(!seen(store, &hello));
    assert_eq!(store.seen(&hello, true).expect("read"), Outcome::Changed);
    assert!(seen(store, &hello));

    // the mark to notify of, and what is asked for with it: marked and not read
    assert!(marked(store, false).is_empty());
    assert_eq!(
        store.notify(&hello, false).expect("none"),
        Outcome::Unchanged
    );
    assert_eq!(store.notify(&hello, true).expect("mark"), Outcome::Changed);
    assert_eq!(
        store.notify(&hello, true).expect("mark"),
        Outcome::Unchanged
    );
    assert_eq!(marked(store, false), std::slice::from_ref(&hello));
    let flags = store.get(&hello).expect("the mail").message.flags;
    assert!(flags.contains(&Flag::Notify.into()));
    assert!(marked(store, true).is_empty(), "it is read");
    assert_eq!(store.seen(&hello, false).expect("unread"), Outcome::Changed);
    assert_eq!(marked(store, true), std::slice::from_ref(&hello));
    assert_eq!(store.notify(&hello, false).expect("done"), Outcome::Changed);
    assert!(marked(store, false).is_empty());
    assert!(!seen(store, &hello), "the read mark is not touched");
    assert_eq!(store.seen(&hello, true).expect("read"), Outcome::Changed);

    // what must not be a folder, and the folders the server empties
    let folders = paths(store);
    let places = lies_in(store, &hello);
    let mut refused = vec![
        vec![],
        strings(&[""]),
        strings(&["a", ""]),
        strings(&[" x"]),
        strings(&["x "]),
        strings(&["a\nb"]),
    ];
    for role in [FolderRole::Junk, FolderRole::Trash] {
        let mut path = role_path(store, role);
        refused.push(path.clone());
        refused.push(path.iter().map(|l| l.to_uppercase()).collect());
        path.push("below".into());
        refused.push(path);
    }
    for path in refused {
        assert_eq!(
            kind(store.file(&hello, &path)),
            ErrorKind::NotAllowed,
            "{path:?}"
        );
        assert_eq!(
            kind(store.hand_to(&hello, other, &path)),
            ErrorKind::NotAllowed
        );
    }
    assert_eq!((paths(store), lies_in(store, &hello)), (folders, places));
    assert!(there(store).is_empty());

    // its own mailbox is not another one
    assert_eq!(
        kind(store.hand_to(&hello, OWNER, &strings(&["a"]))),
        ErrorKind::NotAllowed
    );

    // a mailbox that is not of this sign-in
    assert!(
        store
            .hand_to(&hello, "nobody@example.test", &strings(&["a"]))
            .is_err()
    );
    assert_eq!(count(store), all);

    let quote = handle_of(store, "Quote for the parts");
    let trash = path_text(&role_path(store, FolderRole::Trash));
    let path = strings(&["From", "One"]);
    let handed = store.hand_to(&quote, other, &path).expect("handed over");
    assert_eq!((handed.copied, handed.trashed), (true, true));
    assert_eq!(lies_in(store, &quote), [trash.as_str()]);
    let held = there(store);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].handle, handed.handle);
    assert_eq!(held[0].message.subject, "Quote for the parts");
    // the copy is a mail of the other account, with ids of that account
    let mine = store.get(&quote).expect("the mail").message;
    assert_ne!(held[0].message.id, mine.id);
    assert_ne!(held[0].message.owner, mine.owner);
    assert_ne!(held[0].message.thread, mine.thread);
    let again = store
        .hand_to(&quote, other, &path)
        .expect("handed over again");
    assert_eq!((again.copied, again.trashed), (false, false));
    assert_eq!(again.handle, handed.handle);
    assert_eq!(there(store).len(), 1);

    // what lies in the trash is left there: neither filed nor brought back, and no folder is made
    let folders = paths(store);
    for refused in [
        kind(store.file(&quote, &strings(&["Never"]))),
        kind(store.in_inbox(&quote, true)),
        kind(store.in_inbox(&quote, false)),
    ] {
        assert_eq!(refused, ErrorKind::Discarded);
    }
    assert_eq!(lies_in(store, &quote), [trash.as_str()]);
    assert_eq!(paths(store), folders);

    // every mail, junk and trash too, and a state from which nothing is missing
    let whole = store.rescan().expect("all");
    assert_eq!(whole.handles.len(), all);
    assert!(whole.handles.contains(&quote));
    assert!(
        store
            .arrivals(Some(&whole.state))
            .expect("none")
            .handles
            .is_empty()
    );

    let lost = "zzzzzzzz";
    let some = strings(&["a"]);
    assert_eq!(kind(store.original(lost)), ErrorKind::NoMessage);
    assert_eq!(kind(store.file(lost, &some)), ErrorKind::NoMessage);
    assert_eq!(kind(store.in_inbox(lost, true)), ErrorKind::NoMessage);
    assert_eq!(kind(store.seen(lost, true)), ErrorKind::NoMessage);
    assert_eq!(kind(store.notify(lost, true)), ErrorKind::NoMessage);
    assert_eq!(
        kind(store.hand_to(lost, other, &some)),
        ErrorKind::NoMessage
    );
    // an id is not a handle: copies share it
    let id = store.get(&hello).expect("the mail").message.id.to_string();
    assert_eq!(kind(store.seen(&id, false)), ErrorKind::NoMessage);

    assert_eq!(
        kind(store.arrivals(Some("no such state"))),
        ErrorKind::UnknownState
    );
    // nothing was deleted
    assert_eq!(count(store), all, "{OWNER}");
}

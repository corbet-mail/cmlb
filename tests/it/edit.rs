// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing mail on a real server: the contract, what a done operation leaves alone, and what the
//! header lines say of a delivered mail.

use crate::fill::fill;
use crate::front::{Then, fronted, replaced};
use crate::stalwart::{Server, tools, until};
use cml::noun::Proof;
use cmlb::contract::{self, OWNER};
use cmlb::*;
use cmll::{AccountId, Call, Client, Set, Value, capability, mail};
use serde_json::{Map, json};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const TEAM: &str = "team@example.test";
const FULL: &str = "full@example.test";

fn strings(path: &[&str]) -> Vec<String> {
    path.iter().map(|s| (*s).to_owned()).collect()
}

fn everything() -> Query {
    Query {
        everywhere: true,
        ..Query::default()
    }
}

fn reading(server: &Server, account: &str) -> Jmap {
    Jmap::connect(&server.login("one"), account).unwrap()
}

fn editing(server: &Server) -> Jmap {
    Jmap::connect_for_editing(&server.login("one"), OWNER).unwrap()
}

/// The server's states and counts: what any write would move.
fn states(client: &Client, a: &AccountId) -> Vec<String> {
    ["Mailbox", "Email"]
        .iter()
        .map(|object| client.get(a, object, &[], &["id"]).unwrap().state)
        .collect()
}

fn subject(store: &mut Jmap, subject: &str) -> Hit {
    let found = store.search(&everything(), 0, 100).unwrap().items;
    let hit = found.into_iter().find(|h| h.message.subject == subject);
    hit.expect("the mail of that subject")
}

fn role_id(client: &Client, a: &AccountId, role: &str) -> String {
    let folders = mail::folders(client, a).unwrap();
    folders.by_role(role).expect("the folder").id.clone()
}

/// Sets the folders of a mail, past the adapter.
fn lies(client: &Client, a: &AccountId, handle: &str, folders: &[&str]) {
    let all: Map<String, Value> = folders
        .iter()
        .map(|f| ((*f).to_owned(), true.into()))
        .collect();
    let mut change = Set::default();
    change
        .update
        .insert(handle.to_owned(), json!({"mailboxIds": all}));
    let done = client.set(a, "Email", change).unwrap();
    assert!(done.complete(), "{:?}", done.not_updated);
}

#[test]
fn jmap_keeps_the_editing_contract() {
    let Some(t) = tools("jmap_keeps_the_editing_contract") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    fill(&client, &account);
    let mut store = editing(&server);
    let mut team = reading(&server, TEAM);
    contract::check_edit(&mut store, TEAM, |_| {
        team.search(&everything(), 0, 100).unwrap().items
    });

    // the copy in the other mailbox is the original, byte for byte
    let quote = subject(&mut store, "Quote for the parts");
    let mine = store.original(&quote.handle).unwrap();
    let copy = subject(&mut team, "Quote for the parts");
    let theirs = team.original(&copy.handle).unwrap();
    assert_eq!(mine, theirs);
    assert_eq!(copy.message.received_at, quote.message.received_at);

    // and the marks go with it, the one to notify of too
    let reply = subject(&mut store, "Re: Quote for the parts").handle;
    store.seen(&reply, true).unwrap();
    store.notify(&reply, true).unwrap();
    let marks = store.get(&reply).unwrap().message.flags;
    assert!(!marks.is_empty());
    let handed = store.hand_to(&reply, TEAM, &strings(&["From", "One"]));
    let there = team.get(&handed.unwrap().handle).unwrap();
    assert_eq!(there.message.flags, marks);

    // what is done already is not written again
    let hello = subject(&mut store, "Hello").handle;
    let team_id = client.account(TEAM).unwrap();
    store.file(&hello, &strings(&["Kept", "Here"])).unwrap();
    store
        .hand_to(&quote.handle, TEAM, &strings(&["From", "One"]))
        .unwrap();
    let before = (states(&client, &account), states(&client, &team_id));
    assert!(
        !store
            .file(&hello, &strings(&["kept", "here"]))
            .unwrap()
            .added
    );
    assert_eq!(store.in_inbox(&hello, true).unwrap(), Outcome::Unchanged);
    assert_eq!(store.seen(&hello, true).unwrap(), Outcome::Unchanged);
    assert_eq!(store.notify(&hello, false).unwrap(), Outcome::Unchanged);
    let again = store.hand_to(&quote.handle, TEAM, &strings(&["From", "One"]));
    assert!(!again.unwrap().copied);
    assert_eq!(
        (states(&client, &account), states(&client, &team_id)),
        before
    );
    // folders that were made are subscribed, so that a mail program shows them
    let made = client
        .get_all(&account, "Mailbox", &["name", "isSubscribed"])
        .unwrap();
    for name in ["Kept", "Here", "Shops", "Ebay"] {
        let folder = made.list.iter().find(|f| f["name"] == name).unwrap();
        assert_eq!(folder["isSubscribed"], true, "{name}");
    }

    // a reading adapter changes nothing and says why
    let mut read_only = reading(&server, OWNER);
    let before = states(&client, &account);
    for refused in [
        read_only.file(&hello, &strings(&["a"])).unwrap_err(),
        read_only.seen(&hello, false).unwrap_err(),
        read_only.notify(&hello, true).unwrap_err(),
        read_only.in_inbox(&hello, false).unwrap_err(),
    ] {
        assert_eq!(refused.kind(), ErrorKind::NotAllowed);
    }
    assert!(read_only.hand_to(&hello, TEAM, &strings(&["a"])).is_err());
    assert_eq!(states(&client, &account), before);
    // but reads what has no writing in it
    assert!(read_only.original(&hello).is_ok());
    assert!(read_only.arrivals(None).is_ok());

    // the server's own word for "there is no such state", and states it would answer from elsewhere
    for state in ["n o", "saaaaaaaab", "sazzzzzz", "szzzzzzzzzzzz"] {
        let refused = store.arrivals(Some(state)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::UnknownState, "{state}");
    }
    assert!(
        store
            .hand_to(&hello, OWNER, &strings(&["a"]))
            .unwrap_err()
            .kind()
            == ErrorKind::NotAllowed
    );
}

#[test]
fn jmap_keeps_the_original_when_the_copy_cannot_be_made() {
    let Some(t) = tools("jmap_keeps_the_original_when_the_copy_cannot_be_made") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    fill(&client, &account);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello");
    let refused = store.hand_to(&hello.handle, FULL, &strings(&["From", "One"]));
    let refused = refused.expect_err("there is no room in that mailbox");
    assert_eq!(refused.kind(), ErrorKind::Other);
    assert_eq!(
        store.get(&hello.handle).unwrap().message.folders,
        hello.message.folders
    );
    let mut full = reading(&server, FULL);
    assert_eq!(full.search(&everything(), 0, 10).unwrap().total, 0);
}

/// The first mail of that subject in the mailbox, or none.
fn of(store: &mut Jmap, subject: &str) -> Vec<Hit> {
    let found = store.search(&everything(), 0, 100).unwrap().items;
    found
        .into_iter()
        .filter(|h| h.message.subject == subject)
        .collect()
}

/// The keywords of a mail.
fn keywords(client: &Client, a: &AccountId, handle: &str) -> Value {
    let all = client
        .get(a, "Email", &[handle.to_owned()], &["keywords"])
        .unwrap();
    all.list[0]["keywords"].clone()
}

fn set_keyword(client: &Client, a: &AccountId, handle: &str, keyword: &str) {
    let mut change = Set::default();
    let patch = Map::from_iter([(format!("keywords/{keyword}"), true.into())]);
    change.update.insert(handle.to_owned(), patch.into());
    assert!(client.set(a, "Email", change).unwrap().complete());
}

/// The server, its mail, and what a test of `hand_to` needs of both accounts.
struct Pair {
    client: Client,
    own: AccountId,
    team: AccountId,
    /// `inbox`, `trash` and `junk` of the own mailbox, and of the other.
    mine: [String; 3],
    theirs: [String; 3],
}

fn pair(server: &Server) -> Pair {
    let client = server.client("one");
    let own = client.account(OWNER).unwrap();
    let team = client.account(TEAM).unwrap();
    fill(&client, &own);
    let roles = |a: &AccountId| ["inbox", "trash", "junk"].map(|r| role_id(&client, a, r));
    let (mine, theirs) = (roles(&own), roles(&team));
    Pair {
        client,
        own,
        team,
        mine,
        theirs,
    }
}

#[test]
fn jmap_takes_no_copy_for_one_that_the_server_would_remove() {
    let Some(t) = tools("jmap_takes_no_copy_for_one_that_the_server_would_remove") else {
        return;
    };
    let server = Server::start(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let mut team = reading(&server, TEAM);
    let path = strings(&["From", "One"]);
    let hello = subject(&mut store, "Hello").handle;
    let first = store.hand_to(&hello, TEAM, &path).unwrap();

    // what is left of a copy when it also lies in the trash or junk, or is marked for removal
    let mut copy = first.handle;
    for spoil in ["trash", "junk", "deleted"] {
        match spoil {
            "trash" => lies(&p.client, &p.team, &copy, &[&p.theirs[0], &p.theirs[1]]),
            "junk" => lies(&p.client, &p.team, &copy, &[&p.theirs[2]]),
            _ => set_keyword(&p.client, &p.team, &copy, "$deleted"),
        }
        // the original in the inbox, and in the trash as it is after the run before
        for lies_in in [&p.mine[0], &p.mine[1]] {
            lies(&p.client, &p.own, &hello, &[lies_in]);
            let handed = store.hand_to(&hello, TEAM, &path).unwrap();
            if lies_in == &p.mine[0] {
                assert_eq!((handed.copied, handed.trashed), (true, true), "{spoil}");
                assert_ne!(handed.handle, copy, "{spoil}");
                copy = handed.handle;
                continue;
            }
            // what is handed over from the trash finds the good copy, and makes none
            assert_eq!((handed.copied, handed.trashed), (false, false), "{spoil}");
            assert_eq!(handed.handle, copy, "{spoil}");
        }
    }
    // also from the trash a bad copy does not do
    lies(&p.client, &p.team, &copy, &[&p.theirs[2]]);
    let handed = store.hand_to(&hello, TEAM, &path).unwrap();
    assert_eq!((handed.copied, handed.trashed), (true, false));
    assert_eq!(team.get(&handed.handle).unwrap().message.folders.len(), 1);

    // the mark for removal is not copied
    let quote = subject(&mut store, "Quote for the parts").handle;
    set_keyword(&p.client, &p.own, &quote, "$deleted");
    let handed = store.hand_to(&quote, TEAM, &path).unwrap();
    assert_eq!(
        keywords(&p.client, &p.team, &handed.handle)["$deleted"],
        Value::Null
    );
}

#[test]
fn jmap_leaves_a_mail_in_the_trash_or_junk_where_it_is() {
    let Some(t) = tools("jmap_leaves_a_mail_in_the_trash_or_junk_where_it_is") else {
        return;
    };
    let server = Server::start(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello").handle;
    let [inbox, trash, junk] = p.mine.clone();
    for gone in [&trash, &junk] {
        for held in [vec![&inbox, gone], vec![gone]] {
            let held: Vec<&str> = held.iter().map(|f| f.as_str()).collect();
            lies(&p.client, &p.own, &hello, &held);
            let before = states(&p.client, &p.own);
            for refused in [
                store.in_inbox(&hello, false).unwrap_err(),
                store.in_inbox(&hello, true).unwrap_err(),
                store.file(&hello, &strings(&["Keep"])).unwrap_err(),
            ] {
                assert_eq!(refused.kind(), ErrorKind::Discarded);
            }
            // nothing was written, and no folder made
            assert_eq!(states(&p.client, &p.own), before);
        }
    }
}

#[test]
fn jmap_keeps_the_original_when_the_copy_differs() {
    let Some(t) = tools("jmap_keeps_the_original_when_the_copy_differs") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let mut team = reading(&server, TEAM);
    let hello = subject(&mut store, "Hello");
    let path = strings(&["From", "One"]);

    // the server says of the copy that it holds other bytes
    let theirs = format!("\"accountId\":\"{}\"", p.team.as_str());
    let altered = Arc::new(Mutex::new(false));
    let seen = altered.clone();
    front.on(move |_, body| {
        let text = String::from_utf8_lossy(body);
        if !(text.contains("\"Blob/get\"") && text.contains(&theirs)) {
            return Then::Pass;
        }
        *seen.lock().unwrap() = true;
        Then::Answered(Box::new(|answer| {
            let text = String::from_utf8(answer).unwrap();
            let at = text.find("\"digest:sha-256\":\"").unwrap() + 18;
            let other = if &text[at..=at] == "A" { "B" } else { "A" };
            format!("{}{other}{}", &text[..at], &text[at + 1..]).into_bytes()
        }))
    });
    let refused = store.hand_to(&hello.handle, TEAM, &path).unwrap_err();
    assert!(*altered.lock().unwrap());
    assert_eq!(refused.kind(), ErrorKind::Altered);
    front.off();
    assert_eq!(
        store.get(&hello.handle).unwrap().message.folders,
        hello.message.folders
    );
    // the copy that differs lies in the trash there, where it is taken for nothing
    let [copy] = <[Hit; 1]>::try_from(of(&mut team, "Hello")).unwrap();
    let held = p.client.get(
        &p.team,
        "Email",
        std::slice::from_ref(&copy.handle),
        &["mailboxIds"],
    );
    assert_eq!(
        held.unwrap().list[0]["mailboxIds"],
        json!({p.theirs[1].as_str(): true})
    );
}

#[test]
fn jmap_does_not_copy_what_it_has_not_read_right() {
    let Some(t) = tools("jmap_does_not_copy_what_it_has_not_read_right") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let download = format!("GET /jmap/download/{}/", p.own.as_str());
    // a server with the digests of RFC 9404, and one without: then the mail is read twice
    for without in [false, true] {
        let spoiled = Arc::new(AtomicUsize::new(0));
        let (seen, download) = (spoiled.clone(), download.clone());
        front.on(move |line, _| {
            if line.starts_with(&download) {
                if seen.fetch_add(1, Ordering::SeqCst) > 0 {
                    return Then::Pass;
                }
                return Then::Answered(Box::new(|b| replaced(&b, "Subject:", "Subjecu:")));
            }
            if without && line.starts_with("GET ") {
                return Then::Answered(Box::new(|b| {
                    replaced(&b, "urn:ietf:params:jmap:blob", "urn:example:none")
                }));
            }
            Then::Pass
        });
        // signs in while the front stands, so the session is the one it gives
        let mut store = editing(&server);
        let hello = subject(&mut store, "Hello").handle;
        let refused = store.hand_to(&hello, TEAM, &strings(&["From", "One"]));
        assert!(
            refused.unwrap_err().to_string().contains("twice"),
            "{without}"
        );
        assert_eq!(spoiled.load(Ordering::SeqCst), if without { 2 } else { 1 });
        assert!(of(&mut reading(&server, TEAM), "Hello").is_empty());
        assert!(store.original(&hello).is_ok());
    }
}

#[test]
fn jmap_says_when_it_cannot_tell_whether_a_change_was_made() {
    let Some(t) = tools("jmap_says_when_it_cannot_tell_whether_a_change_was_made") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello").handle;
    // one request of this method is not answered
    let lose = |method: &'static str, account: &AccountId, sent: bool| {
        let account = format!("\"accountId\":\"{}\"", account.as_str());
        let mut done = false;
        front.on(move |_, body| {
            let text = String::from_utf8_lossy(body);
            if done || !(text.contains(method) && text.contains(&account)) {
                return Then::Pass;
            }
            done = true;
            if sent { Then::Unanswered } else { Then::Unsent }
        });
    };

    // not made, and no way to know it from the failure alone
    lose("\"Email/set\"", &p.own, false);
    let refused = store.seen(&hello, false).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Unclear);

    // made, the answer lost: one look shows it
    lose("\"Email/set\"", &p.own, true);
    assert_eq!(store.seen(&hello, false).unwrap(), Outcome::Changed);
    lose("\"Mailbox/set\"", &p.own, true);
    let filed = store.file(&hello, &strings(&["Lost", "Answer"])).unwrap();
    assert_eq!((filed.made, filed.added), (2, true));
    lose("\"Email/import\"", &p.team, true);
    let path = strings(&["From", "One"]);
    let handed = store.hand_to(&hello, TEAM, &path).unwrap();
    assert_eq!((handed.copied, handed.trashed), (true, true));
    assert_eq!(of(&mut reading(&server, TEAM), "Hello").len(), 1);

    // and the move of the original into the trash
    lies(&p.client, &p.own, &hello, &[&p.mine[0]]);
    lose("\"Email/set\"", &p.own, true);
    let handed = store.hand_to(&hello, TEAM, &path).unwrap();
    assert_eq!((handed.copied, handed.trashed), (false, true));
}

#[test]
fn jmap_decides_again_when_somebody_else_was_quicker() {
    let Some(t) = tools("jmap_decides_again_when_somebody_else_was_quicker") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello").handle;
    let [inbox, trash, _] = p.mine.clone();

    // between the decision and the write, somebody else does something: once
    let first = |method: &'static str, account: &AccountId, act: Box<dyn FnOnce() + Send>| {
        let account = format!("\"accountId\":\"{}\"", account.as_str());
        let mut act = Some(act);
        front.on(move |_, body| {
            let text = String::from_utf8_lossy(body);
            if text.contains(method)
                && text.contains(&account)
                && let Some(act) = act.take()
            {
                act();
            }
            Then::Pass
        });
    };

    // the folder that kept the mail becomes the trash: the inbox is not taken from it
    store.file(&hello, &strings(&["Keep"])).unwrap();
    {
        let (client, own, hello, folders) = (
            server.client("one"),
            p.own.clone(),
            hello.clone(),
            [inbox.clone(), trash.clone()],
        );
        first(
            "\"Email/set\"",
            &p.own,
            Box::new(move || lies(&client, &own, &hello, &[&folders[0], &folders[1]])),
        );
    }
    let refused = store.in_inbox(&hello, false).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Discarded);
    assert_eq!(store.get(&hello).unwrap().message.folders.len(), 2);
    lies(&p.client, &p.own, &hello, &[&inbox]);

    // somebody else hands the same mail over in between: one copy, not two
    let path = strings(&["From", "One"]);
    {
        let (login, hello, path) = (server.login("one"), hello.clone(), path.clone());
        first(
            "\"Email/import\"",
            &p.team,
            Box::new(move || {
                let mut other = Jmap::connect_for_editing(&login, OWNER).unwrap();
                other.hand_to(&hello, TEAM, &path).unwrap();
            }),
        );
    }
    let handed = store.hand_to(&hello, TEAM, &path).unwrap();
    assert_eq!((handed.copied, handed.trashed), (false, false));
    let mut team = reading(&server, TEAM);
    assert_eq!(of(&mut team, "Hello").len(), 1);

    // the copy is thrown away just before the original goes: the original comes back
    lies(&p.client, &p.own, &hello, &[&inbox]);
    let before = store.get(&hello).unwrap().message.folders;
    {
        let (client, team, copy, bin) = (
            server.client("one"),
            p.team.clone(),
            handed.handle.clone(),
            p.theirs[1].clone(),
        );
        first(
            "\"Email/set\"",
            &p.own,
            Box::new(move || lies(&client, &team, &copy, &[&bin])),
        );
    }
    let refused = store.hand_to(&hello, TEAM, &path).unwrap_err();
    assert_eq!(refused.kind(), ErrorKind::Contended);
    front.off();
    assert_eq!(store.get(&hello).unwrap().message.folders, before);

    // the same mail handed over from both sides at once stays on one of them
    let quote = subject(&mut store, "Quote for the parts").handle;
    let copy = store.hand_to(&quote, TEAM, &path).unwrap().handle;
    lies(&p.client, &p.own, &quote, &[&inbox]);
    {
        let (login, copy) = (server.login("one"), copy.clone());
        first(
            "\"Email/set\"",
            &p.own,
            Box::new(move || {
                let mut other = Jmap::connect_for_editing(&login, TEAM).unwrap();
                other.hand_to(&copy, OWNER, &strings(&["Back"])).unwrap();
            }),
        );
    }
    let mine = store.hand_to(&quote, TEAM, &path);
    front.off();
    assert_eq!(mine.unwrap_err().kind(), ErrorKind::Contended);
    let lasting = |store: &mut Jmap, handle: &str| {
        let folders = store.get(handle).unwrap().message.folders;
        let all = store.folders().unwrap();
        all.iter()
            .filter(|f| folders.contains(&f.folder.id))
            .all(|f| f.folder.path != ["Deleted Items"])
    };
    assert!(lasting(&mut store, &quote), "the original came back");
    assert!(!lasting(&mut team, &copy));
}

/// A mail as an entrance hands it on: its `Received` line and its note on top of what the sender
/// wrote.
fn entered(key: &str, note: &str, from: &str, more: &str) -> Vec<u8> {
    format!(
        "Received: from out.sender.test by mx.entrance.test\r\n\
         ARC-Seal: i=1; a=rsa-sha256; d=entrance.test; s=x; cv=none; b=AA==\r\n\
         ARC-Authentication-Results: {note}\r\n\
         {more}From: {from}\r\nTo: list@sender.test\r\nSubject: {key}\r\n\
         Message-ID: <{key}@sender.test>\r\n\r\nbody\r\n"
    )
    .into_bytes()
}

#[test]
fn jmap_says_where_a_delivered_mail_was_sent_and_who_proved_its_sender() {
    let Some(t) = tools("jmap_says_where_a_delivered_mail_was_sent_and_who_proved_its_sender")
    else {
        return;
    };
    let server = Server::start(&t, "");
    let good = "i=1; mx.entrance.test;\r\n\tdkim=pass header.d=sender.test header.s=x;\r\n\tdmarc=pass header.from=sender.test";
    let forged = "Delivered-To: forged+trash@example.test\r\n\
                  X-Original-To: forged+trash@example.test\r\n\
                  ARC-Authentication-Results: i=9; mx.entrance.test; dmarc=pass\r\n";
    let mut store = editing(&server);
    let state = store.arrivals(None).unwrap().state;
    server.deliver(
        "one+Shop+eu@example.test",
        &entered("tagged", good, "A <a@sender.test>", forged),
    );
    server.deliver(
        "one@example.test",
        &entered(
            "root",
            "i=1; mx.other.test; dmarc=pass",
            "a@sender.test",
            forged,
        ),
    );
    server.deliver(
        "one@example.test",
        &entered(
            "failed",
            "i=1; mx.entrance.test; dmarc=fail; spf=pass smtp.mailfrom=bounce@other.test",
            "a@sender.test",
            "",
        ),
    );
    // two `From` lines: which one the mail is from cannot be told
    server.deliver(
        "one@example.test",
        // the last one is the proven domain: what a reader of `from` alone would take
        &entered("two", good, "a@sender.test", "From: b@other.test\r\n"),
    );
    until("the four mails are there", || {
        store.search(&everything(), 0, 10).unwrap().total == 4
    });
    let mut came = store.arrivals(Some(&state)).unwrap().handles;
    came.sort();
    let mut all: Vec<String> = store
        .search(&everything(), 0, 10)
        .unwrap()
        .items
        .iter()
        .map(|h| h.handle.clone())
        .collect();
    all.sort();
    assert_eq!(came, all, "arrivals lists what came");

    let mut store = reading(&server, OWNER).with_entrance("mx.entrance.test");
    let sent = |h: &Hit| {
        h.message
            .sent_to
            .as_ref()
            .map(|a| (a.as_str().to_owned(), a.tags().join("/")))
    };
    let tagged = subject(&mut store, "tagged");
    assert_eq!(
        sent(&tagged),
        Some(("one+shop+eu@example.test".into(), "shop/eu".into())),
        "the server's Delivered-To alone would lose the tags"
    );
    assert_eq!(
        tagged.message.proof,
        Proof::Proven {
            by: "dmarc".into(),
            domain: "sender.test".into()
        }
    );
    let root = subject(&mut store, "root");
    assert_eq!(sent(&root), Some((OWNER.into(), String::new())));
    assert_eq!(root.message.proof, Proof::Unknown);
    assert_eq!(subject(&mut store, "failed").message.proof, Proof::Failed);
    assert_eq!(subject(&mut store, "two").message.proof, Proof::Failed);
    // without the setting nothing is proven
    let tagged = subject(&mut reading(&server, OWNER), "tagged");
    assert_eq!(tagged.message.proof, Proof::Unknown);

    // the bytes are those the server holds, its own lines and the entrance's among them
    let original = store.original(&tagged.handle).unwrap();
    assert_eq!(original.bytes.len() as u64, tagged.message.size);
    assert_eq!(
        original.sha256,
        <[u8; 32]>::from(Sha256::digest(&original.bytes))
    );
    let text = String::from_utf8_lossy(&original.bytes);
    assert!(text.contains("Delivered-To: one@example.test"));
    assert!(text.contains("ARC-Authentication-Results: i=1; mx.entrance.test;"));

    // and a mail handed on keeps them
    let mut editor = editing(&server);
    let handed = editor
        .hand_to(&tagged.handle, TEAM, &strings(&["From", "One"]))
        .unwrap();
    let mut team = reading(&server, TEAM).with_entrance("mx.entrance.test");
    let there = team.get(&handed.handle).unwrap();
    assert_eq!(sent(&there).map(|s| s.1), Some("shop/eu".into()));
    assert_eq!(team.original(&handed.handle).unwrap(), original);
}

/// A mail of one part, or with a plain and an HTML version.
fn written(key: &str, plain: Option<&str>, html: Option<&str>) -> Vec<u8> {
    let part = |kind: &str, body: &str| {
        format!("Content-Type: text/{kind}; charset=utf-8\r\n\r\n{body}\r\n")
    };
    let body = match (plain, html) {
        (Some(plain), Some(html)) => format!(
            "Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\n{}--b\r\n{}--b--\r\n",
            part("plain", plain),
            part("html", html)
        ),
        (Some(plain), None) => part("plain", plain),
        (None, html) => part("html", html.unwrap_or_default()),
    };
    format!(
        "From: a@sender.test\r\nTo: one@example.test\r\nSubject: {key}\r\n\
         Message-ID: <{key}@sender.test>\r\nMIME-Version: 1.0\r\n{body}"
    )
    .into_bytes()
}

#[test]
fn jmap_says_whether_a_mail_holds_a_link() {
    let Some(t) = tools("jmap_says_whether_a_mail_holds_a_link") else {
        return;
    };
    let server = Server::start(&t, "");
    let button = "<div style=\"font-size:0\"><a href=\"https://sender.test/in?k=1\"><img src=\"cid:b\"></a></div>";
    let cases = [
        ("button", None, Some(button), true),
        (
            "beside plain",
            Some("Press the button."),
            Some(button),
            true,
        ),
        (
            "written out",
            Some("Go to https://sender.test/in"),
            None,
            true,
        ),
        (
            "not shown",
            None,
            Some("<p style=\"display:none\"><a href=\"https://sender.test\">x</a></p>hi"),
            false,
        ),
        (
            "to a mailbox",
            Some("Write."),
            Some("<a href=\"mailto:a@sender.test\">write</a>"),
            false,
        ),
        ("none", Some("Your code is 1234."), None, false),
    ];
    for (key, plain, html, _) in cases {
        server.deliver(OWNER, &written(key, plain, html));
    }
    let mut store = reading(&server, OWNER);
    until("the mails are there", || {
        store.search(&everything(), 0, 10).unwrap().total == cases.len()
    });
    let handles: Vec<String> = cases
        .iter()
        .map(|(key, ..)| subject(&mut store, key).handle)
        .collect();
    let texts = store.texts(&handles).unwrap();
    for ((key, _, _, link), (text, handle)) in cases.iter().zip(texts.iter().zip(&handles)) {
        let text = text.as_ref().expect("a text");
        assert_eq!(text.link, *link, "{key}");
        let full = store.full_text(handle).unwrap().expect("a text");
        assert_eq!(full.link, *link, "{key}");
        assert!(!text.text.contains("k=1"), "{key}: no address is given");
    }
    // the text is still the plain version
    assert_eq!(texts[1].as_ref().unwrap().text.trim(), "Press the button.");
}

#[test]
fn jmap_gives_up_on_a_mail_it_cannot_carry_over_unchanged() {
    let Some(t) = tools("jmap_gives_up_on_a_mail_it_cannot_carry_over_unchanged") else {
        return;
    };
    let server = Server::start(&t, "");
    // lines that end in LF alone, as old mails have them
    server.deliver(
        OWNER,
        b"Received: by relay.sender.test\r\nFrom: a@sender.test\nSubject: bare\n\nline one\nline two\n",
    );
    let mut store = editing(&server);
    until("the mail is there", || !of(&mut store, "bare").is_empty());
    let mail = subject(&mut store, "bare");
    let before = store.original(&mail.handle).unwrap();
    assert!(before.bytes.windows(9).any(|w| w == b"line one\n"));

    // Stalwart up to 1.2 stores what it is given; later ones make CRLF of a bare LF
    let version = std::process::Command::new(&t.stalwart)
        .arg("--version")
        .output()
        .unwrap();
    let keeps = String::from_utf8_lossy(&version.stdout).contains("1.2.");
    let handed = store.hand_to(&mail.handle, TEAM, &strings(&["From", "One"]));
    let mut team = reading(&server, TEAM);
    if keeps {
        let there = handed.unwrap();
        assert_eq!(team.original(&there.handle).unwrap(), before);
    } else {
        assert_eq!(handed.unwrap_err().kind(), ErrorKind::Altered);
        assert_eq!(
            store.get(&mail.handle).unwrap().message.folders,
            mail.message.folders
        );
        // the changed copy lies in the trash there, and nowhere else
        let client = server.client("one");
        let account = client.account(TEAM).unwrap();
        let copies = of(&mut team, "bare");
        assert_eq!(copies.len(), 1);
        let held = client
            .get(
                &account,
                "Email",
                &[copies[0].handle.clone()],
                &["mailboxIds"],
            )
            .unwrap();
        let trash = role_id(&client, &account, "trash");
        assert_eq!(held.list[0]["mailboxIds"], json!({trash: true}));
    }
    assert_eq!(store.original(&mail.handle).unwrap(), before);
}

#[test]
fn jmap_reads_the_whole_mailbox_again_when_it_moves_meanwhile() {
    let Some(t) = tools("jmap_reads_the_whole_mailbox_again_when_it_moves_meanwhile") else {
        return;
    };
    // two ids a page, so that there are several pages
    let (server, front) = fronted(&t, r#"{"maxGetResults":2,"maxQueryResults":2}"#);
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    fill(&client, &account);
    let mut store = reading(&server, OWNER);
    let total = contract::mails().len();
    let queries = Arc::new(AtomicUsize::new(0));
    // the second page says the list has moved: once, or every time
    let moved = |always: bool| {
        let seen = queries.clone();
        seen.store(0, Ordering::SeqCst);
        front.on(move |_, body| {
            if !String::from_utf8_lossy(body).contains("\"Email/query\"") {
                return Then::Pass;
            }
            let nth = seen.fetch_add(1, Ordering::SeqCst);
            if nth == 1 || (always && nth % 2 == 1) {
                return Then::Answered(Box::new(|b| {
                    replaced(&b, "\"queryState\":\"", "\"queryState\":\"moved")
                }));
            }
            Then::Pass
        });
    };
    moved(false);
    let all = store.rescan().unwrap();
    assert_eq!(all.handles.len(), total);
    let pages = total.div_ceil(2) + 1;
    assert_eq!(queries.load(Ordering::SeqCst), 2 + pages);
    moved(true);
    assert_eq!(store.rescan().unwrap_err().kind(), ErrorKind::Contended);
    front.off();
    assert!(store.arrivals(Some(&all.state)).unwrap().handles.is_empty());
}

#[test]
fn jmap_takes_a_list_of_changes_only_whole() {
    let Some(t) = tools("jmap_takes_a_list_of_changes_only_whole") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let mut store = reading(&server, OWNER);
    let state = store.arrivals(None).unwrap().state;
    let mut editor = editing(&server);
    let hello = subject(&mut editor, "Hello").handle;
    editor.seen(&hello, false).unwrap();

    // a list that is missing is not an empty one
    for list in ["created", "updated", "destroyed"] {
        front.on(move |_, body| {
            if !String::from_utf8_lossy(body).contains("\"Email/changes\"") {
                return Then::Pass;
            }
            Then::Answered(Box::new(move |b| {
                replaced(&b, &format!("\"{list}\":"), &format!("\"{list}2\":"))
            }))
        });
        let refused = store.arrivals(Some(&state)).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::Other, "{list}");
    }

    // two states that lead to each other
    let account = p.own.as_str().to_owned();
    front.on(move |_, body| {
        let text = String::from_utf8_lossy(body);
        let Some(since) = text.split("\"sinceState\":\"").nth(1) else {
            return Then::Pass;
        };
        let since = since.split('"').next().unwrap_or_default();
        let next = if since == "a" { "b" } else { "a" };
        Then::Instead(format!(
            r#"{{"methodResponses":[["Email/changes",{{"accountId":"{account}","oldState":"{since}","newState":"{next}","hasMoreChanges":true,"created":[],"updated":[],"destroyed":[]}},"c"]],"sessionState":"0"}}"#
        ))
    });
    let refused = store.arrivals(Some(&state)).unwrap_err();
    assert!(refused.to_string().contains("circle"), "{refused}");
    front.off();
    assert_eq!(store.arrivals(Some(&state)).unwrap().handles, [hello]);
}

#[test]
fn jmap_takes_a_handle_for_one_also_when_it_looks_like_an_id() {
    let Some(t) = tools("jmap_takes_a_handle_for_one_also_when_it_looks_like_an_id") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let handle = subject(&mut reading(&server, OWNER), "Hello").handle;
    // a server whose ids are UUIDs, which JMAP allows
    const UUID: &str = "0191c7a0-1234-7abc-9def-0123456789ab";
    let (theirs, ours) = (format!("\"{handle}\""), format!("\"{UUID}\""));
    front.on(move |_, body| {
        *body = replaced(body, &ours, &theirs);
        let (theirs, ours) = (theirs.clone(), ours.clone());
        Then::Answered(Box::new(move |b| replaced(&b, &theirs, &ours)))
    });
    let mut store = reading(&server, OWNER);
    assert_eq!(subject(&mut store, "Hello").handle, UUID);
    let hit = reading(&server, OWNER).get(UUID).unwrap();
    assert_eq!(hit.message.subject, "Hello");
    // and a stable id is still found
    let id = hit.message.id.to_string();
    assert_eq!(reading(&server, OWNER).get(&id).unwrap().handle, UUID);
    front.off();
    drop(p);
}

#[test]
fn jmap_takes_the_original_back_also_when_the_answer_to_its_move_is_lost() {
    let Some(t) = tools("jmap_takes_the_original_back_also_when_the_answer_to_its_move_is_lost")
    else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let mut team = reading(&server, TEAM);
    let path = strings(&["From", "One"]);
    let inbox = p.mine[0].clone();

    // the other side hands the same mail back just before the move, the answer to the move is
    // lost, and so is the look at whether it was made; `gone`: nothing gets through after it
    let cross = |hello: &str, copy: &str, gone: bool| {
        let own = format!("\"accountId\":\"{}\"", p.own.as_str());
        let (login, copy, hello) = (server.login("one"), copy.to_owned(), hello.to_owned());
        let (mut moved, mut lose) = (false, false);
        front.on(move |_, body| {
            let text = String::from_utf8_lossy(body);
            if moved {
                // a read is tried more than once: ours are lost until the other mailbox is asked
                if gone || (lose && text.contains(&own)) {
                    return Then::Unsent;
                }
                lose = false;
            }
            if !moved && text.contains("\"Email/set\"") && text.contains(&own) {
                assert!(text.contains(&hello));
                let mut other = Jmap::connect_for_editing(&login, TEAM).unwrap();
                // into the inbox, where the original lies: nothing of ours changes, so the move
                // that follows is not refused
                other.hand_to(&copy, OWNER, &strings(&["Inbox"])).unwrap();
                (moved, lose) = (true, true);
                return Then::Unanswered;
            }
            Then::Pass
        });
    };
    let lasting = |store: &mut Jmap, handle: &str| {
        let folders = store.get(handle).unwrap().message.folders;
        let all = store.folders().unwrap();
        all.iter()
            .filter(|f| folders.contains(&f.folder.id))
            .all(|f| f.folder.path != ["Deleted Items"])
    };

    // the connection is back for the look at the copy: the original is taken back
    let hello = subject(&mut store, "Hello").handle;
    let copy = store.hand_to(&hello, TEAM, &path).unwrap().handle;
    lies(&p.client, &p.own, &hello, &[&inbox]);
    let before = store.get(&hello).unwrap().message.folders;
    cross(&hello, &copy, false);
    let refused = store.hand_to(&hello, TEAM, &path).unwrap_err();
    front.off();
    assert_eq!(refused.kind(), ErrorKind::Contended);
    assert_eq!(store.get(&hello).unwrap().message.folders, before);

    // it stays away: both may lie in a trash, which is said, and the same call again repairs it
    let quote = subject(&mut store, "Quote for the parts").handle;
    let copy = store.hand_to(&quote, TEAM, &path).unwrap().handle;
    lies(&p.client, &p.own, &quote, &[&inbox]);
    cross(&quote, &copy, true);
    let refused = store.hand_to(&quote, TEAM, &path).unwrap_err();
    front.off();
    assert_eq!(refused.kind(), ErrorKind::Unclear);
    assert!(!lasting(&mut store, &quote) && !lasting(&mut team, &copy));
    let again = store.hand_to(&quote, TEAM, &path).unwrap();
    assert_eq!((again.copied, again.trashed), (true, false));
    assert!(lasting(&mut team, &again.handle));
}

#[test]
fn jmap_files_the_copy_it_finds_after_a_lost_import() {
    let Some(t) = tools("jmap_files_the_copy_it_finds_after_a_lost_import") else {
        return;
    };
    let (server, front) = fronted(&t, "");
    let p = pair(&server);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello").handle;
    let path = strings(&["From", "One"]);

    // somebody else puts a copy elsewhere meanwhile, and our own import never arrives
    let team = format!("\"accountId\":\"{}\"", p.team.as_str());
    let (login, client, own, mail, inbox) = (
        server.login("one"),
        server.client("one"),
        p.own.clone(),
        hello.clone(),
        p.mine[0].clone(),
    );
    let mut done = false;
    front.on(move |_, body| {
        let text = String::from_utf8_lossy(body);
        if done || !(text.contains("\"Email/import\"") && text.contains(&team)) {
            return Then::Pass;
        }
        done = true;
        let mut other = Jmap::connect_for_editing(&login, OWNER).unwrap();
        other
            .hand_to(&mail, TEAM, &strings(&["Elsewhere"]))
            .unwrap();
        lies(&client, &own, &mail, &[&inbox]);
        Then::Unsent
    });
    let handed = store.hand_to(&hello, TEAM, &path).unwrap();
    front.off();
    assert_eq!((handed.copied, handed.trashed), (false, true));
    let mut there = reading(&server, TEAM);
    assert_eq!(of(&mut there, "Hello").len(), 1);
    let lies_in = there.get(&handed.handle).unwrap().message.folders;
    let filed: Vec<Vec<String>> = there
        .folders()
        .unwrap()
        .into_iter()
        .filter(|f| lies_in.contains(&f.folder.id))
        .map(|f| f.folder.path)
        .collect();
    assert!(filed.contains(&path), "{filed:?}");
}

/// Brings a mail into the inbox as an importer does: no server of ours writes a line on it.
fn brought(client: &Client, a: &AccountId, raw: &str) {
    let blob = client.upload(a, "message/rfc822", raw.as_bytes()).unwrap();
    let args = json!({"accountId": a.as_str(), "emails": {"c": {
        "blobId": blob, "mailboxIds": {role_id(client, a, "inbox"): true}}}});
    let using = [capability::CORE, capability::MAIL];
    let mut answer = client
        .call(&using, &[Call::new("Email/import", args, "i")])
        .unwrap();
    let answer = answer.swap_remove(0).into_result().unwrap();
    assert!(answer["created"]["c"]["id"].is_string(), "{answer}");
}

#[test]
fn jmap_judges_a_mail_by_the_entrance_of_the_domain_it_was_delivered_to() {
    let Some(t) = tools("jmap_judges_a_mail_by_the_entrance_of_the_domain_it_was_delivered_to")
    else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    let mut store = editing(&server);
    const THEIRS: &str = "i=1; mx.example.net; dmarc=pass header.from=sender.test";
    const OURS: &str = "i=1; mx.entrance.test; dmarc=pass header.from=sender.test";
    let kept = |key: &str, to: &str, note: &str| {
        format!(
            "Delivered-To: {to}\r\nReceived: by mx.example.net\r\n\
             ARC-Authentication-Results: {note}\r\nFrom: a@sender.test\r\n\
             Subject: {key}\r\n\r\nbody\r\n"
        )
    };
    brought(&client, &account, &kept("theirs", "Me@EXAMPLE.Net", THEIRS));
    // ours counts for no mail of theirs, and theirs for no other domain
    brought(&client, &account, &kept("crossed", "me@example.net", OURS));
    brought(
        &client,
        &account,
        &kept("below", "me@sub.example.net", THEIRS),
    );
    brought(
        &client,
        &account,
        &kept("elsewhere", "me@example.org", OURS),
    );
    // sent to us with the lines of the provider written into it: our server's lines are above
    let forged =
        format!("Delivered-To: me@example.net\r\nARC-Authentication-Results: {THEIRS}\r\n");
    server.deliver(
        OWNER,
        &entered(
            "forged",
            "i=1; mx.entrance.test; dmarc=fail",
            "a@sender.test",
            &forged,
        ),
    );
    // and one that our entrance wrote nothing on
    let bare = format!("{forged}From: a@sender.test\r\nSubject: bare\r\n\r\nbody\r\n");
    server.deliver(OWNER, bare.as_bytes());
    until("the six mails are there", || {
        store.search(&everything(), 0, 10).unwrap().total == 6
    });

    let proven = || Proof::Proven {
        by: "dmarc".into(),
        domain: "sender.test".into(),
    };
    let mut store = editing(&server)
        .with_entrance("mx.entrance.test")
        .with_entrance_for("example.net", "mx.example.net")
        .unwrap();
    for (key, proof) in [
        ("theirs", proven()),
        ("crossed", Proof::Unknown),
        ("below", Proof::Unknown),
        ("elsewhere", proven()),
        ("forged", Proof::Failed),
        ("bare", Proof::Unknown),
    ] {
        assert_eq!(subject(&mut store, key).message.proof, proof, "{key}");
    }
    // without the setting, as before
    let mut plain = editing(&server).with_entrance("mx.entrance.test");
    assert_eq!(subject(&mut plain, "theirs").message.proof, Proof::Unknown);
    assert_eq!(subject(&mut plain, "crossed").message.proof, proven());

    let twice = editing(&server)
        .with_entrance_for("example.net", "mx.example.net")
        .unwrap()
        .with_entrance_for("Example.net", "mx.example.net");
    assert!(twice.is_err());
    assert!(
        editing(&server)
            .with_entrance_for("example.net", "")
            .is_err()
    );
}

// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Changing mail on a real server: the contract, what a done operation leaves alone, and what the
//! header lines say of a delivered mail.

use crate::fill::fill;
use crate::stalwart::{Server, next_port, tools, until};
use cml::noun::Proof;
use cmlb::contract::{self, OWNER};
use cmlb::*;
use cmll::{AccountId, Client, Set, Value, mail};
use serde_json::{Map, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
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

/// Stands before a server and passes all through, but gives every download whose path holds
/// `path` back with one letter changed.
fn altering(front: TcpListener, server: u16, path: Arc<Mutex<Option<String>>>) {
    std::thread::spawn(move || {
        for client in front.incoming().flatten() {
            let path = path.clone();
            std::thread::spawn(move || pass(client, server, &path));
        }
    });
}

/// One request and its answer.
fn pass(mut client: TcpStream, server: u16, path: &Mutex<Option<String>>) -> std::io::Result<()> {
    let mut from = BufReader::new(client.try_clone()?);
    let (mut head, mut length) = (String::new(), 0);
    loop {
        let mut line = String::new();
        if from.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let lower = line.to_ascii_lowercase();
        if let Some(n) = lower.strip_prefix("content-length:") {
            length = n.trim().parse().unwrap_or(0);
        }
        if line == "\r\n" {
            break;
        }
        // one request a connection, and an answer that can be read as it is
        if !lower.starts_with("connection:") && !lower.starts_with("accept-encoding:") {
            head.push_str(&line);
        }
    }
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let mut to = TcpStream::connect(("127.0.0.1", server))?;
    to.write_all(head.as_bytes())?;
    to.write_all(b"Connection: close\r\n\r\n")?;
    to.write_all(&body)?;
    let mut answer = Vec::new();
    to.read_to_end(&mut answer)?;
    let altered = path.lock().is_ok_and(|p| {
        p.as_ref()
            .is_some_and(|p| head.lines().next().is_some_and(|l| l.contains(p.as_str())))
    });
    if altered {
        let word = b"Subject:";
        if let Some(at) = answer.windows(word.len()).position(|w| w == word) {
            answer[at + 1] = b'o';
        }
    }
    client.write_all(&answer)
}

#[test]
fn jmap_keeps_the_original_when_the_copy_differs() {
    let Some(t) = tools("jmap_keeps_the_original_when_the_copy_differs") else {
        return;
    };
    // held from the first moment, so that nothing else can take it
    let (front, port) = loop {
        let port = next_port();
        if let Ok(front) = TcpListener::bind(("127.0.0.1", port)) {
            break (front, port);
        }
    };
    let server = Server::start_behind(&t, "", Some(port));
    let path = Arc::new(Mutex::new(None));
    altering(front, server.port, path.clone());
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    fill(&client, &account);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello");
    // what the other mailbox gives back is not what was sent
    let theirs = client.account(TEAM).unwrap();
    *path.lock().unwrap() = Some(format!("/download/{}/", theirs.as_str()));
    let refused = store.hand_to(&hello.handle, TEAM, &strings(&["From", "One"]));
    assert!(refused.unwrap_err().to_string().contains("not the same"));
    assert_eq!(
        store.get(&hello.handle).unwrap().message.folders,
        hello.message.folders
    );
    // the same again once it does: the mail goes
    *path.lock().unwrap() = None;
    let handed = store.hand_to(&hello.handle, TEAM, &strings(&["From", "One"]));
    let handed = handed.unwrap();
    assert_eq!((handed.copied, handed.trashed), (false, true));
}

#[test]
fn jmap_never_leaves_a_mail_to_the_trash_alone() {
    let Some(t) = tools("jmap_never_leaves_a_mail_to_the_trash_alone") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    fill(&client, &account);
    let mut store = editing(&server);
    let hello = subject(&mut store, "Hello").handle;
    let [inbox, trash, junk] = ["inbox", "trash", "junk"].map(|r| role_id(&client, &account, r));
    for gone in [&trash, &junk] {
        lies(&client, &account, &hello, &[&inbox, gone]);
        let refused = store.in_inbox(&hello, false).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::NotAllowed);
        assert_eq!(store.get(&hello).unwrap().message.folders.len(), 2);
        // into the inbox: out of what the server empties
        assert_eq!(store.in_inbox(&hello, true).unwrap(), Outcome::Changed);
        assert_eq!(store.get(&hello).unwrap().message.folders.len(), 1);
    }
    // a copy that the other mailbox has thrown away does not count as one it holds
    let path = strings(&["From", "One"]);
    let first = store.hand_to(&hello, TEAM, &path).unwrap();
    let team = client.account(TEAM).unwrap();
    let their_trash = role_id(&client, &team, "trash");
    lies(&client, &team, &first.handle, &[&their_trash]);
    store.in_inbox(&hello, true).unwrap();
    let second = store.hand_to(&hello, TEAM, &path).unwrap();
    assert_eq!((second.copied, second.trashed), (true, true));
    assert_ne!(first.handle, second.handle);
    // but what lies in our trash already is not handed over twice for that
    lies(&client, &team, &second.handle, &[&their_trash]);
    let third = store.hand_to(&hello, TEAM, &path).unwrap();
    assert_eq!((third.copied, third.trashed), (false, false));
}

/// A mail as an entrance hands it on: its note on top of what the sender wrote.
fn entered(key: &str, note: &str, from: &str, more: &str) -> Vec<u8> {
    format!(
        "ARC-Seal: i=1; a=rsa-sha256; d=entrance.test; s=x; cv=none; b=AA==\r\n\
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

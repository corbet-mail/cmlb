// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What the adapter must get right on a real server: cut texts, folders that look alike or appear later,
//! trash and its subfolders, senders that are not one address, replies, months of a zone, changing pages.

use crate::stalwart::{Server, found, indexed, tools, until};
use cmlb::contract::OWNER;
use cmlb::*;
use cmll::{AccountId, Client, Set, mail};
use serde_json::{Map, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Puts messages on the server as they are written.
struct Fill<'a> {
    client: &'a Client,
    account: AccountId,
}

impl Fill<'_> {
    fn folder(&self, name: &str, parent: Option<&str>) -> String {
        let mut change = Set::default();
        change
            .create
            .insert("f".into(), json!({"name": name, "parentId": parent}));
        let made = self.client.set(&self.account, "Mailbox", change).unwrap();
        assert!(made.complete(), "{:?}", made.not_created);
        let all = mail::folders(self.client, &self.account).unwrap();
        let found = all
            .list
            .iter()
            .find(|f| f.name == name && f.parent.as_deref() == parent);
        found.unwrap().id.clone()
    }

    /// `head` are header lines; a `Message-ID` is made from the key.
    fn put(&self, folder: &str, key: &str, at: &str, head: &str, body: &str) {
        let mut raw = whole_mail(key, head);
        raw.extend(b"Content-Type: text/plain; charset=utf-8\r\n\r\n");
        raw.extend(body.as_bytes());
        raw.extend(b"\r\n");
        self.put_raw(folder, at, &raw);
    }

    fn put_raw(&self, folder: &str, at: &str, raw: &[u8]) {
        let blob = self
            .client
            .upload(&self.account, "message/rfc822", raw)
            .unwrap();
        let mut one = Map::new();
        one.insert(
            "m".into(),
            json!({"blobId": blob, "mailboxIds": {folder: true}, "receivedAt": at,
                "keywords": {"$seen": true}}),
        );
        let done = mail::import(self.client, &self.account, one).unwrap();
        assert!(done.complete(), "{:?}", done.not_created);
    }
}

fn whole_mail(key: &str, head: &str) -> Vec<u8> {
    format!("Message-ID: <{key}@mail.test>\r\n{head}\r\nMIME-Version: 1.0\r\n").into_bytes()
}

#[test]
fn jmap_says_what_it_does_not_cover() {
    let Some(t) = tools("jmap_says_what_it_does_not_cover") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let folders = mail::folders(&client, &fill.account).unwrap();
    let role = |r: &str| folders.by_role(r).unwrap().id.clone();
    let (inbox, sent, trash) = (role("inbox"), role("sent"), role("trash"));
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let q = Query::default;
    let listed = store.folders().unwrap().len();

    // folders made after the first question, two that would read alike, one below the trash
    let a = fill.folder("A", None);
    let nested = fill.folder("B", Some(&a));
    let slashed = fill.folder("A/B", None);
    let old = fill.folder("Old", Some(&trash));
    let from = |who: &str| format!("From: {who}\r\nTo: {OWNER}\r\nSubject: x");
    fill.put(
        &nested,
        "n1",
        "2026-04-30T23:00:00Z",
        &from("a@x.test"),
        "one",
    );
    fill.put(
        &slashed,
        "s1",
        "2026-05-02T09:00:00Z",
        &from("b@x.test, c@y.test"),
        "two",
    );
    fill.put(
        &old,
        "o1",
        "2026-05-03T09:00:00Z",
        &from("a@x.test"),
        "three",
    );
    fill.put(
        &inbox,
        "nofrom",
        "2026-05-04T09:00:00Z",
        "Subject: none",
        "four",
    );
    fill.put(
        &inbox,
        "broken",
        "2026-05-05T09:00:00Z",
        "From: broken at nowhere",
        "five",
    );

    assert_eq!(store.folders().unwrap().len(), listed + 4);
    let counted = store.count(&q(), Group::Folder).unwrap();
    assert_eq!(counted.total, 4, "without what lies below the trash");
    let of = |name: &str| {
        counted
            .groups
            .iter()
            .find(|g| g.key == name)
            .map(|g| g.total)
    };
    assert_eq!(
        (of("A/B"), of("A\\/B")),
        (Some(1), Some(1)),
        "{:?}",
        counted.groups
    );
    for (folder, subject) in [("A/B", "n1"), ("a\\/b", "s1")] {
        let query = Query {
            folder: Some(folder.into()),
            ..q()
        };
        let found = store.search(&query, 0, 5).unwrap();
        assert_eq!(
            found.items[0].message.message_id.as_deref(),
            Some(&*format!("{subject}@mail.test"))
        );
    }
    let everywhere = Query {
        everywhere: true,
        ..q()
    };
    assert_eq!(store.search(&q(), 0, 9).unwrap().total, 4);
    assert_eq!(store.search(&everywhere, 0, 9).unwrap().total, 5);

    let senders = store.count(&q(), Group::Sender).unwrap();
    let keys: Vec<&str> = senders.groups.iter().map(|g| g.key.as_str()).collect();
    assert_eq!(senders.total, 4);
    assert_eq!(
        keys,
        [
            "(no From)",
            "(unreadable From)",
            "a@x.test",
            "b@x.test",
            "c@y.test"
        ]
    );

    let zoned = Query {
        zone: Some(TimeZone::get("Europe/Zurich").unwrap()),
        ..q()
    };
    let months = store.count(&zoned, Group::Month).unwrap();
    assert_eq!(months.groups.len(), 1);
    assert_eq!(
        (months.groups[0].key.as_str(), months.groups[0].total),
        ("2026-05", 4)
    );
    assert_eq!(store.count(&q(), Group::Month).unwrap().groups.len(), 2);

    // a second page after the mail changed has another state
    let first = store.search(&q(), 0, 2).unwrap();
    assert_eq!(store.search(&q(), 2, 2).unwrap().state, first.state);
    let long = format!(
        "{}Will you pay?",
        "a line of filler text\r\n".repeat(12_000)
    );
    fill.put(
        &inbox,
        "long",
        "2026-05-06T09:00:00Z",
        &from("l@x.test"),
        &long,
    );
    assert_ne!(store.search(&q(), 2, 2).unwrap().state, first.state);

    // a long text: cut in a list, whole on its own
    let hit = store.search(&q(), 0, 1).unwrap().items.remove(0);
    let part = store.texts(std::slice::from_ref(&hit.handle)).unwrap()[0]
        .clone()
        .unwrap();
    assert!(part.cut && !part.text.contains("Will you pay?"));
    let whole = store.full_text(&hit.handle).unwrap().unwrap();
    assert!(!whole.cut && whole.text.trim_end().ends_with("Will you pay?"));

    // replies: a forward and a later mail to someone else in the thread are none; one by References is
    let mine = |to: &str, subject: &str, refs: &str| {
        format!("From: {OWNER}\r\nTo: {to}\r\nSubject: {subject}\r\nReferences: <{refs}@mail.test>")
    };
    let ask = |key: &str, at: &str| {
        fill.put(
            &inbox,
            key,
            at,
            &format!("From: {key}@z.test\r\nSubject: {key}"),
            "Well?",
        );
    };
    ask("forwarded", "2026-05-07T09:00:00Z");
    fill.put(
        &sent,
        "f",
        "2026-05-08T09:00:00Z",
        &mine("third@z.test", "Fwd: forwarded", "forwarded"),
        "see",
    );
    ask("aside", "2026-05-07T10:00:00Z");
    fill.put(
        &sent,
        "g",
        "2026-05-08T10:00:00Z",
        &mine("third@z.test", "Re: aside", "other"),
        "see",
    );
    ask("renamed", "2026-05-07T11:00:00Z");
    // filed away, not in the sent folder
    fill.put(
        &a,
        "h",
        "2026-05-08T11:00:00Z",
        &mine("renamed@z.test", "a new subject", "renamed"),
        "yes",
    );
    // an automatic answer is none
    ask("away", "2026-05-07T12:00:00Z");
    fill.put(
        &sent,
        "i",
        "2026-05-07T12:00:01Z",
        &format!(
            "{}\r\nAuto-Submitted: auto-replied",
            mine("away@z.test", "Re: away", "away")
        ),
        "I am away",
    );
    for who in ["forwarded", "aside", "renamed", "away"] {
        indexed(
            &client,
            &fill.account,
            json!({"from": format!("{who}@z.test")}),
            1,
        );
    }
    indexed(&client, &fill.account, json!({"to": "renamed@z.test"}), 1);
    indexed(&client, &fill.account, json!({"to": "away@z.test"}), 1);
    let asked: Vec<Hit> = ["forwarded", "aside", "renamed", "away"]
        .iter()
        .map(|who| {
            let query = Query {
                from: vec![format!("{who}@z.test")],
                ..q()
            };
            store.search(&query, 0, 1).unwrap().items.remove(0)
        })
        .collect();
    assert_eq!(
        store.replied(&asked).unwrap().replied,
        [false, false, true, false]
    );
}

#[test]
fn a_text_with_a_broken_character_set_is_said_to_be_partly_read() {
    let Some(t) = tools("a_text_with_a_broken_character_set_is_said_to_be_partly_read") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let folders = mail::folders(&client, &fill.account).unwrap();
    let inbox = folders.by_role("inbox").unwrap().id.clone();
    let broken = |key: &str, charset: &str, body: &[u8]| {
        let mut raw = whole_mail(key, "From: a@x.test\r\nSubject: x");
        raw.extend(format!("Content-Type: text/plain; charset={charset}\r\n\r\n").into_bytes());
        raw.extend_from_slice(body);
        fill.put_raw(&inbox, "2026-05-01T09:00:00Z", &raw);
    };
    broken("unknown", "no-such-charset", b"Will you pay? \xe9\xff\r\n");
    broken("bad", "utf-8", b"Will you come? \xe9\xff\r\n");
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    until("both stored", || {
        store.search(&Query::default(), 0, 9).unwrap().total == 2
    });
    for hit in store.search(&Query::default(), 0, 9).unwrap().items {
        let text = store.full_text(&hit.handle).unwrap().unwrap();
        println!("{:?}: {text:?}", hit.message.message_id);
        assert!(
            text.garbled && text.text.starts_with("Will you"),
            "{text:?}"
        );
    }
}

#[test]
fn mail_that_arrives_while_count_reads_is_said() {
    let Some(t) = tools("mail_that_arrives_while_count_reads_is_said") else {
        return;
    };
    // small answers, so that a count takes many requests
    let server = Server::start(&t, r#"{"maxGetResults":10,"maxQueryResults":10}"#);
    let client = server.client("one");
    let account = client.account(OWNER).unwrap();
    let folders = mail::folders(&client, &account).unwrap();
    let inbox = folders.by_role("inbox").unwrap().id.clone();
    let put = |client: &Client, n: usize| {
        let fill = Fill {
            client,
            account: client.account(OWNER).unwrap(),
        };
        let head = "From: a@x.test\r\nSubject: x";
        fill.put(
            &inbox,
            &format!("c{n}"),
            "2026-05-01T09:00:00Z",
            head,
            "one",
        );
    };
    for n in 0..300 {
        put(&client, n);
    }
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let stop = AtomicBool::new(false);
    let written = AtomicUsize::new(0);
    let during = std::thread::scope(|scope| {
        scope.spawn(|| {
            let writer = server.client("one");
            // bounded, should the count fail and never say stop
            for n in 300..3000 {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                put(&writer, n);
                written.fetch_add(1, Ordering::SeqCst);
            }
        });
        until("mail arrives", || written.load(Ordering::SeqCst) > 0);
        // A count reads again when the mail changed under it, so one whose second reading was quiet
        // rightly says nothing: counted again until one met arriving mail both times. Every answer
        // holds together.
        let mut last = Counted::default();
        until("a count says that mail arrived", || {
            last = store.count(&Query::default(), Group::Sender).unwrap();
            assert!(last.total >= 300, "{last:?}");
            assert_eq!(last.groups.len(), 1);
            assert_eq!(
                (last.groups[0].key.as_str(), last.groups[0].total),
                ("a@x.test", last.total)
            );
            last.changed
        });
        stop.store(true, Ordering::SeqCst);
        last
    });
    let all = 300 + written.load(Ordering::SeqCst);
    println!("counted {} while 300 became {all}", during.total);
    assert!(during.total <= all, "{during:?}");
    assert_eq!(found(&client, &account, &json!(null)), all);
    let after = store.count(&Query::default(), Group::Sender).unwrap();
    assert!(!after.changed);
    assert_eq!(after.total, all);

    // more of the owner's mail to one sender than a page holds: the reply under another subject is the
    // oldest of it, and naming the mail asked about is what makes it one
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let sent = folders.by_role("sent").unwrap().id.clone();
    for n in 0..15 {
        let named = if n == 0 { "c0" } else { "nothing" };
        let head = format!(
            "From: {OWNER}\r\nTo: a@x.test\r\nSubject: other {n}\r\nReferences: <{named}@mail.test>"
        );
        let at = format!("2026-05-02T09:{n:02}:00Z");
        fill.put(&sent, &format!("o{n}"), &at, &head, "yes");
    }
    indexed(&client, &account, json!({"to": "a@x.test"}), 15);
    let inbox_only = Query {
        folder: Some("inbox".into()),
        ..Query::default()
    };
    let mut first = None;
    let mut at = 0;
    while first.is_none() {
        let page = store.search(&inbox_only, at, 10).unwrap();
        assert!(!page.items.is_empty());
        at += page.items.len();
        first = page
            .items
            .into_iter()
            .find(|h| h.message.message_id.as_deref() == Some("c0@mail.test"));
    }
    let replies = store.replied(&[first.unwrap()]).unwrap();
    assert_eq!(replies.replied, [true]);
}

#[test]
fn new_queries_and_answers_on_a_server() {
    let Some(t) = tools("new_queries_and_answers_on_a_server") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let folders = mail::folders(&client, &fill.account).unwrap();
    let role = |r: &str| folders.by_role(r).unwrap().id.clone();
    let (inbox, sent, junk) = (role("inbox"), role("sent"), role("junk"));
    let archive = fill.folder("Archive", None);
    let sent_mail = |key: &str, to: &str, at: &str, subject: &str| {
        fill.put(
            &sent,
            key,
            at,
            &format!("From: {OWNER}\r\nTo: {to}\r\nSubject: {subject}"),
            "Please confirm.",
        );
    };
    sent_mail("s1", "a.work@example.test", "2026-05-01T09:00:00Z", "Roof");
    fill.put(
        &inbox,
        "r1",
        "2026-05-02T09:00:00Z",
        &format!("From: a.home@example.test\r\nTo: {OWNER}\r\nSubject: Re: Roof"),
        "Confirmed.",
    );
    sent_mail("s2", "b@example.test", "2026-05-03T09:00:00Z", "Contract");
    fill.put(
        &archive,
        "r2",
        "2026-05-04T09:00:00Z",
        &format!(
            "From: b@example.test\r\nTo: {OWNER}\r\nSubject: Signed\r\nIn-Reply-To: <s2@mail.test>"
        ),
        "Signed copy.",
    );
    sent_mail(
        "s3",
        "c@example.test",
        "2026-05-05T09:00:00Z",
        "Invitation: Design review",
    );
    fill.put(
        &inbox,
        "r3",
        "2026-05-06T09:00:00Z",
        &format!(
            "From: c@example.test\r\nTo: {OWNER}\r\nSubject: Accepted: Design review\r\nAuto-Submitted: auto-generated"
        ),
        "Accepted.",
    );
    sent_mail("s4", "d@example.test", "2026-05-07T09:00:00Z", "Invoice");
    fill.put(
        &inbox,
        "r4",
        "2026-05-07T09:05:00Z",
        &format!(
            "From: mailer@example.test\r\nTo: {OWNER}\r\nSubject: Delivery status\r\nIn-Reply-To: <s4@mail.test>\r\nAuto-Submitted: auto-generated"
        ),
        "Deferred.",
    );
    sent_mail("s5", "e@example.test", "2026-05-08T09:00:00Z", "Hello");
    fill.put(
        &junk,
        "r5",
        "2026-05-08T10:00:00Z",
        &format!(
            "From: e@example.test\r\nTo: {OWNER}\r\nSubject: Re: Hello\r\nIn-Reply-To: <s5@mail.test>"
        ),
        "Spam reply.",
    );
    fill.put(
        &inbox,
        "l1",
        "2026-05-09T09:00:00Z",
        &format!("From: news@letters.example\r\nTo: {OWNER}\r\nSubject: Weekly\r\nList-Id: <news.letters.example>"),
        "News.",
    );
    for who in [
        "a.work@example.test",
        "a.home@example.test",
        "b@example.test",
        "c@example.test",
        "d@example.test",
        "e@example.test",
        "news@letters.example",
    ] {
        indexed(
            &client,
            &fill.account,
            json!({"operator": "OR", "conditions": [{"from": who}, {"to": who}]}),
            1,
        );
    }

    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let sent_q = Query {
        folder: Some("sent".into()),
        ..Query::default()
    };
    let mut sent_hits = store.search(&sent_q, 0, 10).unwrap().items;
    sent_hits.sort_by(|a, b| a.message.message_id.cmp(&b.message.message_id));
    assert_eq!(sent_hits.len(), 5);
    assert_eq!(
        store.answered_by_others(&sent_hits).unwrap(),
        vec![false, true, true, false, true]
    );
    let thread = store.thread_by_id(&sent_hits[0].thread).unwrap();
    assert!(!thread.is_empty());
    assert!(store.thread_by_id("no-such-thread").is_err());

    let recipients = store.count(&sent_q, Group::Recipient).unwrap();
    assert_eq!(recipients.groups.len(), 5);
    let years = store.count(&Query::default(), Group::Year).unwrap();
    assert_eq!(years.groups.len(), 1);
    assert_eq!(years.groups[0].key, "2026");

    let only_lists = Query {
        lists: Some(true),
        ..Query::default()
    };
    let no_lists = Query {
        lists: Some(false),
        ..Query::default()
    };
    assert_eq!(store.search(&only_lists, 0, 20).unwrap().total, 1);
    assert_eq!(store.search(&no_lists, 0, 20).unwrap().total, 9);

    let with = Query {
        with: vec!["a.work@example.test".into(), "a.home@example.test".into()],
        ..Query::default()
    };
    assert_eq!(store.search(&with, 0, 20).unwrap().total, 2);
}

#[test]
fn explicit_junk_reply_answers_on_server() {
    let Some(t) = tools("explicit_junk_reply_answers_on_server") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let folders = mail::folders(&client, &fill.account).unwrap();
    let role = |r: &str| folders.by_role(r).unwrap().id.clone();
    let (sent, junk, trash) = (role("sent"), role("junk"), role("trash"));
    fill.put(
        &sent,
        "ej1",
        "2026-05-01T09:00:00Z",
        &format!("From: {OWNER}\r\nTo: alice@example.org\r\nSubject: Proposal"),
        "Please reply.",
    );
    fill.put(
        &junk,
        "ejr1",
        "2026-05-02T09:00:00Z",
        &format!(
            "From: alice@example.org\r\nTo: {OWNER}\r\nSubject: Re: Proposal\r\nIn-Reply-To: <ej1@mail.test>"
        ),
        "Yes.",
    );
    fill.put(
        &sent,
        "ej2",
        "2026-05-01T10:00:00Z",
        &format!("From: {OWNER}\r\nTo: bob@example.org\r\nSubject: Notes"),
        "Here.",
    );
    fill.put(
        &trash,
        "ejr2",
        "2026-05-02T10:00:00Z",
        &format!(
            "From: bob@example.org\r\nTo: {OWNER}\r\nSubject: Re: Notes\r\nReferences: <ej2@mail.test>"
        ),
        "Got it.",
    );
    fill.put(
        &sent,
        "ej3",
        "2026-05-01T11:00:00Z",
        &format!("From: {OWNER}\r\nTo: carol@example.org\r\nSubject: Offer"),
        "Thoughts?",
    );
    fill.put(
        &junk,
        "ejr3",
        "2026-05-02T11:00:00Z",
        &format!("From: carol@example.org\r\nTo: {OWNER}\r\nSubject: Re: Offer"),
        "Spam without reference.",
    );
    for who in ["alice@example.org", "bob@example.org", "carol@example.org"] {
        indexed(
            &client,
            &fill.account,
            json!({"operator": "OR", "conditions": [{"from": who}, {"to": who}]}),
            1,
        );
    }
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let sent_q = Query {
        folder: Some("sent".into()),
        ..Query::default()
    };
    let mut sent_hits = store.search(&sent_q, 0, 10).unwrap().items;
    sent_hits.sort_by(|a, b| a.message.message_id.cmp(&b.message.message_id));
    assert_eq!(sent_hits.len(), 3);
    assert_eq!(
        store.answered_by_others(&sent_hits).unwrap(),
        vec![true, true, false]
    );
}

#[test]
fn large_thread_is_fetched_in_chunks() {
    let Some(t) = tools("large_thread_is_fetched_in_chunks") else {
        return;
    };
    let server = Server::start(&t, r#"{"maxGetResults":10,"maxQueryResults":10}"#);
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let inbox = mail::folders(&client, &fill.account)
        .unwrap()
        .by_role("inbox")
        .unwrap()
        .id
        .clone();
    for n in 0..15 {
        let mut head = format!("From: alice@example.org\r\nTo: {OWNER}\r\nSubject: Long thread");
        if n > 0 {
            head.push_str(&format!("\r\nIn-Reply-To: <lt{}@mail.test>", n - 1));
        }
        let at = format!("2026-05-01T09:{n:02}:00Z");
        fill.put(&inbox, &format!("lt{n}"), &at, &head, &format!("msg {n}"));
    }
    indexed(
        &client,
        &fill.account,
        json!({"from": "alice@example.org"}),
        15,
    );
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let one = store
        .search(
            &Query {
                from: vec!["alice@example.org".into()],
                ..Query::default()
            },
            0,
            1,
        )
        .unwrap()
        .items
        .remove(0);
    let by_handle = store.thread(&one.handle).unwrap();
    let by_id = store.thread_by_id(&one.thread).unwrap();
    assert_eq!(by_handle.len(), 15);
    assert_eq!(by_id.len(), 15);
    assert_eq!(
        by_handle[0].message.message_id.as_deref(),
        Some("lt0@mail.test")
    );
    assert_eq!(
        by_handle[14].message.message_id.as_deref(),
        Some("lt14@mail.test")
    );
}

#[test]
fn explicit_reply_in_thread_answers_only_named_mail_on_server() {
    let Some(t) = tools("explicit_reply_in_thread_answers_only_named_mail_on_server") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let folders = mail::folders(&client, &fill.account).unwrap();
    let role = |r: &str| folders.by_role(r).unwrap().id.clone();
    let (inbox, sent) = (role("inbox"), role("sent"));
    fill.put(
        &sent,
        "er1",
        "2026-05-01T09:00:00Z",
        &format!("From: {OWNER}\r\nTo: alice@example.org\r\nSubject: Quote"),
        "First.",
    );
    fill.put(
        &sent,
        "er2",
        "2026-05-01T10:00:00Z",
        &format!(
            "From: {OWNER}\r\nTo: bob@example.org\r\nSubject: Quote\r\nIn-Reply-To: <er1@mail.test>"
        ),
        "Follow-up for Bob.",
    );
    fill.put(
        &inbox,
        "er3",
        "2026-05-02T09:00:00Z",
        &format!(
            "From: alice@example.org\r\nTo: {OWNER}\r\nSubject: Re: Quote\r\nIn-Reply-To: <er1@mail.test>"
        ),
        "Reply to first.",
    );
    indexed(
        &client,
        &fill.account,
        json!({"from": "alice@example.org"}),
        1,
    );
    indexed(&client, &fill.account, json!({"to": "bob@example.org"}), 1);
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let sent_q = Query {
        folder: Some("sent".into()),
        ..Query::default()
    };
    let mut sent_hits = store.search(&sent_q, 0, 10).unwrap().items;
    sent_hits.sort_by(|a, b| a.message.message_id.cmp(&b.message.message_id));
    assert_eq!(sent_hits.len(), 2);
    assert_eq!(sent_hits[0].thread, sent_hits[1].thread);
    assert_eq!(
        store.answered_by_others(&sent_hits).unwrap(),
        vec![true, false]
    );
    assert_eq!(
        store
            .answered_by_others(std::slice::from_ref(&sent_hits[1]))
            .unwrap(),
        vec![false]
    );
}

#[test]
fn filtered_subject_reply_stays_ambiguous_on_server() {
    let Some(t) = tools("filtered_subject_reply_stays_ambiguous_on_server") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let fill = Fill {
        client: &client,
        account: client.account(OWNER).unwrap(),
    };
    let folders = mail::folders(&client, &fill.account).unwrap();
    let role = |r: &str| folders.by_role(r).unwrap().id.clone();
    let (inbox, sent) = (role("inbox"), role("sent"));
    fill.put(
        &sent,
        "fs1",
        "2026-05-01T09:00:00Z",
        &format!("From: {OWNER}\r\nTo: carol@example.org\r\nSubject: Order"),
        "First order.",
    );
    fill.put(
        &sent,
        "fs2",
        "2026-05-02T09:00:00Z",
        &format!("From: {OWNER}\r\nTo: carol@example.org\r\nSubject: Order"),
        "Second order.",
    );
    fill.put(
        &inbox,
        "fs3",
        "2026-05-03T09:00:00Z",
        &format!("From: carol@example.org\r\nTo: {OWNER}\r\nSubject: Re: Order"),
        "Received.",
    );
    indexed(
        &client,
        &fill.account,
        json!({"from": "carol@example.org"}),
        1,
    );
    indexed(
        &client,
        &fill.account,
        json!({"to": "carol@example.org"}),
        2,
    );
    let mut store = Jmap::connect(&server.login("one"), OWNER).unwrap();
    let filtered = Query {
        folder: Some("sent".into()),
        before: Some(Instant::parse("2026-05-02T00:00:00Z").unwrap()),
        ..Query::default()
    };
    let hits = store.search(&filtered, 0, 10).unwrap().items;
    assert_eq!(hits.len(), 1);
    assert_eq!(store.answered_by_others(&hits).unwrap(), vec![false]);
}

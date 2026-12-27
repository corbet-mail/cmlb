// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The contract suite on the stand-in.

use cml::convention::id::Id;
use cmlb::contract::{self, Sample};
use cmlb::*;

fn folder(role: FolderRole, name: &str) -> Folder {
    Folder {
        id: Id::from(stable_id("folder", contract::OWNER, name)),
        owner: cml::noun::Owner::Mailbox(Id::from(stable_id("mailbox", contract::OWNER, ""))),
        role: Some(role.into()),
        path: vec![name.into()],
    }
}

fn stored(n: usize, s: &Sample, folders: &[Folder]) -> Stored {
    let received = Instant::parse(s.received).unwrap();
    let flags = [(s.seen, Flag::Seen), (s.answered, Flag::Answered)];
    let role = match s.folder {
        "sent" => FolderRole::Sent,
        "junk" => FolderRole::Junk,
        _ => FolderRole::Inbox,
    };
    let message = Message {
        id: Id::from(message_id(
            contract::OWNER,
            Some(s.key),
            received,
            10,
            s.subject,
        )),
        owner: folders[0].owner,
        message_id: Some(s.key.into()),
        thread: Id::from(stable_id(
            "thread",
            contract::OWNER,
            s.reply_to.unwrap_or(s.key),
        )),
        folders: folders
            .iter()
            .filter(|f| f.role == Some(role.into()))
            .map(|f| f.id)
            .collect(),
        from: vec![correspondent(Some(s.from.0), s.from.1)],
        to: vec![correspondent(None, s.to)],
        cc: vec![],
        bcc: vec![],
        reply_to: vec![],
        sent_at: None,
        received_at: received,
        subject: s.subject.into(),
        size: 10,
        flags: flags.iter().filter(|f| f.0).map(|f| f.1.into()).collect(),
        list: s.list.then(|| ListMark {
            list_id: Some("letters.test".into()),
            unsubscribe: true,
        }),
        automatic: None,
        in_reply_to: s.reply_to.map(str::to_owned),
        attachments: vec![],
    };
    Stored {
        message,
        handle: format!("m{n}"),
        thread: s.reply_to.unwrap_or(s.key).into(),
        text: Some(s.text.into()),
        references: s.reply_to.map(str::to_owned).into_iter().collect(),
        undated: false,
    }
}

#[test]
fn stand_in_keeps_the_contract() {
    let folders = vec![
        folder(FolderRole::Inbox, "Inbox"),
        folder(FolderRole::Sent, "Sent Items"),
        folder(FolderRole::Junk, "Junk Mail"),
    ];
    let mail = contract::mails()
        .iter()
        .enumerate()
        .map(|(n, s)| stored(n, s, &folders))
        .collect();
    contract::check(&mut Memory::new(folders, mail), true);
}

#[test]
fn ids_depend_on_account_and_standard_id_only() {
    let t = Instant::from_unix_ms(0).unwrap();
    let a = message_id("a@example.test", Some("<x@y.test>"), t, 1, "s");
    assert_eq!(
        a,
        message_id(
            "a@example.test",
            Some("x@y.test"),
            Instant::from_unix_ms(5).unwrap(),
            2,
            "t"
        )
    );
    assert_ne!(a, message_id("b@example.test", Some("x@y.test"), t, 1, "s"));
    assert_ne!(
        message_id("a", None, t, 1, "s"),
        message_id("a", None, t, 2, "s")
    );
}

#[test]
fn the_stand_in_matches_words_and_keeps_unknown_dates_apart() {
    let folders = vec![
        folder(FolderRole::Inbox, "Inbox"),
        folder(FolderRole::Trash, "Trash"),
    ];
    let mut below = folder(FolderRole::Inbox, "Old");
    below.role = None;
    below.path = vec!["Trash".into(), "Old".into()];
    let samples = contract::mails();
    let mut mail: Vec<Stored> = (0..3).map(|n| stored(n, &samples[0], &folders)).collect();
    mail[0].message.cc = vec![correspondent(None, "carol@cc.test")];
    mail[0].message.bcc = vec![correspondent(None, "dan@bcc.test")];
    mail[1].undated = true;
    mail[1].message.received_at = Instant::from_unix_ms(0).unwrap();
    mail[2].message.folders = [below.id].into_iter().collect();
    let mut all = folders.clone();
    all.push(below);
    let mut store = Memory::new(all, mail);
    let count = |store: &mut Memory, q: &Query| store.search(q, 0, 9).unwrap();
    for word in ["carol", "dan@bcc.test"] {
        let query = Query {
            text: Some(word.into()),
            ..Query::default()
        };
        assert_eq!(count(&mut store, &query).total, 1, "{word}");
    }
    assert_eq!(
        count(&mut store, &Query::default()).total,
        2,
        "not below the trash"
    );
    let since = Query {
        after: Some(Instant::from_unix_ms(-1).unwrap()),
        ..Query::default()
    };
    let found = count(&mut store, &since);
    assert_eq!((found.total, found.undated), (1, 1));
    let months = store.count(&Query::default(), Group::Month).unwrap();
    assert_eq!(
        (months.groups[1].key.as_str(), months.groups[1].total),
        ("unknown", 1)
    );
}

#[test]
fn answered_by_others_catches_replies_and_ignores_auto_and_self() {
    let inbox = folder(FolderRole::Inbox, "Inbox");
    let sent = folder(FolderRole::Sent, "Sent");
    let archive = Folder {
        id: Id::from(stable_id("folder", contract::OWNER, "Archive")),
        owner: inbox.owner,
        role: Some(FolderRole::Archive.into()),
        path: vec!["Archive".into()],
    };
    let junk = folder(FolderRole::Junk, "Junk");
    let make = |n: usize,
                f: &Folder,
                thread: &str,
                from: &str,
                to: &str,
                at: &str,
                subject: &str,
                in_reply_to: Option<&str>,
                auto: Option<Automatic>| {
        let received = Instant::parse(at).unwrap();
        let mid = format!("k{n}@example.test");
        Stored {
            message: Message {
                id: Id::from(message_id(
                    contract::OWNER,
                    Some(&mid),
                    received,
                    10,
                    subject,
                )),
                owner: inbox.owner,
                message_id: Some(mid),
                thread: Id::from(stable_id("thread", contract::OWNER, thread)),
                folders: [f.id].into_iter().collect(),
                from: vec![correspondent(None, from)],
                to: vec![correspondent(None, to)],
                cc: vec![],
                bcc: vec![],
                reply_to: vec![],
                sent_at: None,
                received_at: received,
                subject: subject.into(),
                size: 10,
                flags: Default::default(),
                list: None,
                automatic: auto.map(Into::into),
                in_reply_to: in_reply_to.map(str::to_owned),
                attachments: vec![],
            },
            handle: format!("h{n}"),
            thread: thread.into(),
            text: None,
            references: vec![],
            undated: false,
        }
    };
    let mail = vec![
        // 0: answered from another address in the same thread without In-Reply-To
        make(
            0,
            &sent,
            "t0",
            contract::OWNER,
            "a.work@example.test",
            "2026-05-01T09:00:00Z",
            "Roof",
            None,
            None,
        ),
        make(
            1,
            &inbox,
            "t0",
            "a.home@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Roof",
            None,
            None,
        ),
        // 2: answered in another thread with Re: and no In-Reply-To
        make(
            2,
            &sent,
            "t2",
            contract::OWNER,
            "b@example.test",
            "2026-05-01T09:00:00Z",
            "Proposal",
            None,
            None,
        ),
        make(
            3,
            &inbox,
            "t3",
            "b@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Re: Proposal",
            None,
            None,
        ),
        // 4: answered in Archive
        make(
            4,
            &sent,
            "t4",
            contract::OWNER,
            "c@example.test",
            "2026-05-01T09:00:00Z",
            "Contract",
            None,
            None,
        ),
        make(
            5,
            &archive,
            "t5",
            "c@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Signed",
            Some("k4@example.test"),
            None,
        ),
        // 6: meeting reply with Auto-Submitted: auto-generated
        make(
            6,
            &sent,
            "t6",
            contract::OWNER,
            "d@example.test",
            "2026-05-01T09:00:00Z",
            "Invitation: Design review",
            None,
            None,
        ),
        make(
            7,
            &inbox,
            "t7",
            "d@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Accepted: Design review",
            None,
            Some(Automatic::Generated),
        ),
        // 8: unanswered: only an auto-generated bounce arrived
        make(
            8,
            &sent,
            "t8",
            contract::OWNER,
            "e@example.test",
            "2026-05-01T09:00:00Z",
            "Invoice",
            None,
            None,
        ),
        make(
            9,
            &inbox,
            "t8",
            "mailer@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Delivery status",
            Some("k8@example.test"),
            Some(Automatic::Generated),
        ),
        // 10: unanswered: only owner's own alias follow-up in same thread
        make(
            10,
            &sent,
            "t10",
            contract::OWNER,
            "f@example.test",
            "2026-05-01T09:00:00Z",
            "Ping",
            None,
            None,
        ),
        make(
            11,
            &sent,
            "t10",
            "alias@example.test",
            "f@example.test",
            "2026-05-02T09:00:00Z",
            "Ping again",
            Some("k10@example.test"),
            None,
        ),
        // 12: unanswered: junk reply does not count
        make(
            12,
            &sent,
            "t12",
            contract::OWNER,
            "g@example.test",
            "2026-05-01T09:00:00Z",
            "Hello",
            None,
            None,
        ),
        make(
            13,
            &junk,
            "t12",
            "g@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Re: Hello",
            Some("k12@example.test"),
            None,
        ),
        // 14: unanswered: forward does not count
        make(
            14,
            &sent,
            "t14",
            contract::OWNER,
            "h@example.test",
            "2026-05-01T09:00:00Z",
            "Notes",
            None,
            None,
        ),
        make(
            15,
            &inbox,
            "t14",
            "h@example.test",
            "other@example.test",
            "2026-05-02T09:00:00Z",
            "Fwd: Notes",
            Some("k14@example.test"),
            None,
        ),
        // 16: answered by another address in another thread with Re: and no In-Reply-To
        make(
            16,
            &sent,
            "t16",
            contract::OWNER,
            "i.work@example.test",
            "2026-05-01T09:00:00Z",
            "Budget",
            None,
            None,
        ),
        make(
            17,
            &inbox,
            "t17",
            "i.home@example.test",
            contract::OWNER,
            "2026-05-02T09:00:00Z",
            "Re: Budget",
            None,
            None,
        ),
    ];
    let mut store = Memory::new(vec![inbox, sent, archive, junk], mail);
    let sent_hits: Vec<Hit> = ["h0", "h2", "h4", "h6", "h8", "h10", "h12", "h14", "h16"]
        .iter()
        .map(|h| store.get(h).unwrap())
        .collect();
    let got = store.answered_by_others(&sent_hits).unwrap();
    assert_eq!(
        got,
        vec![true, true, true, true, false, false, false, false, true]
    );
}

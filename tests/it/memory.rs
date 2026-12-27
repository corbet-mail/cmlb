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

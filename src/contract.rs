// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What every [`MailStore`] must answer: fill a store with [`mails`], then call [`check`]; and what every
//! [`MailEdit`] must do: [`check_edit`]. The mail is made up, in the `.test` domains.

use crate::*;

mod edit;
pub use edit::{check as check_edit, original};

/// One made-up message of the suite, plain text.
pub struct Sample {
    pub key: &'static str,
    /// A folder role: `inbox`, `sent` or `junk`.
    pub folder: &'static str,
    pub from: (&'static str, &'static str),
    pub to: &'static str,
    pub received: &'static str,
    pub subject: &'static str,
    pub seen: bool,
    pub answered: bool,
    pub list: bool,
    /// The key of the message this answers.
    pub reply_to: Option<&'static str>,
    pub text: &'static str,
}

pub const OWNER: &str = "one@example.test";

pub fn mails() -> Vec<Sample> {
    let plain = Sample {
        key: "",
        folder: "inbox",
        from: ("", ""),
        to: OWNER,
        received: "",
        subject: "",
        seen: true,
        answered: false,
        list: false,
        reply_to: None,
        text: "",
    };
    vec![
        Sample {
            key: "quote",
            from: ("Ada", "ada@supplier.test"),
            received: "2026-05-02T09:00:00Z",
            subject: "Quote for the parts",
            seen: false,
            text: "Which colour do you want?",
            ..plain
        },
        Sample {
            key: "answer",
            folder: "sent",
            from: ("One", OWNER),
            to: "ada@supplier.test",
            received: "2026-05-03T09:00:00Z",
            subject: "Re: Quote for the parts",
            reply_to: Some("quote"),
            text: "Blue, please.",
            ..plain
        },
        Sample {
            key: "invoice",
            from: ("Bo", "bo@vendor.test"),
            received: "2026-04-11T09:00:00Z",
            subject: "Invoice 7",
            answered: true,
            text: "The invoice is attached.",
            ..plain
        },
        Sample {
            key: "news",
            from: ("News", "news@letters.test"),
            received: "2026-05-10T09:00:00Z",
            subject: "Weekly letter",
            list: true,
            text: "All the news.",
            ..plain
        },
        Sample {
            key: "spam",
            folder: "junk",
            from: ("Win", "win@spam.test"),
            received: "2026-05-11T09:00:00Z",
            subject: "You win",
            text: "Claim it",
            ..plain
        },
        Sample {
            key: "hello",
            from: ("Ada", "ada@supplier.test"),
            received: "2026-03-01T09:00:00Z",
            subject: "Hello",
            text: "Greetings from the workshop.",
            ..plain
        },
    ]
}

fn subjects(store: &mut dyn MailStore, q: &Query) -> Vec<String> {
    let found = store.search(q, 0, 100).expect("a search");
    assert_eq!(found.total, found.items.len(), "{q:?}");
    found.items.into_iter().map(|h| h.message.subject).collect()
}

/// Panics at the first answer that differs. `bodies` is false for a store that holds headers only;
/// `folders` names the folder of each role as the store calls it.
pub fn check(store: &mut dyn MailStore, bodies: bool) {
    let q = Query::default;
    let at = |s: &str| Some(Instant::parse(s).expect("a time"));
    assert_eq!(
        subjects(store, &q()),
        [
            "Weekly letter",
            "Re: Quote for the parts",
            "Quote for the parts",
            "Invoice 7",
            "Hello"
        ],
        "newest first, without junk"
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                everywhere: true,
                ..q()
            }
        )
        .len(),
        6
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                folder: Some("Junk".into()),
                ..q()
            }
        ),
        ["You win"]
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                from: vec!["ada@supplier.test".into()],
                ..q()
            }
        ),
        ["Quote for the parts", "Hello"]
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                from: vec!["supplier.test".into()],
                ..q()
            }
        )
        .len(),
        2,
        "by domain"
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                to: vec!["ada@supplier.test".into()],
                ..q()
            }
        ),
        ["Re: Quote for the parts"]
    );
    // addresses and names match by whole words or a whole domain, never by a part of a word
    let from = |store: &mut dyn MailStore, f: &str| {
        subjects(
            store,
            &Query {
                from: vec![f.into()],
                ..q()
            },
        )
        .len()
    };
    assert_eq!(
        [
            "Ada",
            "ada supplier",
            "supplier",
            "@supplier.test",
            "supp",
            "ad",
            "plier.test",
            "@"
        ]
        .map(|f| from(store, f)),
        [2, 2, 2, 2, 0, 0, 0, 0]
    );
    let may = Query {
        after: at("2026-05-01T00:00:00Z"),
        before: at("2026-05-10T00:00:00Z"),
        ..q()
    };
    assert_eq!(
        subjects(store, &may),
        ["Re: Quote for the parts", "Quote for the parts"]
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                unread: true,
                ..q()
            }
        ),
        ["Quote for the parts"]
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                unanswered: true,
                ..q()
            }
        )
        .len(),
        4
    );
    assert_eq!(
        subjects(
            store,
            &Query {
                lists: Some(false),
                ..q()
            }
        )
        .len(),
        4
    );
    assert!(
        store
            .search(
                &Query {
                    folder: Some("nowhere".into()),
                    ..q()
                },
                0,
                1
            )
            .is_err()
    );
    let page = store.search(&q(), 1, 2).expect("a page");
    assert_eq!((page.total, page.items.len()), (5, 2));
    assert_eq!(page.items[0].message.subject, "Re: Quote for the parts");

    let count = |store: &mut dyn MailStore, q: &Query, by| store.count(q, by).expect("a count");
    let pairs = |c: &Counted| {
        c.groups
            .iter()
            .map(|g| format!("{}={}", g.key, g.total))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let domains = count(store, &q(), Group::Domain);
    assert_eq!(domains.total, 5);
    assert_eq!(
        pairs(&domains),
        "supplier.test=2 example.test=1 letters.test=1 vendor.test=1"
    );
    assert_eq!(
        pairs(&count(store, &q(), Group::Sender)),
        "ada@supplier.test=2 bo@vendor.test=1 news@letters.test=1 one@example.test=1"
    );
    assert_eq!(
        pairs(&count(store, &q(), Group::Month)),
        "2026-03=1 2026-04=1 2026-05=3"
    );
    let folders = count(store, &q(), Group::Folder);
    assert_eq!(folders.total, 5);
    assert_eq!(
        folders.groups.iter().map(|g| g.total).collect::<Vec<_>>(),
        [4, 1]
    );
    let listed = store.folders().expect("folders");
    assert_eq!(listed.iter().map(|f| f.total).sum::<usize>(), 6);
    assert_eq!(listed.iter().map(|f| f.unread).sum::<usize>(), 1);

    let quote = store
        .search(
            &Query {
                unread: true,
                ..q()
            },
            0,
            1,
        )
        .expect("a search")
        .items
        .remove(0);
    assert_eq!(quote.message.id.any().version(), 8);
    for key in [quote.handle.clone(), quote.message.id.to_string()] {
        assert_eq!(
            store.get(&key).expect("one message").message.id,
            quote.message.id
        );
    }
    assert!(store.get("zzzzzzzz").is_err());
    let thread: Vec<String> = store
        .thread(&quote.handle)
        .expect("a thread")
        .into_iter()
        .map(|h| h.message.subject)
        .collect();
    assert_eq!(thread, ["Quote for the parts", "Re: Quote for the parts"]);
    let all = store.search(&q(), 0, 10).expect("a search").items;
    let replies = store.replied(&all).expect("replies");
    assert!(!replies.marks_only);
    let replied: Vec<&str> = all
        .iter()
        .zip(replies.replied)
        .filter_map(|(h, r)| r.then_some(h.message.subject.as_str()))
        .collect();
    assert_eq!(replied, ["Quote for the parts", "Invoice 7"]);
    let texts = store
        .texts(std::slice::from_ref(&quote.handle))
        .expect("texts");
    if bodies {
        assert_eq!(
            texts[0].as_ref().map(|t| t.text.trim()),
            Some("Which colour do you want?")
        );
        assert_eq!(
            subjects(
                store,
                &Query {
                    text: Some("workshop".into()),
                    ..q()
                }
            ),
            ["Hello"]
        );
        for (text, found) in [("workshop greetings", 1), ("worksh", 0), ("orkshop", 0)] {
            let query = Query {
                text: Some(text.into()),
                ..q()
            };
            assert_eq!(subjects(store, &query).len(), found, "{text}");
        }
        assert_eq!(
            store.full_text(&quote.handle).expect("a text"),
            texts[0].clone()
        );
    } else {
        assert_eq!(texts, [None]);
    }
}

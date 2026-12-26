// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The contract suite on the JMAP adapter against a throwaway server, and the proof that reading changes
//! nothing.

use crate::fill::fill;
use crate::stalwart::{Server, tools};
use cmlb::contract;
use cmlb::*;
use cmll::{AccountId, Client, Value};

fn states(client: &Client, a: &AccountId) -> Vec<(String, usize)> {
    ["Mailbox", "Email", "Thread"]
        .iter()
        .map(|object| {
            let state = client.get(a, object, &[], &["id"]).unwrap().state;
            let count = client
                .ids(a, "Email", Value::Null, Value::Null)
                .unwrap()
                .len();
            (state, count)
        })
        .collect()
}

#[test]
fn jmap_keeps_the_contract_and_changes_nothing() {
    let Some(t) = tools("jmap_keeps_the_contract_and_changes_nothing") else {
        return;
    };
    let server = Server::start(&t, "");
    let client = server.client("one");
    let account = client.account(contract::OWNER).unwrap();
    fill(&client, &account);
    let before = states(&client, &account);
    let mut store = Jmap::connect(&server.login("one"), contract::OWNER).unwrap();
    contract::check(&mut store, true);
    // an id looked up by a store that never listed the message
    let id = store.search(&Query::default(), 0, 1).unwrap().items[0]
        .message
        .id
        .to_string();
    let mut fresh = Jmap::connect(&server.login("one"), contract::OWNER).unwrap();
    assert_eq!(fresh.get(&id).unwrap().message.id.to_string(), id);
    assert_eq!(
        states(&client, &account),
        before,
        "reading changed something"
    );
}

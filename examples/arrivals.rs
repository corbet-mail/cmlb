// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What came into a mailbox since a state: where each mail was sent and whether its sender is
//! proven. Reads only. Settings are taken from the environment; see the README.

use cmlb::{ErrorKind, Jmap, MailEdit, MailStore};
use std::env;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let var = |name: &str| env::var(name).map_err(|_| format!("set {name}"));
    let user = var("MAIL_USER")?;
    let password = cmll::Secret::new(var("MAIL_PASSWORD")?);
    let login = cmll::Login::basic(&var("MAIL_URL")?, &user, password);
    let mut store = Jmap::connect(&login, &user)?;
    if let Ok(id) = env::var("MAIL_ENTRANCE") {
        store = store.with_entrance(&id);
    }
    let since = env::args().nth(1);
    let came = store.arrivals(since.as_deref())?;
    for handle in &came.handles {
        let hit = match store.get(handle) {
            Ok(hit) => hit,
            // gone between the two questions
            Err(e) if e.kind() == ErrorKind::NoMessage => continue,
            Err(e) => return Err(e.into()),
        };
        let to = hit.message.sent_to.as_ref().map_or("?", |a| a.as_str());
        println!("{handle}\tto {to}\t{:?}", hit.message.proof);
    }
    println!("state {}", came.state);
    Ok(())
}

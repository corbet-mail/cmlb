// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The store over JMAP for Mail (RFC 8621). The client is put into its read-only mode. The server filters,
//! sorts and counts; a search is one request. JMAP has no grouping: counting by sender or domain reads the
//! `From` of every matching message, several thousand per request.

use crate::memory::{discarded, is_folder};
use crate::note;
use crate::text::{names_address, read_html};
use crate::*;
use cml::convention::id::Id;
use cmll::{AccountId, Call, Client, Login, Value, capability};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

mod edit;
mod hand;

const USING: &[&str] = &[capability::CORE, capability::MAIL];
/// The most of one body part the server is asked for.
const BODY_BYTES: usize = 200_000;

const LIST_ID: &str = "header:List-Id:asText";
const UNSUBSCRIBE: &str = "header:List-Unsubscribe:asURLs";
const AUTO: &str = "header:Auto-Submitted:asText";
const PRECEDENCE: &str = "header:Precedence:asText";
/// Every `From` line. `from` is only the last one (RFC 8621 section 4.1.3), which is not enough to
/// say who a mail is from when there are two.
const EVERY_FROM: &str = "header:From:asAddresses:all";

const PROPERTIES: &[&str] = &[
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "messageId",
    "inReplyTo",
    "from",
    "to",
    "cc",
    "bcc",
    "replyTo",
    "receivedAt",
    "sentAt",
    "subject",
    "size",
    "preview",
    "hasAttachment",
    "attachments",
    // all lines in their order: where a line stands says who wrote it (see `note`)
    "headers",
    EVERY_FROM,
    LIST_ID,
    UNSUBSCRIBE,
    AUTO,
    PRECEDENCE,
];

fn failed(e: cmll::Error) -> Error {
    let kind = match e {
        cmll::Error::Unauthorized { status: 401 } => ErrorKind::SignIn,
        cmll::Error::ReadOnly { .. } => ErrorKind::NotAllowed,
        _ => ErrorKind::Other,
    };
    Error::new(kind, e.to_string())
}

pub struct Jmap {
    client: Client,
    /// Whose note proves a sender; see [`Jmap::with_entrance`].
    entrances: note::Entrances,
    account: AccountId,
    /// The account's name: part of every id.
    name: String,
    folders: Option<Vec<(String, Folder)>>,
    pinned: bool,
    /// Ids already looked up: id to handle.
    known: HashMap<String, String>,
}

impl Jmap {
    /// Signs in, read only, to the account of this name: every change is refused before it is sent.
    pub fn connect(login: &Login, account: &str) -> Result<Jmap> {
        let client = Client::connect(login).map_err(failed)?.read_only();
        Jmap::open(client, account)
    }

    /// The same, able to change the mail ([`MailEdit`]).
    pub fn connect_for_editing(login: &Login, account: &str) -> Result<Jmap> {
        Jmap::open(Client::connect(login).map_err(failed)?, account)
    }

    /// Names the server that takes our mail in, by the id it writes in its notes (the
    /// `authserv-id` of RFC 8601, such as `mx.example.org`). Without it no sender is proven.
    ///
    /// The note is its `ARC-Authentication-Results`. The entrance has to write one on every mail,
    /// and no mail may reach the mailbox past it: otherwise a sender's own line would be the
    /// topmost one.
    pub fn with_entrance(mut self, authserv_id: &str) -> Jmap {
        self.entrances.own = Some(authserv_id.to_owned());
        self
    }

    /// Names the server that takes mail in for another domain, for mail brought over from a
    /// mailbox there. A mail delivered to an address of exactly that domain (the topmost
    /// `Delivered-To` above the first `Received`) is judged by the topmost note if it carries this
    /// id, and by no other; any other mail by [`Jmap::with_entrance`]. Refused: a domain named
    /// twice, no domain name, an empty id.
    ///
    /// The same holds as for our own: that server has to write its note on every mail it keeps.
    pub fn with_entrance_for(mut self, domain: &str, authserv_id: &str) -> Result<Jmap> {
        self.entrances.add(domain, authserv_id)?;
        Ok(self)
    }

    fn open(client: Client, account: &str) -> Result<Jmap> {
        let id = client.account(account).map_err(failed)?;
        Ok(Jmap {
            client,
            entrances: note::Entrances::default(),
            account: id,
            name: account.to_owned(),
            folders: None,
            pinned: false,
            known: HashMap::new(),
        })
    }

    fn page_size(&self) -> usize {
        self.client.limits().max_objects_in_get.min(500)
    }

    fn call(&self, calls: &[Call]) -> Result<Vec<Value>> {
        let answers = self.client.call(USING, calls).map_err(failed)?;
        answers
            .into_iter()
            .map(|a| a.into_result().map_err(failed))
            .collect()
    }

    fn args(&self, mut more: Value) -> Value {
        more["accountId"] = json!(self.account.as_str());
        more
    }

    /// Reads all folders and their counts in one `Mailbox/get`, building full paths from `parentId`.
    fn fetch_folders(&mut self) -> Result<Vec<FolderInfo>> {
        let owner = cml::noun::Owner::Mailbox(Id::from(stable_id("mailbox", &self.name, "")));
        let got = self
            .client
            .get_all(
                &self.account,
                "Mailbox",
                &[
                    "id",
                    "name",
                    "parentId",
                    "role",
                    "totalEmails",
                    "unreadEmails",
                ],
            )
            .map_err(failed)?;
        let by_id: HashMap<&str, (&str, Option<&str>)> = got
            .list
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                let name = m["name"].as_str().unwrap_or_default();
                let parent = m["parentId"].as_str();
                Some((id, (name, parent)))
            })
            .collect();
        let mut cached = Vec::with_capacity(got.list.len());
        let mut infos = Vec::with_capacity(got.list.len());
        for m in &got.list {
            let Some(server_id) = m["id"].as_str() else {
                continue;
            };
            let mut path = Vec::new();
            let mut seen = HashSet::new();
            let mut cur = Some(server_id);
            while let Some(id) = cur {
                if !seen.insert(id) {
                    break;
                }
                let Some((name, parent)) = by_id.get(id).copied() else {
                    break;
                };
                path.push(name.to_owned());
                cur = parent;
            }
            path.reverse();
            let role = m["role"]
                .as_str()
                .and_then(|r| serde_json::from_value::<FolderRole>(json!(r)).ok());
            let id = Id::from(stable_id("folder", &self.name, &path.join("\0")));
            let folder = Folder {
                id,
                owner,
                role: role.map(Into::into),
                path,
            };
            infos.push(FolderInfo {
                folder: folder.clone(),
                total: m["totalEmails"].as_u64().unwrap_or(0) as usize,
                unread: m["unreadEmails"].as_u64().unwrap_or(0) as usize,
            });
            cached.push((server_id.to_owned(), folder));
        }
        self.folders = Some(cached);
        Ok(infos)
    }

    /// The folders, server id and folder: read at the start of every question (see `renew`), so that a
    /// long-running caller sees new, moved and renamed ones.
    fn tree(&mut self) -> Result<&[(String, Folder)]> {
        if self.folders.is_none() {
            self.fetch_folders()?;
        }
        Ok(self.folders.as_deref().expect("just read"))
    }

    fn renew(&mut self) {
        if !self.pinned {
            self.folders = None;
        }
    }

    /// Junk, trash and what lies below them, as the server names them.
    fn left_out(&mut self) -> Result<Vec<String>> {
        let tree = self.tree()?;
        let out = discarded(tree.iter().map(|(_, f)| f));
        Ok(tree
            .iter()
            .filter(|(_, f)| out.contains(&f.id))
            .map(|(i, _)| i.clone())
            .collect())
    }

    fn filter(&mut self, q: &Query) -> Result<Value> {
        let left_out = self.left_out()?;
        let tree = self.tree()?;
        let mut all = Vec::new();
        if let Some(name) = &q.folder {
            let ids: Vec<&String> = tree
                .iter()
                .filter(|(_, f)| is_folder(f, name))
                .map(|(i, _)| i)
                .collect();
            match ids.as_slice() {
                [] => return Err(Error::from(NO_FOLDER)),
                [one] => all.push(json!({"inMailbox": one})),
                many => all.push(json!({"operator": "OR",
                    "conditions": many.iter().map(|i| json!({"inMailbox": i})).collect::<Vec<_>>()})),
            }
        } else if !q.everywhere && !left_out.is_empty() {
            all.push(json!({"inMailboxOtherThan": left_out}));
        }
        if let Some(t) = &q.text {
            all.push(json!({"text": t}));
        }
        // any of the people, in any of the headers named
        for (people, headers) in [
            (&q.from, &["from"][..]),
            (&q.to, &["to", "cc", "bcc"]),
            (&q.with, &["from", "to", "cc", "bcc"]),
        ] {
            let mut any: Vec<Value> = people
                .iter()
                .flat_map(|who| headers.iter().map(move |h| json!({ *h: who })))
                .collect();
            match any.len() {
                0 => {}
                1 => all.push(any.swap_remove(0)),
                _ => all.push(json!({"operator": "OR", "conditions": any})),
            }
        }
        if let Some(t) = q.after {
            all.push(json!({"after": utc(t)}));
        }
        if let Some(t) = q.before {
            all.push(json!({"before": utc(t)}));
        }
        if q.unread {
            all.push(json!({"notKeyword": "$seen"}));
        }
        if q.notify {
            all.push(json!({"hasKeyword": "$notify"}));
        }
        if q.unanswered {
            all.push(json!({"notKeyword": "$answered"}));
        }
        if q.attachment {
            all.push(json!({"hasAttachment": true}));
        }
        Ok(match all.len() {
            0 => Value::Null,
            1 => all.swap_remove(0),
            _ => json!({"operator": "AND", "conditions": all}),
        })
    }

    fn query_call(
        &self,
        filter: &Value,
        position: usize,
        limit: usize,
        ascending: bool,
        id: &str,
    ) -> Call {
        let mut args = json!({
            "sort": [{"property": "receivedAt", "isAscending": ascending}],
            "position": position, "limit": limit, "calculateTotal": true,
        });
        if !filter.is_null() {
            args["filter"] = filter.clone();
        }
        Call::new("Email/query", self.args(args), id)
    }

    fn get_call(&self, ids: Value, properties: &[&str], id: &str) -> Call {
        let mut args = self.args(json!({"properties": properties}));
        match ids.get("resultOf") {
            Some(_) => args["#ids"] = ids,
            None => args["ids"] = ids,
        }
        Call::new("Email/get", args, id)
    }

    /// Every matching message with these properties, stopping once `each` returns `true`. The states
    /// the server answered with are returned: more than one means the mail changed on the way.
    fn scan_until(
        &mut self,
        filter: &Value,
        properties: &[&str],
        mut each: impl FnMut(&Value) -> bool,
    ) -> Result<BTreeSet<String>> {
        let size = self.page_size();
        let max_pairs = (self.client.limits().max_calls_in_request / 2).max(1);
        let mut states = BTreeSet::new();
        let mut position = 0;
        let mut known_total: Option<usize> = None;
        loop {
            // Send only one pair before the total is known so small queries do not send empty gets.
            let pairs = match known_total {
                None => 1,
                Some(total) => total
                    .saturating_sub(position)
                    .div_ceil(size)
                    .clamp(1, max_pairs),
            };
            let mut calls = Vec::new();
            for i in 0..pairs {
                let query = format!("q{i}");
                calls.push(self.query_call(filter, position + i * size, size, true, &query));
                let back = json!({"resultOf": query, "name": "Email/query", "path": "/ids"});
                calls.push(self.get_call(back, properties, &format!("g{i}")));
            }
            let answers = self.call(&calls)?;
            for pair in answers.chunks(2) {
                states.insert(state_of(&pair[0]));
                for v in pair[1]["list"].as_array().into_iter().flatten() {
                    if each(v) {
                        return Ok(states);
                    }
                }
                let total = pair[0]["total"].as_u64().unwrap_or(0) as usize;
                known_total = Some(total);
                let got = pair[0]["ids"].as_array().map_or(0, Vec::len);
                position += got;
                if position >= total || got == 0 {
                    return Ok(states);
                }
                // the server gave less than asked: go on from where it stopped
                if got < size {
                    break;
                }
            }
        }
    }

    /// Every matching message with these properties: several query-and-get pairs in one request. The states
    /// the server answered with are returned: more than one means the mail changed on the way.
    fn scan(
        &mut self,
        filter: &Value,
        properties: &[&str],
        mut each: impl FnMut(&Value),
    ) -> Result<BTreeSet<String>> {
        self.scan_until(filter, properties, |v| {
            each(v);
            false
        })
    }

    fn get_hits_chunked(&mut self, ids: &[String]) -> Result<Vec<Hit>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let size = self.page_size();
        let max_calls = self.client.limits().max_calls_in_request.max(1);
        let calls: Vec<Call> = ids
            .chunks(size)
            .enumerate()
            .map(|(i, chunk)| self.get_call(json!(chunk), PROPERTIES, &i.to_string()))
            .collect();
        let mut all = Vec::new();
        for batch in calls.chunks(max_calls) {
            for answer in self.call(batch)? {
                all.extend(self.hits(&answer["list"])?);
            }
        }
        Ok(all)
    }

    fn hit(&mut self, v: &Value) -> Result<Hit> {
        let name = self.name.clone();
        let tree = self.tree()?;
        let text = |k: &str| v[k].as_str().unwrap_or_default();
        let who = |k: &str| -> Vec<Correspondent> {
            v[k].as_array()
                .into_iter()
                .flatten()
                .map(|a| correspondent(a["name"].as_str(), a["email"].as_str().unwrap_or_default()))
                .collect()
        };
        let received = Instant::parse(text("receivedAt"))
            .map_err(|_| Error::from("the server gave a message without a time of receipt"))?;
        let header = v["messageId"][0].as_str();
        let size = v["size"].as_u64().unwrap_or(0);
        let subject = text("subject").to_owned();
        let id = message_id(&name, header, received, size, &subject);
        let flags = v["keywords"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, val)| {
                (val == true)
                    .then(|| serde_json::from_value::<Flag>(json!(k.strip_prefix('$')?)).ok())
                    .flatten()
            })
            .map(Into::into)
            .collect();
        let list_id = v[LIST_ID].as_str().map(|s| s.trim().to_owned());
        let unsubscribe = !v[UNSUBSCRIBE].is_null();
        let auto = v[AUTO]
            .as_str()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let bulk = v[PRECEDENCE]
            .as_str()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("bulk"));
        let automatic = if auto.starts_with("auto-generated") {
            Some(Automatic::Generated)
        } else if auto.starts_with("auto-replied") {
            Some(Automatic::Replied)
        } else {
            bulk.then_some(Automatic::Bulk)
        };
        let attachments = v["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| Attachment {
                id: Id::from(stable_id(
                    "attachment",
                    &name,
                    &format!("{id}\0{}", a["partId"]),
                )),
                name: a["name"].as_str().map(str::to_owned),
                media_type: a["type"]
                    .as_str()
                    .unwrap_or("application/octet-stream")
                    .to_owned(),
                size: a["size"].as_u64().unwrap_or(0),
            })
            .collect();
        let lines = || {
            v["headers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| Some((h["name"].as_str()?, h["value"].as_str()?)))
        };
        // one line with one address, or nobody in particular
        let one_from = v[EVERY_FROM]
            .as_array()
            .filter(|all| all.len() == 1)
            .and_then(|all| all[0].as_array())
            .filter(|line| line.len() == 1)
            .and_then(|line| line[0]["email"].as_str());
        let message = Message {
            id: Id::from(id),
            owner: cml::noun::Owner::Mailbox(Id::from(stable_id("mailbox", &name, ""))),
            message_id: header.map(str::to_owned),
            thread: Id::from(stable_id("thread", &name, text("threadId"))),
            folders: tree
                .iter()
                .filter(|(i, _)| v["mailboxIds"][i] == true)
                .map(|(_, f)| f.id)
                .collect(),
            from: who("from"),
            to: who("to"),
            cc: who("cc"),
            bcc: who("bcc"),
            reply_to: who("replyTo"),
            sent_to: note::sent_to(lines()),
            proof: note::proof(lines(), self.entrances.for_mail(lines()), one_from),
            sent_at: v["sentAt"].as_str().and_then(|s| Instant::parse(s).ok()),
            received_at: received,
            subject,
            size,
            flags,
            list: (list_id.is_some() || unsubscribe).then_some(ListMark {
                list_id,
                unsubscribe,
            }),
            automatic: automatic.map(Into::into),
            in_reply_to: v["inReplyTo"][0].as_str().map(str::to_owned),
            attachments,
        };
        let handle = text("id").to_owned();
        self.known.insert(id.to_string(), handle.clone());
        Ok(Hit {
            message,
            handle,
            thread: text("threadId").to_owned(),
            preview: text("preview").to_owned(),
            has_attachment: v["hasAttachment"] == true,
            undated: false,
        })
    }

    fn hits(&mut self, list: &Value) -> Result<Vec<Hit>> {
        list.as_array()
            .into_iter()
            .flatten()
            .map(|v| self.hit(v))
            .collect()
    }

    /// The handle of a key. An id cannot be turned back: the first time, the `Message-ID` of every message
    /// is read and the id of each computed.
    /// Whether the server has a mail of this id.
    fn is_handle(&self, key: &str) -> Result<bool> {
        let args = self.args(json!({"ids": [key], "properties": ["id"]}));
        let answer = self
            .client
            .call(USING, &[Call::new("Email/get", args, "g")])
            .map_err(failed)?
            .swap_remove(0)
            .into_result();
        match answer {
            Ok(answer) => Ok(answer["list"].as_array().is_some_and(|l| !l.is_empty())),
            // what is no id of this server at all
            Err(cmll::Error::Method(e)) if e.kind == "invalidArguments" => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }

    fn handle(&mut self, key: &str) -> Result<String> {
        if cml::convention::id::AnyId::parse(key).is_err() {
            return Ok(key.to_owned());
        }
        if let Some(h) = self.known.get(key) {
            return Ok(h.clone());
        }
        // a server's own id may look like one of ours (a UUID is a legal JMAP id): asked for first
        if self.is_handle(key)? {
            self.known.insert(key.to_owned(), key.to_owned());
            return Ok(key.to_owned());
        }
        let name = self.name.clone();
        let mut found = None;
        self.scan(
            &Value::Null,
            &["id", "messageId", "receivedAt", "size", "subject"],
            |v| {
                let Ok(received) = Instant::parse(v["receivedAt"].as_str().unwrap_or_default())
                else {
                    return;
                };
                let id = message_id(
                    &name,
                    v["messageId"][0].as_str(),
                    received,
                    v["size"].as_u64().unwrap_or(0),
                    v["subject"].as_str().unwrap_or_default(),
                );
                if found.is_none() && id.to_string() == key {
                    found = v["id"].as_str().map(str::to_owned);
                }
            },
        )?;
        let found = found.ok_or_else(Error::no_message)?;
        self.known.insert(key.to_owned(), found.clone());
        Ok(found)
    }
}

/// JMAP's `UTCDate`: whole seconds.
fn utc(t: Instant) -> String {
    let (date, ms) = t.utc_date();
    let s = ms / 1000;
    format!("{date}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// The text of a body as the server gave it: plain parts as they are, HTML parts made readable.
/// What [`body_text`] reads. `htmlBody` only for the links: of a mail with a plain and an HTML
/// version, `textBody` is the plain one, which need not hold the link of a button.
const TEXT_PROPERTIES: [&str; 4] = ["id", "textBody", "htmlBody", "bodyValues"];

/// Whether an HTML version beside the text holds a link a person can click.
fn html_links(v: &Value) -> bool {
    v["htmlBody"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| {
            part["type"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case("text/html"))
        })
        .filter_map(|part| v["bodyValues"][part["partId"].as_str()?]["value"].as_str())
        .any(|html| read_html(html).link)
}

fn body_text(v: &Value) -> Text {
    let parts = v["textBody"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut out = Text::default();
    let (mut all, mut hidden) = (Vec::new(), Vec::new());
    for part in parts {
        let Some(id) = part["partId"].as_str() else {
            continue;
        };
        let value = &v["bodyValues"][id];
        let Some(text) = value["value"].as_str() else {
            continue;
        };
        out.cut |= value["isTruncated"] == true;
        out.garbled |= value["isEncodingProblem"] == true;
        if part["type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("text/html"))
        {
            let read = read_html(text);
            out.partly |= read.partly;
            out.link |= read.link;
            all.push(read.text);
            if !read.hidden.is_empty() {
                hidden.push(read.hidden);
            }
        } else {
            all.push(text.replace("\r\n", "\n"));
        }
    }
    out.text = all.join("\n");
    out.hidden = hidden.join("\n");
    out.link = out.link || names_address(&out.text) || html_links(v);
    out
}

fn state_of(query_answer: &Value) -> String {
    query_answer["queryState"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Runs a pass that says which states it saw; if the mail changed under it, once more. `true`: it changed
/// that time too.
fn steady<T>(mut pass: impl FnMut() -> Result<(T, BTreeSet<String>)>) -> Result<(T, bool)> {
    let (first, states) = pass()?;
    if states.len() < 2 {
        return Ok((first, false));
    }
    let (second, states) = pass()?;
    Ok((second, states.len() > 1))
}

impl MailStore for Jmap {
    fn begin_question(&mut self) {
        self.folders = None;
        self.pinned = true;
    }

    fn folders(&mut self) -> Result<Vec<FolderInfo>> {
        self.renew();
        self.fetch_folders()
    }

    fn search(&mut self, query: &Query, offset: usize, limit: usize) -> Result<Found> {
        self.renew();
        let filter = self.filter(query)?;
        if let Some(only) = query.lists {
            return self.search_by_reading(&filter, only, offset, limit);
        }
        let limit = limit.min(self.page_size());
        let back = json!({"resultOf": "q", "name": "Email/query", "path": "/ids"});
        let answers = self.call(&[
            self.query_call(&filter, offset, limit, false, "q"),
            self.get_call(back, PROPERTIES, "g"),
        ])?;
        let total = answers[0]["total"]
            .as_u64()
            .ok_or_else(|| Error::from("the server gave no total"))?;
        let mut items = self.hits(&answers[1]["list"])?;
        // the get need not keep the query's order
        let order: Vec<&str> = answers[0]["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        items.sort_by_key(|h| order.iter().position(|i| *i == h.handle));
        items.truncate(limit);
        Ok(Found {
            items,
            total: total as usize,
            state: state_of(&answers[0]),
            changed: false,
            undated: 0,
            looked_at: 0,
        })
    }

    fn count(&mut self, query: &Query, by: Group) -> Result<Counted> {
        self.renew();
        let filter = self.filter(query)?;
        // JMAP has no grouping, and a group also says how many are unread, answered and of lists
        let (mut counted, changed) = steady(|| self.count_by_reading(query, &filter, by))?;
        counted.changed = changed;
        Ok(counted)
    }

    fn get(&mut self, key: &str) -> Result<Hit> {
        self.renew();
        let handle = self.handle(key)?;
        let answers = self.call(&[self.get_call(json!([handle]), PROPERTIES, "g")])?;
        self.hits(&answers[0]["list"])?
            .pop()
            .ok_or_else(Error::no_message)
    }

    fn thread(&mut self, key: &str) -> Result<Vec<Hit>> {
        self.renew();
        let handle = self.handle(key)?;
        let threads = self.args(
            json!({"#ids": {"resultOf": "m", "name": "Email/get", "path": "/list/*/threadId"}}),
        );
        let answers = self.call(&[
            self.get_call(json!([handle]), &["threadId"], "m"),
            Call::new("Thread/get", threads, "t"),
        ])?;
        let email_ids: Vec<String> = answers[1]["list"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|t| t["emailIds"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut all = self.get_hits_chunked(&email_ids)?;
        if all.is_empty() {
            return Err(Error::no_message());
        }
        all.sort_by(|a, b| {
            (a.message.received_at, &a.handle).cmp(&(b.message.received_at, &b.handle))
        });
        Ok(all)
    }

    fn thread_by_id(&mut self, thread: &str) -> Result<Vec<Hit>> {
        self.renew();
        let answers = self.call(&[Call::new(
            "Thread/get",
            self.args(json!({"ids": [thread]})),
            "t",
        )])?;
        let email_ids: Vec<String> = answers[0]["list"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|t| t["emailIds"].as_array().into_iter().flatten())
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut all = self.get_hits_chunked(&email_ids)?;
        if all.is_empty() {
            return Err(Error::from(NO_THREAD));
        }
        all.sort_by(|a, b| {
            (a.message.received_at, &a.handle).cmp(&(b.message.received_at, &b.handle))
        });
        Ok(all)
    }

    fn answered_by_others(&mut self, hits: &[Hit]) -> Result<Vec<bool>> {
        if hits.is_empty() {
            return Ok(Vec::new());
        }
        self.renew();
        let tree = self.tree()?;
        let sent: Vec<String> = tree
            .iter()
            .filter(|(_, f)| f.role.as_ref().and_then(|r| r.known()) == Some(&FolderRole::Sent))
            .map(|(i, _)| i.clone())
            .collect();
        let drafts: Vec<String> = tree
            .iter()
            .filter(|(_, f)| f.role.as_ref().and_then(|r| r.known()) == Some(&FolderRole::Drafts))
            .map(|(i, _)| i.clone())
            .collect();
        let excluded: Vec<String> = sent.iter().chain(&drafts).cloned().collect();
        let discarded = self.left_out()?;
        let owner = self.name.to_lowercase();
        let mut answered = vec![false; hits.len()];
        let mut tentative: Vec<SubjectReply> = Vec::new();
        let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_thread: HashMap<&str, Vec<usize>> = HashMap::new();
        for (n, h) in hits.iter().enumerate() {
            if let Some(id) = h.message.message_id.as_deref() {
                by_id.entry(clean_message_id(id)).or_default().push(n);
            }
            if !h.thread.is_empty() {
                by_thread.entry(&h.thread).or_default().push(n);
            }
        }
        let judge = |v: &Value, answered: &mut [bool], tentative: &mut Vec<SubjectReply>| {
            let subject = v["subject"].as_str().unwrap_or_default();
            let from: Vec<String> = v["from"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["email"].as_str())
                .map(str::to_lowercase)
                .collect();
            let auto = v[AUTO]
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let is_auto = auto.starts_with("auto-replied")
                || (auto.starts_with("auto-generated") && !is_meeting_reply(subject));
            if excluded.iter().any(|f| v["mailboxIds"][f] == true)
                || v["keywords"]["$draft"] == true
                || from.contains(&owner)
                || is_forward(subject)
                || is_auto
            {
                return;
            }
            let not_self = |n: usize| {
                !hits[n]
                    .message
                    .from
                    .iter()
                    .any(|c| from.contains(&address_of(c)))
            };
            let refs: Vec<&str> = ["inReplyTo", "references"]
                .iter()
                .flat_map(|k| v[*k].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .map(clean_message_id)
                .filter(|id| !id.is_empty())
                .collect();
            let has_refs = !refs.is_empty();
            for id in refs {
                for &n in by_id.get(id).into_iter().flatten() {
                    if not_self(n) {
                        answered[n] = true;
                    }
                }
            }
            // A reply that names a message answers only the named message(s).
            if has_refs {
                return;
            }
            // Junk and trash count only when In-Reply-To or References names the message.
            if discarded.iter().any(|f| v["mailboxIds"][f] == true) {
                return;
            }
            let Ok(at) = Instant::parse(v["receivedAt"].as_str().unwrap_or_default()) else {
                return;
            };
            let thread = v["threadId"].as_str().unwrap_or_default();
            let mut matched_thread = false;
            for &n in by_thread.get(thread).into_iter().flatten() {
                let h = &hits[n];
                if !h.undated && at > h.message.received_at && not_self(n) {
                    answered[n] = true;
                    matched_thread = true;
                }
            }
            if !matched_thread && (reply_subject(subject).is_some() || is_meeting_reply(subject)) {
                let matches: Vec<usize> = hits
                    .iter()
                    .enumerate()
                    .filter(|(n, h)| {
                        !h.undated
                            && at > h.message.received_at
                            && not_self(*n)
                            && subject_answers(&h.message.subject, subject)
                            && h.message
                                .to
                                .iter()
                                .chain(&h.message.cc)
                                .chain(&h.message.bcc)
                                .any(|c| from.contains(&address_of(c)))
                    })
                    .map(|(n, _)| n)
                    .collect();
                if matches.len() == 1 && !answered[matches[0]] {
                    tentative.push(SubjectReply {
                        hit: matches[0],
                        at,
                        from,
                        subject: subject.to_owned(),
                    });
                }
            }
        };

        // Hits that `judge` ignores (own mail, Sent, Drafts) cannot answer anything and need not be re-read.
        let mut seen: HashSet<String> = hits
            .iter()
            .filter(|h| {
                let m = &h.message;
                m.folders.iter().any(|f| {
                    excluded.iter().any(|ex| {
                        self.folders.as_deref().is_some_and(|tree| {
                            tree.iter().any(|(id, folder)| id == ex && folder.id == *f)
                        })
                    })
                }) || m.from.iter().any(|c| address_of(c) == owner)
            })
            .map(|h| h.handle.clone())
            .collect();
        let threads: Vec<&str> = by_thread
            .keys()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.read_threads(&threads, &mut seen, |v| {
            judge(v, &mut answered, &mut tentative);
            answered.iter().all(|a| *a)
        })?;

        // First look for cross-thread replies from each open candidate's recipients.
        if !answered.iter().all(|a| *a) {
            let mut recipients: BTreeMap<String, Instant> = BTreeMap::new();
            for (h, _) in hits
                .iter()
                .zip(&answered)
                .filter(|(h, done)| !**done && !h.undated)
            {
                let m = &h.message;
                for who in m.to.iter().chain(&m.cc).chain(&m.bcc).map(address_of) {
                    if who.contains('@') && who != owner {
                        let since = recipients.entry(who).or_insert(m.received_at);
                        *since = (*since).min(m.received_at);
                    }
                }
            }
            let recipient_filters: Vec<Value> = recipients
                .into_iter()
                .map(|(who, since)| {
                    let since =
                        Instant::from_unix_ms(since.unix_ms() - 86_400_000).unwrap_or(since);
                    let mut conds = vec![json!({"from": who}), json!({"after": utc(since)})];
                    if !excluded.is_empty() {
                        conds.push(json!({"inMailboxOtherThan": excluded}));
                    }
                    json!({"operator": "AND", "conditions": conds})
                })
                .collect();
            self.read_matching(&recipient_filters, REPLY_PROPERTIES, &mut seen, |v| {
                judge(v, &mut answered, &mut tentative);
                answered.iter().all(|a| *a)
            })?;
        }
        self.resolve_subject_replies(hits, &sent, &drafts, &owner, &mut tentative, &mut answered)?;

        // Fall back to scanning incoming mail for explicit replies from an alternate address.
        let earliest_open = hits
            .iter()
            .zip(&answered)
            .filter(|(h, done)| !**done && !h.undated && h.message.message_id.is_some())
            .map(|(h, _)| h.message.received_at)
            .min();
        if let Some(earliest) = earliest_open {
            // a day of room for a clock that is off
            let since = Instant::from_unix_ms(earliest.unix_ms() - 86_400_000).unwrap_or(earliest);
            let filter = if excluded.is_empty() {
                json!({"after": utc(since)})
            } else {
                json!({"operator": "AND", "conditions": [
                    {"after": utc(since)},
                    {"inMailboxOtherThan": excluded},
                ]})
            };
            self.scan_until(&filter, REPLY_PROPERTIES, |v| {
                let id = v["id"].as_str().unwrap_or_default();
                if seen.insert(id.to_owned()) {
                    judge(v, &mut answered, &mut tentative);
                }
                answered.iter().all(|a| *a)
            })?;
            self.resolve_subject_replies(
                hits,
                &sent,
                &drafts,
                &owner,
                &mut tentative,
                &mut answered,
            )?;
        }
        Ok(answered)
    }

    fn texts(&mut self, handles: &[String]) -> Result<Vec<Option<Text>>> {
        if handles.is_empty() {
            return Ok(Vec::new());
        }
        let handles: Vec<String> = handles
            .iter()
            .map(|h| self.handle(h))
            .collect::<Result<_>>()?;
        let chunk = self.page_size().min(50);
        let max_calls = self.client.limits().max_calls_in_request.max(1);
        let calls: Vec<Call> = handles
            .chunks(chunk)
            .enumerate()
            .map(|(i, some)| {
                let args = self.args(json!({
                    "ids": some,
                    "properties": TEXT_PROPERTIES,
                    "fetchTextBodyValues": true,
                    "fetchHTMLBodyValues": true,
                    "maxBodyValueBytes": BODY_BYTES,
                }));
                Call::new("Email/get", args, i.to_string())
            })
            .collect();
        let mut found = HashMap::new();
        for batch in calls.chunks(max_calls) {
            for answer in self.call(batch)? {
                for v in answer["list"].as_array().into_iter().flatten() {
                    let id = v["id"].as_str().unwrap_or_default().to_owned();
                    found.insert(id, body_text(v));
                }
            }
        }
        handles
            .iter()
            .map(|h| {
                found
                    .get(h)
                    .cloned()
                    .map(Some)
                    .ok_or_else(Error::no_message)
            })
            .collect()
    }

    fn full_text(&mut self, key: &str) -> Result<Option<Text>> {
        let handle = self.handle(key)?;
        // no limit asked; should the answer be more than the client takes, the beginning, marked as cut
        let mut found = match self.bodies(std::slice::from_ref(&handle), None) {
            Ok(found) => found,
            // a refused token is refused at any size: the caller renews it
            Err(e) if e.is_refused() => return Err(e),
            Err(_) => self.bodies(std::slice::from_ref(&handle), Some(BODY_BYTES))?,
        };
        found
            .remove(&handle)
            .map(Some)
            .ok_or_else(Error::no_message)
    }

    fn replied(&mut self, hits: &[Hit]) -> Result<Replies> {
        self.renew();
        let tree = self.tree()?;
        let ids = |role: FolderRole| -> Vec<String> {
            tree.iter()
                .filter(|(_, f)| f.role.as_ref().and_then(|r| r.known()) == Some(&role))
                .map(|(i, _)| i.clone())
                .collect()
        };
        let (sent, drafts) = (ids(FolderRole::Sent), ids(FolderRole::Drafts));
        let sent_folders: Vec<_> = tree
            .iter()
            .filter(|(_, f)| f.role.as_ref().and_then(|r| r.known()) == Some(&FolderRole::Sent))
            .map(|(_, f)| f.id)
            .collect();
        let marked = |h: &Hit| {
            h.message
                .flags
                .iter()
                .any(|f| f.known() == Some(&Flag::Answered))
        };
        let mut replied: Vec<bool> = hits.iter().map(marked).collect();
        let marks_only = sent.is_empty();
        let owner = self.name.to_lowercase();
        let mut mine: Vec<Value> = sent.iter().map(|i| json!({"inMailbox": i})).collect();
        if owner.contains('@') {
            mine.push(json!({"from": owner}));
        }
        if mine.is_empty() || replied.iter().all(|r| *r) {
            return Ok(Replies {
                replied,
                marks_only,
            });
        }
        let mine = json!({"operator": "OR", "conditions": mine});
        let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_thread: HashMap<&str, Vec<usize>> = HashMap::new();
        for (n, h) in hits.iter().enumerate() {
            if let Some(id) = &h.message.message_id {
                by_id.entry(id).or_default().push(n);
            }
            by_thread.entry(&h.thread).or_default().push(n);
        }
        let judge = Judge {
            hits,
            by_id,
            by_thread,
            sent,
            drafts,
            owner,
        };

        // A reply may be among the hits, and a hit does not carry what it answers: those the owner may have
        // written are read again. The others cannot be the owner's reply.
        let mut seen: HashSet<String> = hits
            .iter()
            .filter(|h| {
                let m = &h.message;
                !m.folders.iter().any(|f| sent_folders.contains(f))
                    && !m.from.iter().any(|c| address_of(c) == judge.owner)
            })
            .map(|h| h.handle.clone())
            .collect();
        // the threads of the mails not yet answered: where the server puts most replies
        let open: BTreeSet<&str> = hits
            .iter()
            .zip(&replied)
            .filter(|(h, done)| !**done && !h.thread.is_empty())
            .map(|(h, _)| h.thread.as_str())
            .collect();
        let open: Vec<&str> = open.into_iter().collect();
        self.read_threads(&open, &mut seen, |v| {
            judge.read(v, &mut replied);
            replied.iter().all(|r| *r)
        })?;

        // a reply under another subject is in another thread, and the server searches no header: the
        // owner's mail to the sender, since the mail came, is read for its references
        let mut senders: BTreeMap<String, Instant> = BTreeMap::new();
        for (h, _) in hits.iter().zip(&replied).filter(|(_, done)| !**done) {
            let m = &h.message;
            if m.message_id.is_none() {
                continue;
            }
            for who in m.from.iter().chain(&m.reply_to).map(address_of) {
                if who.contains('@') && who != judge.owner {
                    let since = senders.entry(who).or_insert(m.received_at);
                    *since = (*since).min(m.received_at);
                }
            }
        }
        let filters: Vec<Value> = senders
            .into_iter()
            .map(|(who, since)| {
                // a day of room for a clock that is off
                let since = Instant::from_unix_ms(since.unix_ms() - 86_400_000).unwrap_or(since);
                json!({"operator": "AND", "conditions": [
                    mine,
                    {"operator": "OR", "conditions": [{"to": who}, {"cc": who}]},
                    {"after": utc(since)},
                ]})
            })
            .collect();
        self.read_matching(&filters, REPLY_PROPERTIES, &mut seen, |v| {
            judge.read(v, &mut replied);
            replied.iter().all(|r| *r)
        })?;
        Ok(Replies {
            replied,
            marks_only,
        })
    }
}

/// What is read of a message that may be a reply.
const REPLY_PROPERTIES: &[&str] = &[
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "cc",
    "subject",
    "receivedAt",
    "inReplyTo",
    "references",
    AUTO,
];

/// What is read of an own message when checking whether a subject-only reply is ambiguous.
const OWN_PROPERTIES: &[&str] = &[
    "id",
    "messageId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "cc",
    "bcc",
    "subject",
    "receivedAt",
    AUTO,
    PRECEDENCE,
];

struct SubjectReply {
    hit: usize,
    at: Instant,
    from: Vec<String>,
    subject: String,
}

/// Decides what one message of the server is a reply to.
struct Judge<'a> {
    hits: &'a [Hit],
    by_id: HashMap<&'a str, Vec<usize>>,
    by_thread: HashMap<&'a str, Vec<usize>>,
    sent: Vec<String>,
    drafts: Vec<String>,
    owner: String,
}

impl Judge<'_> {
    fn read(&self, v: &Value, replied: &mut [bool]) {
        let addresses = |key: &str| -> Vec<String> {
            v[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a["email"].as_str())
                .map(str::to_lowercase)
                .collect()
        };
        let inside = |all: &[String]| all.iter().any(|i| v["mailboxIds"][i] == true);
        let automatic = v[AUTO]
            .as_str()
            .is_some_and(|s| s.trim().to_ascii_lowercase().starts_with("auto-replied"));
        if !(inside(&self.sent) || addresses("from").contains(&self.owner))
            || inside(&self.drafts)
            || v["keywords"]["$draft"] == true
            || automatic
            || is_forward(v["subject"].as_str().unwrap_or_default())
        {
            return;
        }
        let named = ["inReplyTo", "references"]
            .iter()
            .flat_map(|k| v[*k].as_array().into_iter().flatten())
            .filter_map(Value::as_str);
        for id in named {
            for &n in self.by_id.get(id).into_iter().flatten() {
                replied[n] = true;
            }
        }
        let Ok(at) = Instant::parse(v["receivedAt"].as_str().unwrap_or_default()) else {
            return;
        };
        let mut to = addresses("to");
        to.extend(addresses("cc"));
        let thread = v["threadId"].as_str().unwrap_or_default();
        for &n in self.by_thread.get(thread).into_iter().flatten() {
            let m = &self.hits[n].message;
            replied[n] |= at > m.received_at
                && m.from
                    .iter()
                    .chain(&m.reply_to)
                    .any(|c| to.contains(&address_of(c)));
        }
    }
}

impl Jmap {
    /// Every message of these threads, with what tells a reply, stopping once `each` returns `true`.
    fn read_threads(
        &mut self,
        threads: &[&str],
        skip: &mut HashSet<String>,
        mut each: impl FnMut(&Value) -> bool,
    ) -> Result<()> {
        if threads.is_empty() {
            return Ok(());
        }
        let size = self.page_size();
        let max_calls = self.client.limits().max_calls_in_request.max(1);
        let mut ids = Vec::new();
        for batch in threads.chunks(size).collect::<Vec<_>>().chunks(max_calls) {
            let calls: Vec<Call> = batch
                .iter()
                .enumerate()
                .map(|(i, some)| {
                    Call::new("Thread/get", self.args(json!({"ids": some})), i.to_string())
                })
                .collect();
            for answer in self.call(&calls)? {
                for id in answer["list"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|t| t["emailIds"].as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                {
                    if skip.insert(id.to_owned()) {
                        ids.push(id.to_owned());
                    }
                }
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        let calls: Vec<Call> = ids
            .chunks(size)
            .enumerate()
            .map(|(i, ids)| self.get_call(json!(ids), REPLY_PROPERTIES, &i.to_string()))
            .collect();
        for calls in calls.chunks(max_calls) {
            for answer in self.call(calls)? {
                for v in answer["list"].as_array().into_iter().flatten() {
                    if each(v) {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    /// Confirms tentative subject-only replies only when no other own message in the store fits.
    fn resolve_subject_replies(
        &mut self,
        hits: &[Hit],
        sent: &[String],
        drafts: &[String],
        owner: &str,
        tentative: &mut Vec<SubjectReply>,
        answered: &mut [bool],
    ) -> Result<()> {
        tentative.retain(|s| !answered[s.hit]);
        if tentative.is_empty() {
            return Ok(());
        }
        let mut own_addrs: BTreeSet<String> = BTreeSet::new();
        if owner.contains('@') {
            own_addrs.insert(owner.to_owned());
        }
        let mut recipients: BTreeMap<String, Instant> = BTreeMap::new();
        for s in tentative.iter() {
            for addr in hits[s.hit].message.from.iter().map(address_of) {
                if addr.contains('@') {
                    own_addrs.insert(addr);
                }
            }
            for who in &s.from {
                if who.contains('@') {
                    let latest = recipients.entry(who.clone()).or_insert(s.at);
                    *latest = (*latest).max(s.at);
                }
            }
        }
        let mut mine: Vec<Value> = sent.iter().map(|i| json!({"inMailbox": i})).collect();
        mine.extend(own_addrs.iter().map(|a| json!({"from": a})));
        let mut ambiguous = vec![false; tentative.len()];
        if !mine.is_empty() && !recipients.is_empty() {
            let mine = json!({"operator": "OR", "conditions": mine});
            let filters: Vec<Value> = recipients
                .into_iter()
                .map(|(who, latest)| {
                    // Add a second so truncating to whole UTC seconds cannot drop a candidate just before `latest`.
                    let before = Instant::from_unix_ms(latest.unix_ms() + 1000).unwrap_or(latest);
                    json!({"operator": "AND", "conditions": [
                        mine,
                        {"operator": "OR", "conditions": [{"to": who}, {"cc": who}, {"bcc": who}]},
                        {"before": utc(before)},
                    ]})
                })
                .collect();
            let mut own_seen = HashSet::new();
            let hits_from: Vec<Vec<String>> = tentative
                .iter()
                .map(|s| hits[s.hit].message.from.iter().map(address_of).collect())
                .collect();
            self.read_matching(&filters, OWN_PROPERTIES, &mut own_seen, |u| {
                let auto = u[AUTO]
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                let bulk = u[PRECEDENCE]
                    .as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("bulk"));
                if drafts.iter().any(|f| u["mailboxIds"][f] == true)
                    || u["keywords"]["$draft"] == true
                    || auto.starts_with("auto-generated")
                    || auto.starts_with("auto-replied")
                    || bulk
                {
                    return false;
                }
                let Ok(u_at) = Instant::parse(u["receivedAt"].as_str().unwrap_or_default()) else {
                    return false;
                };
                let u_id = u["id"].as_str().unwrap_or_default();
                let u_mid = u["messageId"][0]
                    .as_str()
                    .map(clean_message_id)
                    .filter(|id| !id.is_empty());
                let u_subject = u["subject"].as_str().unwrap_or_default();
                let emails = |key: &str| -> Vec<String> {
                    u[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|a| a["email"].as_str())
                        .map(str::to_lowercase)
                        .collect()
                };
                let u_from = emails("from");
                let mut u_rcpts = emails("to");
                u_rcpts.extend(emails("cc"));
                u_rcpts.extend(emails("bcc"));
                let u_in_sent = sent.iter().any(|f| u["mailboxIds"][f] == true);
                for (i, s) in tentative.iter().enumerate() {
                    if ambiguous[i] {
                        continue;
                    }
                    let hit = &hits[s.hit];
                    let hit_mid = hit
                        .message
                        .message_id
                        .as_deref()
                        .map(clean_message_id)
                        .filter(|id| !id.is_empty());
                    if u_id == hit.handle || (hit_mid.is_some() && u_mid == hit_mid) {
                        continue;
                    }
                    let own = u_in_sent
                        || u_from
                            .iter()
                            .any(|a| a == owner || hits_from[i].contains(a));
                    if own
                        && s.at > u_at
                        && !u_from.iter().any(|a| s.from.contains(a))
                        && subject_answers(u_subject, &s.subject)
                        && u_rcpts.iter().any(|a| s.from.contains(a))
                    {
                        ambiguous[i] = true;
                    }
                }
                ambiguous.iter().all(|a| *a)
            })?;
        }
        for (s, amb) in tentative.drain(..).zip(ambiguous) {
            if !amb {
                answered[s.hit] = true;
            }
        }
        Ok(())
    }

    /// Every message matching any of these filters, several filters to a request, stopping once `each` returns `true`.
    fn read_matching(
        &mut self,
        filters: &[Value],
        properties: &[&str],
        skip: &mut HashSet<String>,
        mut each: impl FnMut(&Value) -> bool,
    ) -> Result<()> {
        if filters.is_empty() {
            return Ok(());
        }
        let size = self.page_size();
        let max_calls = self.client.limits().max_calls_in_request.max(1);
        let mut ids = Vec::new();
        let mut overflow = Vec::new();
        for some in filters.chunks(max_calls) {
            let calls: Vec<Call> = some
                .iter()
                .enumerate()
                .map(|(i, filter)| self.query_call(filter, 0, size, false, &format!("q{i}")))
                .collect();
            for (filter, answer) in some.iter().zip(self.call(&calls)?) {
                let found: Vec<&str> = answer["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if (answer["total"].as_u64().unwrap_or(0) as usize) > found.len() {
                    overflow.push(filter);
                    continue;
                }
                for id in found {
                    if skip.insert(id.to_owned()) {
                        ids.push(id.to_owned());
                    }
                }
            }
        }
        if !ids.is_empty() {
            let calls: Vec<Call> = ids
                .chunks(size)
                .enumerate()
                .map(|(i, chunk)| self.get_call(json!(chunk), properties, &i.to_string()))
                .collect();
            for chunk in calls.chunks(max_calls) {
                for answer in self.call(chunk)? {
                    for v in answer["list"].as_array().into_iter().flatten() {
                        if each(v) {
                            return Ok(());
                        }
                    }
                }
            }
        }
        for filter in overflow {
            let mut done = false;
            self.scan_until(filter, properties, |v| {
                let id = v["id"].as_str().unwrap_or_default();
                if skip.insert(id.to_owned()) && each(v) {
                    done = true;
                    return true;
                }
                false
            })?;
            if done {
                return Ok(());
            }
        }
        Ok(())
    }

    /// The text bodies of these messages, each part cut after `max` bytes if given.
    fn bodies(&self, handles: &[String], max: Option<usize>) -> Result<HashMap<String, Text>> {
        let mut args = self.args(json!({"ids": handles, "properties": TEXT_PROPERTIES,
            "fetchTextBodyValues": true, "fetchHTMLBodyValues": true}));
        if let Some(max) = max {
            args["maxBodyValueBytes"] = json!(max);
        }
        let answers = self.call(&[Call::new("Email/get", args, "g")])?;
        Ok(answers[0]["list"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                let id = v["id"].as_str().unwrap_or_default().to_owned();
                (id, body_text(v))
            })
            .collect())
    }

    /// The folders a count by folder names: server id and path.
    fn counted_folders(&mut self, query: &Query) -> Result<Vec<(String, String)>> {
        let left_out = match query.everywhere || query.folder.is_some() {
            true => Vec::new(),
            false => self.left_out()?,
        };
        Ok(self
            .tree()?
            .iter()
            .filter(|(_, f)| query.folder.as_deref().is_none_or(|n| is_folder(f, n)))
            .filter(|(i, _)| !left_out.contains(i))
            .map(|(i, f)| (i.clone(), path_text(&f.path)))
            .collect())
    }

    /// Stalwart matches no `header` condition, so list mail is told apart here: the ids of all matches are
    /// read with their `List-Id`, then the page is fetched.
    fn search_by_reading(
        &mut self,
        filter: &Value,
        only_lists: bool,
        offset: usize,
        limit: usize,
    ) -> Result<Found> {
        let ((mut ids, state, looked_at), changed) = steady(|| {
            let mut ids = Vec::new();
            let mut looked_at = 0;
            let states = self.scan(filter, &["id", "receivedAt", LIST_ID], |v| {
                looked_at += 1;
                if v[LIST_ID].is_string() == only_lists {
                    let at = v["receivedAt"].as_str().unwrap_or_default().to_owned();
                    ids.push((at, v["id"].as_str().unwrap_or_default().to_owned()));
                }
            })?;
            let state = states.last().cloned().unwrap_or_default();
            Ok(((ids, state, looked_at), states))
        })?;
        ids.sort_by(|a, b| b.cmp(a));
        let total = ids.len();
        let page: Vec<String> = ids
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, i)| i)
            .collect();
        if page.is_empty() {
            return Ok(Found {
                items: Vec::new(),
                total,
                state,
                changed,
                undated: 0,
                looked_at,
            });
        }
        let rank: HashMap<&str, usize> = page
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i))
            .collect();
        let mut items = self.get_hits_chunked(&page)?;
        items.sort_by_key(|h| rank.get(h.handle.as_str()).copied().unwrap_or(usize::MAX));
        Ok(Found {
            items,
            total,
            state,
            changed,
            undated: 0,
            looked_at,
        })
    }

    fn count_by_reading(
        &mut self,
        query: &Query,
        filter: &Value,
        by: Group,
    ) -> Result<(Counted, BTreeSet<String>)> {
        let folders = self.counted_folders(query)?;
        let mut properties = vec!["keywords", "receivedAt", LIST_ID];
        properties.extend_from_slice(match by {
            Group::Sender | Group::Domain => &["from"],
            Group::Recipient => &["to", "cc", "bcc"],
            Group::Folder => &["mailboxIds"],
            Group::Month | Group::Year => &[],
        });
        let mut groups = Tally::default();
        let (mut total, mut looked_at) = (0, 0);
        let states = self.scan(filter, &properties, |v| {
            looked_at += 1;
            let list = v[LIST_ID].is_string();
            if query.lists.is_some_and(|only| only != list) {
                return;
            }
            total += 1;
            let who = |key: &str| -> Vec<Correspondent> {
                v[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| {
                        correspondent(a["name"].as_str(), a["email"].as_str().unwrap_or_default())
                    })
                    .collect()
            };
            let marks = Marks {
                unread: v["keywords"]["$seen"] != true,
                answered: v["keywords"]["$answered"] == true,
                list,
                at: Instant::parse(v["receivedAt"].as_str().unwrap_or_default()).ok(),
            };
            let month = marks.at.map(|at| month_number(at, query.zone.as_ref()));
            match by {
                Group::Sender | Group::Domain => sender_groups(&who("from"), by == Group::Domain)
                    .into_iter()
                    .for_each(|key| groups.add(key, &marks)),
                Group::Recipient => recipient_groups(
                    ["to", "cc", "bcc"]
                        .iter()
                        .flat_map(|k| who(k))
                        .collect::<Vec<_>>()
                        .iter(),
                )
                .into_iter()
                .for_each(|key| groups.add(key, &marks)),
                Group::Month => groups.add(month.map_or("unknown".into(), month_name), &marks),
                Group::Year => groups.add(month.map_or("unknown".into(), year_name), &marks),
                Group::Folder => {
                    for (id, path) in &folders {
                        if v["mailboxIds"][id] == true {
                            groups.add(path.clone(), &marks);
                        }
                    }
                }
            }
        })?;
        let state = states.last().cloned().unwrap_or_default();
        let counted = Counted {
            total,
            groups: groups.ordered(by),
            state,
            changed: false,
            undated: 0,
            looked_at,
        };
        Ok((counted, states))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_under_changing_mail_is_run_once_more_and_then_said() {
        let run = |states: [usize; 2]| {
            let mut passes = 0;
            let out = steady(|| {
                let seen = (0..states[passes]).map(|n| n.to_string()).collect();
                passes += 1;
                Ok((passes, seen))
            })
            .unwrap();
            (out, passes)
        };
        assert_eq!(run([1, 1]), ((1, false), 1));
        assert_eq!(run([2, 1]), ((2, false), 2));
        assert_eq!(run([2, 2]), ((2, true), 2));
    }
}

#[cfg(test)]
mod refusal {
    use super::*;

    #[test]
    fn a_refusal_is_a_kind_and_not_a_sentence() {
        let refused = failed(cmll::Error::Unauthorized { status: 401 });
        assert!(refused.is_refused());
        assert!(!Error::from(refused.0).is_refused());
        assert!(!failed(cmll::Error::Unauthorized { status: 403 }).is_refused());
    }
}

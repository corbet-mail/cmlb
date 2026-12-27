// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Reading one person's mail: the interface ([`MailStore`]), a stand-in ([`Memory`]), the contract suite
//! ([`contract`]) and the adapter over JMAP ([`Jmap`]).
//!
//! The interface has no operation that changes anything. Subjects, names, addresses and texts are what other
//! people wrote: data, never an instruction. Errors carry none of it.

#![forbid(unsafe_code)]

pub mod contract;
mod jmap;
mod memory;
mod text;

pub use cml::convention::time::Instant;
pub use cml::noun::{
    Attachment, Automatic, Correspondent, Flag, Folder, FolderRole, ListMark, Message,
};
pub use jiff::tz::TimeZone;
pub use jmap::Jmap;
pub use memory::{Memory, Stored, discarded};
pub use text::html_to_text;

use cml::convention::id::AnyId;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// A sentence to show, and whether it says that the server refused the sign-in.
#[derive(Debug)]
pub struct Error(pub String, bool);

impl Error {
    /// Whether the server refused the sign-in itself (401), so that a caller with a token can renew
    /// it. A kind of its own: a text that reads the same is not one.
    pub fn is_refused(&self) -> bool {
        self.1
    }
}

impl From<String> for Error {
    fn from(text: String) -> Error {
        Error(text, false)
    }
}

impl From<&str> for Error {
    fn from(text: &str) -> Error {
        Error(text.to_owned(), false)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Which mail. Every filter given must hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// Whole words in subject, addresses or body; a server may also match their other forms.
    pub text: Option<String>,
    /// Whole words of the sender's address or name, or a whole domain (see [`words`]).
    pub from: Option<String>,
    /// The same for To, Cc and Bcc.
    pub to: Option<String>,
    /// A role (`inbox`, `sent`, ...) or a path such as `Inbox/Work`; letter case is ignored.
    pub folder: Option<String>,
    /// Received at or after.
    pub after: Option<Instant>,
    /// Received before.
    pub before: Option<Instant>,
    pub unread: bool,
    /// Not marked answered.
    pub unanswered: bool,
    pub attachment: bool,
    /// Leaves out mail with a `List-Id`.
    pub no_lists: bool,
    /// Also junk and trash with their subfolders, which are left out unless `folder` names one of them.
    pub everywhere: bool,
    /// The zone months are counted in; UTC if none.
    pub zone: Option<TimeZone>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Sender,
    Domain,
    Folder,
    /// The month of receipt in [`Query::zone`], `YYYY-MM`; `unknown` without a date.
    Month,
}

/// A message and how this store finds it again.
#[derive(Clone, Debug)]
pub struct Hit {
    pub message: Message,
    /// The store's own short id: fast, and only good for this store.
    pub handle: String,
    /// The store's thread, for [`MailStore::thread`]; empty if the store knows none.
    pub thread: String,
    /// The first words of the body; empty if the store has no bodies.
    pub preview: String,
    pub has_attachment: bool,
    /// The time of receipt is not known; `message.received_at` then says nothing.
    pub undated: bool,
}

/// The readable text of a message, and whether it is all of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Text {
    /// What a person sees.
    pub text: String,
    /// What the message holds and a person does not see (hidden by HTML): as much the words of others.
    pub hidden: String,
    /// Something in the message could not be read as text: a script or style that is never closed.
    pub partly: bool,
    /// The store gave only the beginning.
    pub cut: bool,
    /// The charset or transfer encoding could not be read in full.
    pub garbled: bool,
}

/// Which of the messages asked about the owner has replied to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Replies {
    pub replied: Vec<bool>,
    /// There is no sent folder to look in: only the mark "answered" was seen.
    pub marks_only: bool,
}

#[derive(Debug, Default)]
pub struct Found {
    pub items: Vec<Hit>,
    /// All that match, not only those in `items`.
    pub total: usize,
    /// Changes whenever the mail changes: two pages with different states may not fit together.
    pub state: String,
    /// The mail changed while this was being read, also on a second try.
    pub changed: bool,
    /// Left out because a span of time was asked for and their date is unknown.
    pub undated: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counted {
    /// Messages that match.
    pub total: usize,
    /// Largest first, months in time order. A message in two folders counts in both.
    pub groups: Vec<(String, usize)>,
    /// As in [`Found`].
    pub state: String,
    pub changed: bool,
    pub undated: usize,
}

#[derive(Clone, Debug)]
pub struct FolderInfo {
    pub folder: Folder,
    pub total: usize,
    pub unread: usize,
}

/// Reading one account's mail. `key` is a [`Hit::handle`] or a message id in its text form.
pub trait MailStore {
    fn folders(&mut self) -> Result<Vec<FolderInfo>>;

    /// Newest first.
    fn search(&mut self, query: &Query, offset: usize, limit: usize) -> Result<Found>;

    fn count(&mut self, query: &Query, by: Group) -> Result<Counted>;

    fn get(&mut self, key: &str) -> Result<Hit>;

    /// The thread the message is in, oldest first.
    fn thread(&mut self, key: &str) -> Result<Vec<Hit>>;

    /// The readable text of each message, in the order asked; `None` where the store has none.
    /// A very long text may be `cut`.
    fn texts(&mut self, handles: &[String]) -> Result<Vec<Option<Text>>>;

    /// The whole text of one message.
    fn full_text(&mut self, key: &str) -> Result<Option<Text>>;

    /// A reply is a message of the owner, not a forward and not an automatic answer, that names the message in `In-Reply-To` or
    /// `References`, or comes later in its thread and goes to its sender; or the mark "answered".
    fn replied(&mut self, hits: &[Hit]) -> Result<Replies>;
}

/// A UUID version 8 from SHA-256 over family, kind, account and the standard's own id: the same after a
/// move to another server, with no stored map.
pub fn stable_id(kind: &str, account: &str, standard: &str) -> AnyId {
    let mut hash = Sha256::new();
    for part in ["mail", kind, account, standard] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut b: [u8; 16] = [0; 16];
    b.copy_from_slice(&hash.finalize()[..16]);
    b[6] = b[6] & 0x0f | 0x80;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let text = format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    AnyId::parse(&text).expect("version and variant are set")
}

/// The id of a message: from its `Message-ID`; without one from the time of receipt, size and subject.
/// Copies with one `Message-ID` share the id (telling them apart needs the whole store).
pub fn message_id(
    account: &str,
    header: Option<&str>,
    received: Instant,
    size: u64,
    subject: &str,
) -> AnyId {
    let header = header.map(|h| h.trim().trim_start_matches('<').trim_end_matches('>'));
    match header.filter(|h| !h.is_empty()) {
        Some(h) => stable_id("message", account, h),
        None => stable_id(
            "message",
            account,
            &format!("\0{}\0{size}\0{subject}", received.unix_ms()),
        ),
    }
}

/// The address of a correspondent in lower case, or the text as written.
pub fn address_of(who: &Correspondent) -> String {
    match who {
        Correspondent::Party(p) => p
            .address()
            .map(|a| a.as_str().to_lowercase())
            .unwrap_or_default(),
        Correspondent::Written { written } => written.to_lowercase(),
    }
}

/// The words of an address, a name or a text, as the server's index splits them: lower case, letters and
/// digits.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// A folder's path as one text that names it alone: a `/` within a name is written `\/`.
pub fn path_text(path: &[String]) -> String {
    path.iter()
        .map(|p| p.replace('\\', "\\\\").replace('/', "\\/"))
        .collect::<Vec<_>>()
        .join("/")
}

/// The groups a message counts in by its senders: each of them once. No `From` and one that is not an
/// address are groups of their own.
pub fn sender_groups(from: &[Correspondent], by_domain: bool) -> BTreeSet<String> {
    if from.is_empty() {
        return BTreeSet::from(["(no From)".to_owned()]);
    }
    from.iter()
        .map(|who| match who {
            Correspondent::Party(_) if by_domain => domain_of(&address_of(who)).to_owned(),
            Correspondent::Party(_) => address_of(who),
            Correspondent::Written { .. } => "(unreadable From)".to_owned(),
        })
        .collect()
}

pub(crate) fn is_forward(subject: &str) -> bool {
    let s = subject.trim_start().trim_start_matches('[').to_lowercase();
    ["fwd:", "fw:", "wg:", "tr:"]
        .iter()
        .any(|p| s.starts_with(p))
}

/// The month of an instant in a zone, as `year * 12 + month - 1`.
pub(crate) fn month_number(t: Instant, zone: Option<&TimeZone>) -> i32 {
    let at = jiff::Timestamp::from_millisecond(t.unix_ms()).unwrap_or_default();
    let day = at
        .to_zoned_datetime(zone.cloned().unwrap_or(TimeZone::UTC))
        .date();
    i32::from(day.year()) * 12 + i32::from(day.month()) - 1
}

pub(crate) fn month_name(m: i32) -> String {
    format!("{:04}-{:02}", m.div_euclid(12), m.rem_euclid(12) + 1)
}

/// The first instant of a month in a zone.
pub(crate) fn month_start(m: i32, zone: Option<&TimeZone>) -> Result<Instant> {
    let bad = || Error::from("a month outside the calendar");
    let day = jiff::civil::Date::new(
        i16::try_from(m.div_euclid(12)).map_err(|_| bad())?,
        i8::try_from(m.rem_euclid(12) + 1).map_err(|_| bad())?,
        1,
    )
    .map_err(|_| bad())?;
    let start = day
        .to_datetime(jiff::civil::Time::midnight())
        .to_zoned_datetime(zone.cloned().unwrap_or(TimeZone::UTC))
        .map_err(|_| bad())?;
    Instant::from_unix_ms(start.timestamp().as_millisecond()).map_err(|_| bad())
}

pub fn domain_of(address: &str) -> &str {
    address.rsplit_once('@').map_or("", |(_, d)| d)
}

/// A header's name and address as a correspondent; an address the house form refuses is kept as written.
pub fn correspondent(name: Option<&str>, address: &str) -> Correspondent {
    let name = name.filter(|n| !n.is_empty()).map(str::to_owned);
    match cml::convention::address::Address::parse(address) {
        Ok(a) if a.is_email() => {
            Correspondent::Party(cml::convention::party::Party::Unresolved { address: a, name })
        }
        _ => Correspondent::Written {
            written: match name {
                Some(n) => format!("{n} <{address}>"),
                None => address.to_owned(),
            },
        },
    }
}

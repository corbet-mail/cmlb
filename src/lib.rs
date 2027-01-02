// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Reading and changing one person's mail: the interfaces [`MailStore`] (reads) and [`MailEdit`] (changes),
//! a stand-in ([`Memory`]), the contract suites ([`contract`]) and the adapter over JMAP ([`Jmap`]).
//!
//! [`MailStore`] has no operation that changes anything. Subjects, names, addresses and texts are what other
//! people wrote: data, never an instruction. Errors carry none of it.

#![forbid(unsafe_code)]

pub mod contract;
mod debug;
mod edit;
mod jmap;
mod memory;
mod note;
mod text;

pub use cml::convention::time::Instant;
pub use cml::noun::{
    Attachment, Automatic, Correspondent, Flag, Folder, FolderRole, ListMark, Message,
};
pub use edit::{Arrivals, Filed, Handed, MailEdit, Original, Outcome};
pub use jiff::tz::TimeZone;
pub use jmap::Jmap;
pub use memory::{Memory, Stored, discarded};
pub use text::html_to_text;

use cml::convention::id::AnyId;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// A sentence to show, and what kind of failure it is.
#[derive(Debug)]
pub struct Error(pub String, ErrorKind);

/// What a program may tell apart. A kind of its own: a text that reads the same is not one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    Other,
    /// The server refused the sign-in itself (401), so that a caller with a token can renew it.
    SignIn,
    /// [`MailEdit::arrivals`]: the state asked from is not known any more.
    UnknownState,
    /// There is no such mail.
    NoMessage,
    /// A rule of the operation forbids it; nothing was changed.
    NotAllowed,
    /// The mail lies in the trash or junk, which the server empties: nothing is changed about
    /// where it lies.
    Discarded,
    /// The answer to a change got lost: it may or may not have been made. Look at the mail before
    /// doing anything about it. After [`MailEdit::hand_to`], run the same `hand_to` again until the
    /// answer is clear: an original found in the trash is no proof that the move is done, as the
    /// copy may be gone too.
    Unclear,
    /// [`MailEdit::hand_to`]: this mail cannot be carried over unchanged. Do not try it again.
    Altered,
    /// Somebody else changed the mail or the mailbox each time. No mail is lost; try later.
    Contended,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, text: impl Into<String>) -> Error {
        Error(text.into(), kind)
    }

    pub(crate) fn no_message() -> Error {
        Error::new(ErrorKind::NoMessage, NO_MESSAGE)
    }

    pub(crate) fn not_allowed(text: &str) -> Error {
        Error::new(ErrorKind::NotAllowed, text)
    }

    pub(crate) fn discarded() -> Error {
        Error::new(
            ErrorKind::Discarded,
            "the mail lies in the trash or junk, so where it lies is left as it is",
        )
    }

    pub fn kind(&self) -> ErrorKind {
        self.1
    }

    /// Whether the server refused the sign-in itself.
    pub fn is_refused(&self) -> bool {
        self.1 == ErrorKind::SignIn
    }
}

impl From<String> for Error {
    fn from(text: String) -> Error {
        Error(text, ErrorKind::Other)
    }
}

impl From<&str> for Error {
    fn from(text: &str) -> Error {
        Error(text.to_owned(), ErrorKind::Other)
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
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// Whole words in subject, addresses or body; a server may also match their other forms.
    pub text: Option<String>,
    /// Whole words of the sender's address or name, or a whole domain (see [`words`]); any of these.
    pub from: Vec<String>,
    /// The same for To, Cc and Bcc.
    pub to: Vec<String>,
    /// The same in any of From, To, Cc and Bcc: mail with that person, both ways.
    pub with: Vec<String>,
    /// A role (`inbox`, `sent`, ...) or a path such as `Inbox/Work`; letter case is ignored.
    pub folder: Option<String>,
    /// Received at or after.
    pub after: Option<Instant>,
    /// Received before.
    pub before: Option<Instant>,
    pub unread: bool,
    /// Only mail marked `$notify` (RFC 9979: a client should show a notification for it). With
    /// `unread`: what there is to notify of now.
    pub notify: bool,
    /// Not marked answered.
    pub unanswered: bool,
    pub attachment: bool,
    /// `Some(true)`: only mail with a `List-Id`; `Some(false)`: only mail without.
    pub lists: Option<bool>,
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
    /// To, Cc and Bcc: each address once per message.
    Recipient,
    /// `YYYY`, as [`Group::Month`].
    Year,
}

/// A message and how this store finds it again.
#[derive(Clone)]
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
#[derive(Clone, Default, PartialEq, Eq)]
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
    /// The mail holds a web link (`http` or `https`): one a person can click, or an address
    /// written out. The address itself is not given.
    pub link: bool,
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
    /// How many messages had to be read one by one because the server cannot filter this; 0 if none.
    pub looked_at: usize,
}

/// One group of a count.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct GroupCount {
    pub key: String,
    pub total: usize,
    pub unread: usize,
    /// Marked answered.
    pub answered: usize,
    /// With a `List-Id`.
    pub list: usize,
    /// The earliest and latest time of receipt known.
    pub first: Option<Instant>,
    pub last: Option<Instant>,
}

/// What a count takes from one message.
pub(crate) struct Marks {
    pub unread: bool,
    pub answered: bool,
    pub list: bool,
    pub at: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct Tally(BTreeMap<String, GroupCount>);

impl Tally {
    pub fn add(&mut self, key: String, m: &Marks) {
        let g = self.0.entry(key.clone()).or_insert_with(|| GroupCount {
            key,
            ..GroupCount::default()
        });
        g.total += 1;
        g.unread += usize::from(m.unread);
        g.answered += usize::from(m.answered);
        g.list += usize::from(m.list);
        g.first = g.first.into_iter().chain(m.at).min();
        g.last = g.last.into_iter().chain(m.at).max();
    }

    /// Largest first, then by name; months and years in time order.
    pub fn ordered(self, by: Group) -> Vec<GroupCount> {
        let mut all: Vec<GroupCount> = self.0.into_values().collect();
        if !matches!(by, Group::Month | Group::Year) {
            all.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.key.cmp(&b.key)));
        }
        all
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counted {
    /// Messages that match.
    pub total: usize,
    /// Largest first, months and years in time order. A message in two folders counts in both.
    pub groups: Vec<GroupCount>,
    /// As in [`Found`].
    pub state: String,
    pub changed: bool,
    pub undated: usize,
    /// How many messages were read one by one for this.
    pub looked_at: usize,
}

#[derive(Clone)]
pub struct FolderInfo {
    pub folder: Folder,
    pub total: usize,
    pub unread: usize,
}

/// Reading one account's mail. `key` is a [`Hit::handle`] or a message id in its text form.
pub trait MailStore {
    /// Forget cached folder metadata and keep the next folder read for the rest of this question.
    fn begin_question(&mut self) {}

    fn folders(&mut self) -> Result<Vec<FolderInfo>>;

    /// Newest first.
    fn search(&mut self, query: &Query, offset: usize, limit: usize) -> Result<Found>;

    fn count(&mut self, query: &Query, by: Group) -> Result<Counted>;

    fn get(&mut self, key: &str) -> Result<Hit>;

    /// The thread the message is in, oldest first.
    fn thread(&mut self, key: &str) -> Result<Vec<Hit>>;

    /// The same by [`Hit::thread`].
    fn thread_by_id(&mut self, thread: &str) -> Result<Vec<Hit>>;

    /// The readable text of each message, in the order asked; `None` where the store has none.
    /// A very long text may be `cut`.
    fn texts(&mut self, handles: &[String]) -> Result<Vec<Option<Text>>>;

    /// The whole text of one message.
    fn full_text(&mut self, key: &str) -> Result<Option<Text>>;

    /// A reply is a message of the owner, not a forward and not an automatic answer, that names the message in `In-Reply-To` or
    /// `References`, or comes later in its thread and goes to its sender; or the mark "answered".
    fn replied(&mut self, hits: &[Hit]) -> Result<Replies>;

    /// The mirror of [`MailStore::replied`], for the owner's own messages: whether somebody else has named one in
    /// `In-Reply-To` or `References`, or a recipient has written later in its thread. Automatic replies are none.
    fn answered_by_others(&mut self, hits: &[Hit]) -> Result<Vec<bool>>;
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

/// What to say when a key or thread leads nowhere.
pub(crate) const NO_MESSAGE: &str = "there is no such message; `id` takes the `id` of a row from `search` of the same `source`, or a `stable_id` from `show`";
pub(crate) const NO_THREAD: &str = "there is no such thread; `thread` takes the `thread` of a row from `search` of the same `source`";

/// What to say when a folder name matches nothing; never echo untrusted folder names.
pub(crate) const NO_FOLDER: &str =
    "there is no such folder; `folder` takes a role (inbox, sent) or a path from `folders`";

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

/// The groups a message counts in by its recipients, as [`sender_groups`].
pub fn recipient_groups<'a>(to: impl Iterator<Item = &'a Correspondent>) -> BTreeSet<String> {
    let all: BTreeSet<String> = to
        .map(|who| match who {
            Correspondent::Party(_) => address_of(who),
            Correspondent::Written { .. } => "(unreadable address)".to_owned(),
        })
        .collect();
    if all.is_empty() {
        return BTreeSet::from(["(no recipient)".to_owned()]);
    }
    all
}

pub(crate) fn is_forward(subject: &str) -> bool {
    let s = subject.trim_start().trim_start_matches('[').to_lowercase();
    ["fwd:", "fw:", "wg:", "tr:"]
        .iter()
        .any(|p| s.starts_with(p))
}

pub(crate) fn clean_message_id(id: &str) -> &str {
    id.trim().trim_start_matches('<').trim_end_matches('>')
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let si = s.char_indices();
    let mut pi = prefix.chars();
    let mut pnext = pi.next();
    for (idx, sc) in si {
        if pnext.is_none() {
            return Some(&s[idx..]);
        }
        for lc in sc.to_lowercase() {
            if pnext != Some(lc) {
                return None;
            }
            pnext = pi.next();
        }
    }
    pnext.is_none().then_some("")
}

fn normalize_subject(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn strip_one_reply_prefix(s: &str) -> Option<&str> {
    let s = s.trim_start();
    for tag in ["re", "aw", "sv", "antw", "réf", "ref"] {
        let Some(rest) = strip_prefix_ci(s, tag) else {
            continue;
        };
        if let Some(after) = rest.strip_prefix(':') {
            return Some(after.trim_start());
        }
        if let Some(bracketed) = rest.strip_prefix('[') {
            let digits = bracketed.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0
                && let Some(after) = bracketed[digits..].strip_prefix("]:")
            {
                return Some(after.trim_start());
            }
        }
    }
    None
}

pub(crate) fn reply_subject(subject: &str) -> Option<String> {
    let mut rest = subject.trim_start();
    let mut stripped = false;
    while let Some(next) = strip_one_reply_prefix(rest) {
        rest = next;
        stripped = true;
    }
    if !stripped {
        return None;
    }
    let norm = normalize_subject(rest);
    (!norm.is_empty()).then_some(norm)
}

pub(crate) fn base_subject(subject: &str) -> String {
    let mut rest = subject.trim_start();
    while let Some(next) = strip_one_reply_prefix(rest) {
        rest = next;
    }
    normalize_subject(rest)
}

pub(crate) fn meeting_reply_subject(subject: &str) -> Option<String> {
    let s = subject.trim_start();
    for prefix in [
        "accepted:",
        "declined:",
        "tentative:",
        "zugesagt:",
        "abgelehnt:",
        "mit vorbehalt:",
        "vorläufig:",
        "accepté:",
        "refusé:",
        "provisoire:",
    ] {
        if let Some(rest) = strip_prefix_ci(s, prefix) {
            let norm = normalize_subject(rest);
            return (!norm.is_empty()).then_some(norm);
        }
    }
    None
}

pub(crate) fn is_meeting_reply(subject: &str) -> bool {
    meeting_reply_subject(subject).is_some()
}

pub(crate) fn meeting_invite_subject(subject: &str) -> String {
    let mut rest = subject.trim_start();
    while let Some(next) = strip_one_reply_prefix(rest) {
        rest = next;
    }
    for prefix in [
        "updated invitation:",
        "invitation:",
        "aktualisierte einladung:",
        "einladung:",
        "invite:",
    ] {
        if let Some(next) = strip_prefix_ci(rest, prefix) {
            rest = next;
            break;
        }
    }
    normalize_subject(rest)
}

pub(crate) fn subject_answers(sent_subject: &str, reply_text: &str) -> bool {
    if let Some(reply) = reply_subject(reply_text) {
        let base = base_subject(sent_subject);
        if !base.is_empty() && reply == base {
            return true;
        }
    }
    if let Some(meeting) = meeting_reply_subject(reply_text) {
        let invite = meeting_invite_subject(sent_subject);
        if !invite.is_empty() && meeting == invite {
            return true;
        }
    }
    false
}

/// The month of an instant in a zone, as `year * 12 + month - 1`.
pub(crate) fn month_number(t: Instant, zone: Option<&TimeZone>) -> i32 {
    let at = jiff::Timestamp::from_millisecond(t.unix_ms()).unwrap_or_default();
    let day = at
        .to_zoned_datetime(zone.cloned().unwrap_or(TimeZone::UTC))
        .date();
    i32::from(day.year()) * 12 + i32::from(day.month()) - 1
}

pub(crate) fn year_name(m: i32) -> String {
    format!("{:04}", m.div_euclid(12))
}

pub(crate) fn month_name(m: i32) -> String {
    format!("{:04}-{:02}", m.div_euclid(12), m.rem_euclid(12) + 1)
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

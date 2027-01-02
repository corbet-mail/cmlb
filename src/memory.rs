// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The store held in memory: the stand-in for tests, and what a source without a server (an index of old
//! mail) is loaded into.

use crate::text::names_address;
use crate::*;
use cml::convention::id::Id;
use cml::convention::page::Open;
use std::collections::{BTreeMap, HashMap, HashSet};

mod edit;

/// One message and what a [`Message`] does not carry.
#[derive(Clone, Debug)]
pub struct Stored {
    pub message: Message,
    pub handle: String,
    pub thread: String,
    pub text: Option<String>,
    /// The `Message-ID`s of `References`.
    pub references: Vec<String>,
    /// The time of receipt is not known.
    pub undated: bool,
}

#[derive(Debug, Default)]
pub struct Memory {
    folders: Vec<Folder>,
    /// Newest first.
    mail: Vec<Stored>,
    by_key: HashMap<String, usize>,
    /// What [`MailEdit::original`] gives, by handle.
    originals: HashMap<String, Vec<u8>>,
    /// The other mailboxes of the same sign-in, by account name.
    others: BTreeMap<String, Memory>,
    /// The handle of every change, in order: a state is a place in it.
    log: Vec<String>,
    /// Counts up when the log is forgotten, so that states from before are not taken.
    era: u64,
}

/// Whether every word of `needle` is in `text`'s words. A needle without words is in nothing.
fn all_in(needle: &[String], words: &HashSet<String>) -> bool {
    !needle.is_empty() && needle.iter().all(|w| words.contains(w))
}

/// The words of one correspondent's address and name.
fn correspondent_words(c: &Correspondent) -> HashSet<String> {
    let name = match c {
        Correspondent::Party(cml::convention::party::Party::Unresolved { name, .. }) => {
            name.as_deref()
        }
        _ => None,
    };
    let mut all: HashSet<String> = words(&address_of(c)).into_iter().collect();
    all.extend(name.map(words).unwrap_or_default());
    all
}

/// The words of one header's addresses and names.
fn words_of(who: &[Correspondent]) -> HashSet<String> {
    who.iter().flat_map(correspondent_words).collect()
}

fn flag(m: &Message, f: Flag) -> bool {
    m.flags.iter().any(|x| x.known() == Some(&f))
}

/// `$notify` as a mark of a message. `cml` has no name of its own for it yet, so it comes out as
/// one it does not know, `notify`; once it does, as that.
pub(crate) fn notify_mark() -> Open<Flag> {
    serde_json::from_value(serde_json::json!("notify"))
        .unwrap_or_else(|_| Open::Unknown("notify".into()))
}

fn listed(m: &Message) -> bool {
    m.list.as_ref().is_some_and(|l| l.list_id.is_some())
}

fn role(f: &Folder) -> Option<FolderRole> {
    f.role.as_ref().and_then(|r| r.known().copied())
}

/// Whether `name` is this folder: its role or its path, letter case ignored.
pub(crate) fn is_folder(f: &Folder, name: &str) -> bool {
    let word = role(f).map(|r| format!("{r:?}").to_lowercase());
    let name = name.to_lowercase();
    word.as_deref() == Some(name.as_str()) || path_text(&f.path).to_lowercase() == name
}

/// Junk, trash and everything below them.
pub fn discarded<'a>(
    folders: impl Iterator<Item = &'a Folder> + Clone,
) -> Vec<Id<cml::id::kind::Folder>> {
    let tops: Vec<&Folder> = folders
        .clone()
        .filter(|f| matches!(role(f), Some(FolderRole::Junk | FolderRole::Trash)))
        .collect();
    folders
        .filter(|f| tops.iter().any(|t| f.path.starts_with(&t.path)))
        .map(|f| f.id)
        .collect()
}

impl Memory {
    pub fn new(folders: Vec<Folder>, mail: Vec<Stored>) -> Memory {
        let mut memory = Memory {
            folders,
            mail,
            ..Memory::default()
        };
        memory.index();
        memory
    }

    /// Brings `mail` into order and `by_key` with it.
    fn index(&mut self) {
        let mail = &mut self.mail;
        // unknown dates last
        mail.sort_by(|a, b| {
            (!b.undated, b.message.received_at, &a.handle).cmp(&(
                !a.undated,
                a.message.received_at,
                &b.handle,
            ))
        });
        let mut by_key = HashMap::new();
        // the later insert wins: of two copies the id means the earliest received
        for (i, s) in mail.iter().enumerate() {
            by_key.insert(s.message.id.to_string(), i);
        }
        for (i, s) in mail.iter().enumerate() {
            by_key.insert(s.handle.clone(), i);
        }
        self.by_key = by_key;
    }

    fn hit(&self, s: &Stored) -> Hit {
        Hit {
            message: s.message.clone(),
            handle: s.handle.clone(),
            thread: s.thread.clone(),
            preview: s
                .text
                .as_deref()
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect(),
            has_attachment: !s.message.attachments.is_empty(),
            undated: s.undated,
        }
    }

    /// The messages that match, newest first, and how many were left out only because their date is unknown.
    fn matching(&self, q: &Query) -> Result<(Vec<&Stored>, usize)> {
        let only: Option<Vec<_>> = match &q.folder {
            Some(name) => {
                let found: Vec<_> = self
                    .folders
                    .iter()
                    .filter(|f| is_folder(f, name))
                    .map(|f| f.id)
                    .collect();
                if found.is_empty() {
                    return Err(Error::from(NO_FOLDER));
                }
                Some(found)
            }
            None => None,
        };
        let left_out = if q.everywhere || only.is_some() {
            Vec::new()
        } else {
            discarded(self.folders.iter())
        };
        let wanted = |s: &Option<String>| s.as_deref().map(words);
        let text = wanted(&q.text);
        let people = |all: &[String]| all.iter().map(|p| words(p)).collect::<Vec<_>>();
        let (from, to, with) = (people(&q.from), people(&q.to), people(&q.with));
        // whether any of the people asked for matches any single correspondent in these headers
        let among = |people: &[Vec<String>], headers: &[&[Correspondent]]| {
            people.is_empty()
                || headers.iter().any(|h| {
                    h.iter().any(|c| {
                        let words = correspondent_words(c);
                        people.iter().any(|p| all_in(p, &words))
                    })
                })
        };
        let others = |s: &Stored| {
            let m = &s.message;
            only.as_ref()
                .is_none_or(|o| o.iter().any(|f| m.folders.contains(f)))
                && !m.folders.iter().all(|f| left_out.contains(f))
                && !(q.unread && flag(m, Flag::Seen))
                && (!q.notify || m.flags.contains(&notify_mark()))
                && !(q.unanswered && flag(m, Flag::Answered))
                && !(q.attachment && m.attachments.is_empty())
                && q.lists.is_none_or(|only| only == listed(m))
                && among(&from, &[&m.from])
                && among(&to, &[&m.to, &m.cc, &m.bcc])
                && among(&with, &[&m.from, &m.to, &m.cc, &m.bcc])
                && text.as_deref().is_none_or(|n| {
                    let mut all: HashSet<String> = words(&m.subject).into_iter().collect();
                    for header in [&m.from, &m.to, &m.cc, &m.bcc] {
                        all.extend(words_of(header));
                    }
                    all.extend(s.text.as_deref().map(words).unwrap_or_default());
                    all_in(n, &all)
                })
        };
        let timed = q.after.is_some() || q.before.is_some();
        let (mut found, mut undated) = (Vec::new(), 0);
        for s in self.mail.iter().filter(|s| others(s)) {
            let at = s.message.received_at;
            if timed && s.undated {
                undated += 1;
            } else if q.after.is_none_or(|t| at >= t) && q.before.is_none_or(|t| at < t) {
                found.push(s);
            }
        }
        Ok((found, undated))
    }

    fn find(&self, key: &str) -> Result<&Stored> {
        match self.by_key.get(key) {
            Some(&i) => Ok(&self.mail[i]),
            None => Err(Error::no_message()),
        }
    }
}

impl MailStore for Memory {
    fn folders(&mut self) -> Result<Vec<FolderInfo>> {
        Ok(self
            .folders
            .iter()
            .map(|f| {
                let held = || {
                    self.mail
                        .iter()
                        .filter(|s| s.message.folders.contains(&f.id))
                };
                FolderInfo {
                    folder: f.clone(),
                    total: held().count(),
                    unread: held().filter(|s| !flag(&s.message, Flag::Seen)).count(),
                }
            })
            .collect())
    }

    fn search(&mut self, query: &Query, offset: usize, limit: usize) -> Result<Found> {
        let (all, undated) = self.matching(query)?;
        Ok(Found {
            total: all.len(),
            items: all
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|s| self.hit(s))
                .collect(),
            state: self.mail.len().to_string(),
            changed: false,
            undated,
            looked_at: 0,
        })
    }

    fn count(&mut self, query: &Query, by: Group) -> Result<Counted> {
        let (all, undated) = self.matching(query)?;
        let left_out = discarded(self.folders.iter());
        let mut groups = Tally::default();
        let total = all.len();
        for s in all {
            let m = &s.message;
            let keys: Vec<String> = match by {
                Group::Sender => sender_groups(&m.from, false).into_iter().collect(),
                Group::Domain => sender_groups(&m.from, true).into_iter().collect(),
                Group::Month | Group::Year if s.undated => vec!["unknown".into()],
                Group::Month => vec![month_name(month_number(m.received_at, query.zone.as_ref()))],
                Group::Year => {
                    vec![year_name(month_number(m.received_at, query.zone.as_ref()))]
                }
                Group::Recipient => recipient_groups(m.to.iter().chain(&m.cc).chain(&m.bcc))
                    .into_iter()
                    .collect(),
                Group::Folder => self
                    .folders
                    .iter()
                    .filter(|f| m.folders.contains(&f.id))
                    .filter(|f| query.folder.as_deref().is_none_or(|n| is_folder(f, n)))
                    .filter(|f| {
                        query.everywhere || query.folder.is_some() || !left_out.contains(&f.id)
                    })
                    .map(|f| path_text(&f.path))
                    .collect(),
            };
            let marks = Marks {
                unread: !flag(m, Flag::Seen),
                answered: flag(m, Flag::Answered),
                list: listed(m),
                at: (!s.undated).then_some(m.received_at),
            };
            for key in keys {
                groups.add(key, &marks);
            }
        }
        Ok(Counted {
            total,
            groups: groups.ordered(by),
            state: self.mail.len().to_string(),
            changed: false,
            undated,
            looked_at: 0,
        })
    }

    fn get(&mut self, key: &str) -> Result<Hit> {
        self.find(key).map(|s| self.hit(s))
    }

    fn thread(&mut self, key: &str) -> Result<Vec<Hit>> {
        let one = self.find(key)?;
        if one.thread.is_empty() {
            return Ok(vec![self.hit(one)]);
        }
        Ok(self
            .mail
            .iter()
            .rev()
            .filter(|s| s.thread == one.thread)
            .map(|s| self.hit(s))
            .collect())
    }

    fn thread_by_id(&mut self, thread: &str) -> Result<Vec<Hit>> {
        let all: Vec<Hit> = self
            .mail
            .iter()
            .rev()
            .filter(|s| !thread.is_empty() && s.thread == thread)
            .map(|s| self.hit(s))
            .collect();
        if all.is_empty() {
            return Err(Error::from(NO_THREAD));
        }
        Ok(all)
    }

    fn answered_by_others(&mut self, hits: &[Hit]) -> Result<Vec<bool>> {
        if hits.is_empty() {
            return Ok(Vec::new());
        }
        let sent: Vec<_> = self
            .folders
            .iter()
            .filter(|f| role(f) == Some(FolderRole::Sent))
            .map(|f| f.id)
            .collect();
        let drafts: Vec<_> = self
            .folders
            .iter()
            .filter(|f| role(f) == Some(FolderRole::Drafts))
            .map(|f| f.id)
            .collect();
        let left_out = discarded(self.folders.iter());
        let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut by_thread: HashMap<&str, Vec<usize>> = HashMap::new();
        for (n, h) in hits.iter().enumerate() {
            if let Some(id) = h.message.message_id.as_deref() {
                by_id.entry(clean_message_id(id)).or_default().push(n);
            }
            if !h.thread.is_empty() {
                by_thread.entry(h.thread.as_str()).or_default().push(n);
            }
        }
        let mut answered = vec![false; hits.len()];
        for s in &self.mail {
            let r = &s.message;
            let auto = r.automatic.as_ref().and_then(|a| a.known());
            if r.folders
                .iter()
                .any(|f| sent.contains(f) || drafts.contains(f))
                || flag(r, Flag::Draft)
                || is_forward(&r.subject)
                || auto == Some(&Automatic::Replied)
                || (auto == Some(&Automatic::Generated) && !is_meeting_reply(&r.subject))
            {
                continue;
            }
            let from: Vec<String> = r.from.iter().map(address_of).collect();
            let not_self = |n: usize| {
                !hits[n]
                    .message
                    .from
                    .iter()
                    .any(|c| from.contains(&address_of(c)))
            };
            let refs: Vec<&str> = r
                .in_reply_to
                .as_deref()
                .into_iter()
                .chain(s.references.iter().map(String::as_str))
                .map(clean_message_id)
                .filter(|id| !id.is_empty())
                .collect();
            let has_refs = !refs.is_empty();
            for ref_id in refs {
                for &n in by_id.get(ref_id).into_iter().flatten() {
                    if not_self(n) {
                        answered[n] = true;
                    }
                }
            }
            // A reply that names a message answers only the named message(s).
            if has_refs {
                continue;
            }
            // Junk and trash count only when In-Reply-To or References names the message.
            if r.folders.iter().any(|f| left_out.contains(f)) || s.undated {
                continue;
            }
            let mut matched_thread = false;
            if !s.thread.is_empty() {
                for &n in by_thread.get(s.thread.as_str()).into_iter().flatten() {
                    let h = &hits[n];
                    if !h.undated && r.received_at > h.message.received_at && not_self(n) {
                        answered[n] = true;
                        matched_thread = true;
                    }
                }
            }
            if !matched_thread
                && (reply_subject(&r.subject).is_some() || is_meeting_reply(&r.subject))
            {
                let matches: Vec<usize> = hits
                    .iter()
                    .enumerate()
                    .filter(|(n, h)| {
                        !h.undated
                            && r.received_at > h.message.received_at
                            && not_self(*n)
                            && subject_answers(&h.message.subject, &r.subject)
                            && h.message
                                .to
                                .iter()
                                .chain(&h.message.cc)
                                .chain(&h.message.bcc)
                                .any(|c| from.contains(&address_of(c)))
                    })
                    .map(|(n, _)| n)
                    .collect();
                if matches.len() == 1 {
                    let hit = &hits[matches[0]];
                    let hit_mid = hit
                        .message
                        .message_id
                        .as_deref()
                        .map(clean_message_id)
                        .filter(|id| !id.is_empty());
                    let hit_from: Vec<String> = hit.message.from.iter().map(address_of).collect();
                    // Check the whole store so filtering `hits` cannot hide an ambiguous match.
                    let other_fits = self.mail.iter().any(|other| {
                        let om = &other.message;
                        let other_mid = om
                            .message_id
                            .as_deref()
                            .map(clean_message_id)
                            .filter(|id| !id.is_empty());
                        if other.handle == hit.handle
                            || (hit_mid.is_some() && other_mid == hit_mid)
                            || other.undated
                            || r.received_at <= om.received_at
                            || om.folders.iter().any(|f| drafts.contains(f))
                            || flag(om, Flag::Draft)
                            || om.automatic.is_some()
                        {
                            return false;
                        }
                        let own = om.folders.iter().any(|f| sent.contains(f))
                            || om.from.iter().any(|c| hit_from.contains(&address_of(c)));
                        own && !om.from.iter().any(|c| from.contains(&address_of(c)))
                            && subject_answers(&om.subject, &r.subject)
                            && om
                                .to
                                .iter()
                                .chain(&om.cc)
                                .chain(&om.bcc)
                                .any(|c| from.contains(&address_of(c)))
                    });
                    if !other_fits {
                        answered[matches[0]] = true;
                    }
                }
            }
        }
        Ok(answered)
    }

    fn texts(&mut self, handles: &[String]) -> Result<Vec<Option<Text>>> {
        handles.iter().map(|h| self.full_text(h)).collect()
    }

    fn full_text(&mut self, key: &str) -> Result<Option<Text>> {
        Ok(self.find(key)?.text.clone().map(|text| Text {
            link: names_address(&text),
            text,
            ..Text::default()
        }))
    }

    fn replied(&mut self, hits: &[Hit]) -> Result<Replies> {
        let sent: Vec<_> = self
            .folders
            .iter()
            .filter(|f| role(f) == Some(FolderRole::Sent))
            .map(|f| f.id)
            .collect();
        let own: Vec<&Stored> = self
            .mail
            .iter()
            .filter(|s| s.message.folders.iter().any(|f| sent.contains(f)))
            .filter(|s| !is_forward(&s.message.subject))
            .filter(|s| {
                s.message.automatic.as_ref().and_then(|a| a.known()) != Some(&Automatic::Replied)
            })
            .collect();
        let replied = hits
            .iter()
            .map(|h| {
                let m = &h.message;
                let id = m.message_id.as_ref();
                let senders: Vec<String> =
                    m.from.iter().chain(&m.reply_to).map(address_of).collect();
                flag(m, Flag::Answered)
                    || own.iter().any(|s| {
                        let r = &s.message;
                        let names = id.is_some_and(|id| {
                            r.in_reply_to.as_ref() == Some(id) || s.references.contains(id)
                        });
                        names
                            || (!h.thread.is_empty()
                                && s.thread == h.thread
                                && !h.undated
                                && !s.undated
                                && r.received_at > m.received_at
                                && r.to
                                    .iter()
                                    .chain(&r.cc)
                                    .any(|to| senders.contains(&address_of(to))))
                    })
            })
            .collect();
        Ok(Replies {
            replied,
            marks_only: sent.is_empty(),
        })
    }
}

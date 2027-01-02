// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What the header lines of a stored mail say: the address of ours it was sent to, and whether its
//! sender is proven. Anybody can write a header line into a mail; what counts is where it stands,
//! because a server that takes a mail writes its lines above all that came with it.
//!
//! The reading of `ARC-Authentication-Results` (RFC 8617, with the results of RFC 8601) is done
//! here: no maintained crate reads that line.

use crate::{Error, Result};
use cml::noun::{EmailAddress, Proof};

const DELIVERED: &str = "Delivered-To";
const ORIGINAL: &str = "X-Original-To";
const NOTE: &str = "ARC-Authentication-Results";
/// A server that takes a mail in writes one above what came with it.
const RECEIVED: &str = "Received";

/// The address of ours the mail was sent to. `headers` are all lines of the mail from the top,
/// name and value.
///
/// Read only above the first `Received` line: what stands there was written by the server that
/// keeps the mail, after all that came with it. A mail without such a line has no such part, and
/// nothing is told from it. There, `X-Original-To` before `Delivered-To`: a server that delivers to
/// another address than the one it was given (`shop+blue@` to the account `shop@`) may put only the
/// account into `Delivered-To`, and the tags of the address say the folder.
pub(crate) fn sent_to<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<EmailAddress> {
    let lines = delivery_lines(headers)?;
    address(lines.original.or(lines.delivered)?)
}

/// The topmost of each delivery line above the first `Received` line.
struct Delivery<'a> {
    original: Option<&'a str>,
    delivered: Option<&'a str>,
}

/// `None` for a mail without a `Received` line.
fn delivery_lines<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<Delivery<'a>> {
    let mut lines = Delivery {
        original: None,
        delivered: None,
    };
    for (name, value) in headers {
        if name.eq_ignore_ascii_case(RECEIVED) {
            return Some(lines);
        }
        if name.eq_ignore_ascii_case(ORIGINAL) {
            lines.original.get_or_insert(value);
        } else if name.eq_ignore_ascii_case(DELIVERED) {
            lines.delivered.get_or_insert(value);
        }
    }
    None
}

/// The address a delivery line holds, if it holds one.
fn address(value: &str) -> Option<EmailAddress> {
    let value = value.trim();
    let value = value
        .strip_prefix('<')
        .and_then(|v| v.strip_suffix('>'))
        .unwrap_or(value);
    EmailAddress::parse(value).ok()
}

/// Whose note counts for a mail: that of our own entrance, or, for a mail brought over from a
/// mailbox at another provider, that of the provider. The address it was delivered to says which.
///
/// Anybody can write a `Delivered-To` of that provider and a note under its id into a mail. Sent to
/// us, such a mail is still judged by our own entrance: the server that keeps it writes its own
/// `Delivered-To` above all that came with it, and only the topmost one above the first `Received`
/// is looked at. Should that line be missing, the sender's stands below a `Received` of ours; and
/// where no server of ours wrote a `Received` either, the sender's line picks the provider, but the
/// topmost note is then our entrance's, which does not carry that id: nothing is proven.
///
/// What this cannot see: a mail of the provider's mailbox on which the provider wrote no note. The
/// topmost note is then whatever the sender wrote.
#[derive(Default)]
pub(crate) struct Entrances {
    /// The id our own entrance writes its note with.
    pub own: Option<String>,
    /// A provider's mail domain, in lower case, and the id of the server that takes mail for it.
    others: Vec<(String, String)>,
}

impl Entrances {
    /// Adds another provider's server. The errors name neither.
    pub fn add(&mut self, domain: &str, authserv_id: &str) -> Result<()> {
        let domain = name_of(domain)
            .ok_or_else(|| Error::from("an entrance is set for what is no domain name"))?;
        if authserv_id.trim().is_empty() {
            return Err(Error::from("an entrance is set without its id"));
        }
        if self.others.iter().any(|(known, _)| *known == domain) {
            return Err(Error::from("two entrances are set for one domain"));
        }
        self.others.push((domain, authserv_id.to_owned()));
        Ok(())
    }

    /// The id the note of this mail has to carry. `X-Original-To` has no say: only the line that
    /// every delivery writes does.
    pub fn for_mail<'a>(
        &self,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<&str> {
        let to = delivery_lines(headers)
            .and_then(|lines| address(lines.delivered?))
            .and_then(|a| name_of(a.parts().1));
        self.others
            .iter()
            .find(|(domain, _)| Some(domain) == to.as_ref())
            .map_or(self.own.as_deref(), |(_, id)| Some(id))
    }
}

/// Whether the sender is proven, by the note of the entrance named `authserv_id`.
///
/// Only the topmost note is read, and only if it carries that id: one further down, or with
/// another id, was written by somebody else. A note that cannot be read whole by its grammar, or
/// that can be read two ways, says nothing. `from` is the address of the one `From` line of one
/// address; `None` when there is not exactly that.
pub(crate) fn proof<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    authserv_id: Option<&str>,
    from: Option<&str>,
) -> Proof {
    let Some(ours) = authserv_id else {
        return Proof::Unknown;
    };
    let note = headers
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(NOTE));
    let Some(results) = note.and_then(|(_, value)| read(value, ours)) else {
        return Proof::Unknown;
    };
    let Some(domain) = from
        .and_then(|a| a.rsplit_once('@'))
        .and_then(|a| name_of(a.1))
    else {
        return Proof::Failed;
    };
    // the entrance found the domain's own rule broken: nothing weaker stands in for it
    if results
        .iter()
        .any(|r| r.method == "dmarc" && r.result == "fail")
    {
        return Proof::Failed;
    }
    let passed = |method: &str, property: &str, proves: &dyn Fn(&str) -> bool| {
        results.iter().any(|r| {
            r.method == method
                && r.result == "pass"
                && r.domain(property).is_some_and(|d| proves(&d))
        })
    };
    let proven = |by: &str| Proof::Proven {
        by: by.to_owned(),
        domain: domain.clone(),
    };
    // a pass that names another `From` than the one read here, or none, is about another reading
    if passed("dmarc", "header.from", &|d| d == domain) {
        return proven("dmarc");
    }
    // the signing domain only: `header.i` may name anything below it
    if passed("dkim", "header.d", &|signer| covers(signer, &domain)) {
        return proven("dkim");
    }
    // the sender of the envelope, not the greeting (`smtp.helo`): as DMARC counts it
    if passed("spf", "smtp.mailfrom", &|sender| covers(sender, &domain)) {
        return proven("spf");
    }
    Proof::Failed
}

/// A domain name in lower case without a final dot; `None` if it cannot be one.
fn name_of(text: &str) -> Option<String> {
    let name = text.strip_suffix('.').unwrap_or(text).to_ascii_lowercase();
    let plain = |c: char| !c.is_whitespace() && !c.is_control() && !"@()<>[]\\\",;:".contains(c);
    (!name.is_empty()
        && name
            .split('.')
            .all(|l| !l.is_empty() && l.chars().all(plain)))
    .then_some(name)
}

/// Whether what is proven for `proven` holds for `from`: the same domain, or one above it that
/// belongs to the same organisation (never a public suffix such as `co.uk`, under which anybody
/// registers).
fn covers(proven: &str, from: &str) -> bool {
    if proven == from {
        return true;
    }
    let below = from
        .strip_suffix(proven)
        .is_some_and(|rest| rest.ends_with('.'));
    below && psl::domain_str(proven).is_some_and(|own| psl::domain_str(from) == Some(own))
}

/// One method's result in a note.
struct Resinfo {
    method: String,
    result: String,
    properties: Vec<Property>,
}

/// `ptype.property=value`, the value as the grammar reads it: a word or quoted string, or an
/// address of which the part behind the `@` is kept apart.
struct Property {
    name: String,
    value: String,
    quoted: bool,
    /// What stands behind the `@` of an address.
    at: Option<String>,
}

impl Resinfo {
    /// The domain a property names: that of an address, or the value where it is no address.
    fn domain(&self, property: &str) -> Option<String> {
        let found = self.properties.iter().find(|p| p.name == property)?;
        match &found.at {
            // `header.d` and `header.from` name a domain, not an address
            Some(_) if property.starts_with("header.") => None,
            Some(domain) => name_of(domain),
            None if found.quoted && found.value.contains('@') => None,
            None => name_of(&found.value),
        }
    }
}

/// The results of a note of the server `ours` (RFC 8617 section 4.1.1 around RFC 8601 section
/// 2.2): `i=1; server [version]; method=result [reason=text] type.property=value ...; ...`, with
/// comments and folding anywhere between. `None`: another server's, or not to be read.
fn read(value: &str, ours: &str) -> Option<Vec<Resinfo>> {
    let mut at = Cursor(value);
    let mut instance = || {
        let i = at.word("=;")?;
        at.sign('=').filter(|_| i.eq_ignore_ascii_case("i"))?;
        let number = at.word(";")?;
        at.sign(';')?;
        let digits = number.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| number.parse::<u32>().ok()).flatten()
    };
    if !(1..=50).contains(&instance()?) {
        return None;
    }
    let server = at.value(";")?.0;
    let same = |id: &str| id.trim_end_matches('.').to_ascii_lowercase();
    if same(&server) != same(ours) {
        return None;
    }
    // a version of the grammar, if given, has to be the one read here
    if !matches!(at.peek()?, None | Some(';')) && at.word(";")? != "1" {
        return None;
    }
    let mut results = Vec::new();
    while at.peek()?.is_some() {
        at.sign(';')?;
        if at.peek()?.is_none() {
            break;
        }
        results.extend(resinfo(&mut at)?);
    }
    Some(results)
}

/// One result; `Some(None)` for the word `none`, which says there is none.
fn resinfo(at: &mut Cursor) -> Option<Option<Resinfo>> {
    let method = at.word("=;/")?.to_ascii_lowercase();
    if method == "none" && matches!(at.peek()?, None | Some(';')) {
        return Some(None);
    }
    if at.sign('/').is_some() && at.word("=;")? != "1" {
        return None;
    }
    at.sign('=')?;
    let result = at.word("=;")?.to_ascii_lowercase();
    let mut properties: Vec<Property> = Vec::new();
    while !matches!(at.peek()?, None | Some(';')) {
        let mut name = at.word("=;.")?.to_ascii_lowercase();
        if name == "reason" && at.sign('=').is_some() {
            at.value(";")?;
            continue;
        }
        at.sign('.')?;
        name.push('.');
        name.push_str(&at.word("=;")?.to_ascii_lowercase());
        at.sign('=')?;
        // an address may lack its local part; a word may go on as an address after a comment
        let (value, quoted) = match at.peek()? {
            Some('@') => (String::new(), false),
            _ => at.value(";@")?,
        };
        let domain = match at.sign('@') {
            Some(()) => Some(at.value(";@")?.0),
            None => None,
        };
        if properties.iter().any(|p| p.name == name) {
            return None;
        }
        properties.push(Property {
            name,
            value,
            quoted,
            at: domain,
        });
    }
    Some(Some(Resinfo {
        method,
        result,
        properties,
    }))
}

/// A place in a header value. Comments and folding white space are skipped wherever the grammar
/// allows them: both can hold words the sender chose, which are that and nothing else.
struct Cursor<'a>(&'a str);

impl<'a> Cursor<'a> {
    /// The next character that counts, if any; `None`: a comment does not close.
    fn peek(&mut self) -> Option<Option<char>> {
        let mut depth = 0usize;
        let mut chars = self.0.char_indices();
        while let Some((n, c)) = chars.next() {
            match c {
                '(' => depth += 1,
                ')' => depth = depth.checked_sub(1)?,
                '\\' if depth > 0 => {
                    chars.next()?;
                }
                c if depth > 0 || c.is_whitespace() => {}
                c => {
                    self.0 = &self.0[n..];
                    return Some(Some(c));
                }
            }
        }
        // an error leaves the place as it is, so that it is met again by whoever asks next
        if depth > 0 {
            return None;
        }
        self.0 = "";
        Some(None)
    }

    /// Takes this character if it comes next.
    fn sign(&mut self, sign: char) -> Option<()> {
        if self.peek()? != Some(sign) {
            return None;
        }
        self.0 = &self.0[sign.len_utf8()..];
        Some(())
    }

    /// A word: up to white space, a comment, a quote or one of `ends`. Not empty.
    fn word(&mut self, ends: &str) -> Option<&'a str> {
        self.peek()?;
        let rest: &'a str = self.0;
        let end = rest
            .find(|c: char| c.is_whitespace() || "()\"".contains(c) || ends.contains(c))
            .unwrap_or(rest.len());
        self.0 = &rest[end..];
        (end > 0).then(|| &rest[..end])
    }

    /// A word or a quoted string, and which it was.
    fn value(&mut self, ends: &str) -> Option<(String, bool)> {
        if self.peek()? != Some('"') {
            return Some((self.word(ends)?.to_owned(), false));
        }
        let mut out = String::new();
        let mut chars = self.0.char_indices().skip(1);
        while let Some((n, c)) = chars.next() {
            match c {
                '"' => {
                    self.0 = &self.0[n + 1..];
                    return Some((out, true));
                }
                '\\' => out.push(chars.next()?.1),
                c => out.push(c),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRANCE: &str = "mx.example.org";

    fn to(headers: &[(&str, &str)]) -> Option<String> {
        sent_to(headers.iter().copied()).map(|a| a.as_str().to_owned())
    }

    const ARRIVED: (&str, &str) = ("Received", " by entrance.example.org");

    #[test]
    fn sent_to_is_read_above_the_first_received_line() {
        assert_eq!(
            to(&[
                ("Return-Path", " <a@example.org>"),
                ("Delivered-To", " shop+blue@example.org"),
                ARRIVED,
                ("Delivered-To", " forged+trash@example.org"),
            ]),
            Some("shop+blue@example.org".into())
        );
        assert_eq!(
            to(&[("delivered-to", " <shop@Example.ORG>"), ARRIVED]),
            Some("shop@example.org".into())
        );
        // what came with the mail stands below a server's `Received`, whatever is missing above
        for below in [
            &[ARRIVED, ("Delivered-To", " shop+forged@example.org")][..],
            &[ARRIVED, ("X-Original-To", " shop+forged@example.org")],
            // and without such a line nothing tells the server's lines from the sender's
            &[("Delivered-To", " shop+blue@example.org")],
        ] {
            assert_eq!(to(below), None, "{below:?}");
        }
        // not an address: nothing further down stands in for it
        assert_eq!(
            to(&[
                ("Delivered-To", " nobody"),
                ("Delivered-To", " shop@example.org"),
                ARRIVED
            ]),
            None
        );
        assert_eq!(to(&[("To", " shop@example.org"), ARRIVED]), None);
    }

    #[test]
    fn the_address_as_given_comes_before_the_one_delivered_to() {
        assert_eq!(
            to(&[
                ("X-Original-To", " shop+blue+red@example.org"),
                ("Delivered-To", " shop@example.org"),
                ARRIVED,
                ("X-Original-To", " shop+forged@example.org"),
            ]),
            Some("shop+blue+red@example.org".into())
        );
        assert_eq!(
            to(&[
                ("Delivered-To", " shop@example.org"),
                ARRIVED,
                ("X-Original-To", " shop+forged@example.org"),
            ]),
            Some("shop@example.org".into())
        );
    }

    #[test]
    fn the_address_delivered_to_says_whose_note_counts() {
        let mut entrances = Entrances {
            own: Some("mx.example.org".into()),
            ..Entrances::default()
        };
        entrances.add("Example.NET.", "mx.example.net").unwrap();
        let whose = |headers: &[(&str, &str)]| {
            entrances
                .for_mail(headers.iter().copied())
                .map(str::to_owned)
        };
        let (ours, theirs) = (Some("mx.example.org".into()), Some("mx.example.net".into()));
        const THEIRS: (&str, &str) = ("Delivered-To", " me@example.net");
        const OURS: (&str, &str) = ("Delivered-To", " shop@example.org");
        for delivered in [
            " me@example.net",
            " <Me+tag@EXAMPLE.Net>",
            "\r\n me@example.net",
        ] {
            let lines = [("delivered-to", delivered), ARRIVED];
            assert_eq!(whose(&lines), theirs, "{delivered:?}");
        }
        for lines in [
            // ours on top of what came with the mail, whatever that says
            &[OURS, ARRIVED, THEIRS][..],
            &[OURS, THEIRS, ARRIVED],
            &[("Delivered-To", " one@example.org"), OURS, THEIRS, ARRIVED],
            // ours missing: theirs stands below a `Received`, or there is none to stand above
            &[ARRIVED, THEIRS],
            &[THEIRS],
            &[],
            // not this line
            &[("X-Original-To", " me@example.net"), ARRIVED],
            &[("To", " me@example.net"), ARRIVED],
            // exactly that domain, and an address
            &[("Delivered-To", " me@sub.example.net"), ARRIVED],
            &[("Delivered-To", " me@net"), ARRIVED],
            &[("Delivered-To", " me@example.net.example.org"), ARRIVED],
            &[("Delivered-To", " \"me@example.net\"@example.org"), ARRIVED],
            &[("Delivered-To", " example.net"), ARRIVED],
            // what is no address does not give way to a line further down
            &[("Delivered-To", " nobody"), THEIRS, ARRIVED],
        ] {
            assert_eq!(whose(lines), ours, "{lines:?}");
        }
    }

    #[test]
    fn an_entrance_is_set_once_for_a_domain_and_with_an_id() {
        let mut entrances = Entrances::default();
        entrances.add("example.net", "mx.example.net").unwrap();
        for (domain, id) in [
            ("example.net", "mx.other.example.org"),
            ("EXAMPLE.net.", "mx.example.net"),
            ("example.org", ""),
            ("example.org", "  "),
            ("", "mx.example.net"),
            ("a@example.org", "mx.example.net"),
        ] {
            assert!(entrances.add(domain, id).is_err(), "{domain:?} {id:?}");
        }
        assert_eq!(entrances.others.len(), 1);
        // without our own entrance, only the named domain's mail is judged
        let other = [("Delivered-To", " one@example.org"), ARRIVED];
        assert_eq!(entrances.for_mail(other), None);
    }

    fn judged(note: &str, from: &str) -> Proof {
        proof(
            [("ARC-Authentication-Results", note)],
            Some(ENTRANCE),
            Some(from),
        )
    }

    fn by(method: &str, domain: &str) -> Proof {
        Proof::Proven {
            by: method.into(),
            domain: domain.into(),
        }
    }

    const FULL: &str = " i=1; mx.example.org;\r\n\tdkim=pass header.d=sender.test header.s=x header.b=\"ab+/=\";\r\n\tdmarc=pass header.from=sender.test policy.dmarc=none;\r\n\tspf=pass (mx.example.org: domain of a@sender.test designates 192.0.2.1 as permitted sender) smtp.mailfrom=a@sender.test";

    #[test]
    fn dmarc_proves_the_domain_of_from() {
        assert_eq!(judged(FULL, "a@Sender.TEST"), by("dmarc", "sender.test"));
        // about another From than the one read here, or about none
        for other in ["dmarc=pass header.from=other.test", "dmarc=pass"] {
            assert_eq!(
                judged(&format!("i=1; {ENTRANCE}; {other}"), "a@sender.test"),
                Proof::Failed,
                "{other}"
            );
        }
        // comments and folding stand wherever the grammar lets them
        assert_eq!(
            judged(
                " i = 2 (x) ;MX.Example.ORG 1;\r\n DMARC/1 (y)= (z) Pass header (a; dmarc=fail) . from\r\n\t= Sender.test reason=\"a; b\";",
                "a@sender.test"
            ),
            by("dmarc", "sender.test")
        );
        // the domain's own rule was found broken: a signature of a domain above is no way round
        assert_eq!(
            judged(
                "i=1; mx.example.org; dmarc=fail header.from=news.sender.test; dkim=pass header.d=sender.test; spf=pass smtp.mailfrom=sender.test",
                "a@news.sender.test"
            ),
            Proof::Failed
        );
    }

    #[test]
    fn dkim_and_spf_prove_the_domain_and_what_lies_below_it_in_one_organisation() {
        for (method, property) in [("dkim", "header.d="), ("spf", "smtp.mailfrom=bounce@")] {
            let note = |domain: &str| format!("i=1; {ENTRANCE}; {method}=pass {property}{domain}");
            assert_eq!(
                judged(&note("sender.test"), "a@sender.test"),
                by(method, "sender.test")
            );
            assert_eq!(
                judged(&note("sender.test"), "a@news.sender.test"),
                by(method, "news.sender.test")
            );
            for other in [
                // below `From`, beside it, another one that ends alike, a public suffix
                "mail.news.sender.test",
                "other.sender.test",
                "ender.test",
                "test",
                "other.test",
            ] {
                assert_eq!(
                    judged(&note(other), "a@news.sender.test"),
                    Proof::Failed,
                    "{method} {other}"
                );
            }
            assert_eq!(judged(&note("co.uk"), "a@shop.co.uk"), Proof::Failed);
            assert_eq!(
                judged(&note("github.io"), "a@shop.github.io"),
                Proof::Failed
            );
        }
        // an address as the sender of the envelope, also one with a comment in it: what stands
        // behind the `@` is the domain
        for from in [
            "a@sender.test",
            "@sender.test",
            "\"a b\"@sender.test",
            "x (y) @ sender.test",
        ] {
            assert_eq!(
                judged(
                    &format!("i=1; mx.example.org; spf=pass smtp.mailfrom={from}"),
                    "a@sender.test"
                ),
                by("spf", "sender.test"),
                "{from}"
            );
        }
        // the local part is no domain, whatever it looks like
        for from in [
            "sender.test(x)@other.test",
            "sender.test @other.test",
            "\"sender.test\" @other.test",
            "\"a@sender.test\"",
        ] {
            assert_eq!(
                judged(
                    &format!("i=1; mx.example.org; spf=pass smtp.mailfrom={from}"),
                    "a@sender.test"
                ),
                Proof::Failed,
                "{from}"
            );
        }
        // the signer named is the one that counts, and the greeting is not the sender
        for note in [
            "dkim=pass header.i=@sender.test",
            "dkim=pass header.d=a@sender.test",
            "dkim=pass header.d=other.test header.i=@sender.test",
            "spf=pass smtp.helo=sender.test",
            "dkim=fail header.d=sender.test; spf=softfail smtp.mailfrom=sender.test; dmarc=fail",
            "none",
        ] {
            assert_eq!(
                judged(&format!("i=1; {ENTRANCE}; {note}"), "a@sender.test"),
                Proof::Failed,
                "{note}"
            );
        }
        // one good signature among several
        assert_eq!(
            judged(
                "i=1; mx.example.org; dkim=pass header.d=other.test; dkim=pass header.d=sender.test",
                "a@sender.test"
            ),
            by("dkim", "sender.test")
        );
    }

    #[test]
    fn words_of_the_sender_inside_a_note_are_not_results() {
        for note in [
            "spf=fail (x; dmarc=pass) smtp.mailfrom=a@sender.test",
            "spf=fail (a \\) ; dmarc=pass) smtp.mailfrom=a@sender.test",
            "spf=fail smtp.mailfrom=\"; dmarc=pass\"@sender.test",
            "dkim=fail header.d=\"x \\\"; dmarc=pass\"",
        ] {
            assert_eq!(
                judged(&format!("i=1; {ENTRANCE}; {note}"), "a@sender.test"),
                Proof::Failed,
                "{note}"
            );
        }
        // and one that does not read whole, or reads two ways, is not read at all
        for note in [
            "dmarc=pass header.from=sender.test (",
            "dmarc=pass header.from=\"sender.test",
            "dmarc=pass header.from=sender.test )",
            "dmarc=pass header.from=sender.test header.from=other.test",
            "dmarc=pass header.from sender.test",
            "dmarc=pass header.from=sender.test stray",
            "dmarc/2=pass header.from=sender.test",
            "dmarc header.from=sender.test",
            "dmarc=pass header.from=sender.test; ; none",
        ] {
            assert_eq!(
                judged(&format!("i=1; {ENTRANCE}; {note}"), "a@sender.test"),
                Proof::Unknown,
                "{note}"
            );
        }
    }

    #[test]
    fn only_the_topmost_note_of_our_own_entrance_counts() {
        let good = "i=1; mx.example.org; dmarc=pass header.from=sender.test";
        let other = "i=2; mx.other.test; dmarc=pass";
        let name = "ARC-Authentication-Results";
        let from = Some("a@sender.test");
        assert_eq!(proof([(name, good)], None, from), Proof::Unknown);
        assert_eq!(
            proof([(name, other), (name, good)], Some(ENTRANCE), from),
            Proof::Unknown
        );
        assert_eq!(
            proof([("Authentication-Results", good)], Some(ENTRANCE), from),
            Proof::Unknown
        );
        for unreadable in [
            "i=0; mx.example.org; dmarc=pass header.from=sender.test",
            "i=51; mx.example.org; dmarc=pass header.from=sender.test",
            "i=+1; mx.example.org; dmarc=pass header.from=sender.test",
            "i=one; mx.example.org; dmarc=pass header.from=sender.test",
            "i=1; mx.example.org 2; dmarc=pass header.from=sender.test",
            "mx.example.org; dmarc=pass",
            "i=1; mx.example.org.other.test; dmarc=pass",
            "i=1",
            "",
        ] {
            assert_eq!(
                proof([(name, unreadable)], Some(ENTRANCE), from),
                Proof::Unknown,
                "{unreadable}"
            );
        }
    }

    #[test]
    fn a_mail_without_exactly_one_sender_is_not_proven() {
        let note = (
            "ARC-Authentication-Results",
            "i=1; mx.example.org; dmarc=pass",
        );
        assert_eq!(proof([note], Some(ENTRANCE), None), Proof::Failed);
    }
}

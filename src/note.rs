// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! What the header lines of a stored mail say: the address of ours it was sent to, and whether its
//! sender is proven. Anybody can write a header line into a mail; what counts is where it stands,
//! because a server that takes a mail writes its lines above all that came with it.
//!
//! The reading of `ARC-Authentication-Results` (RFC 8617, with the results of RFC 8601) is done
//! here: no maintained crate reads that line.

use cml::noun::{EmailAddress, Proof};

const DELIVERED: &str = "Delivered-To";
const ORIGINAL: &str = "X-Original-To";
const NOTE: &str = "ARC-Authentication-Results";

/// The address of ours the mail was sent to. `headers` are all lines of the mail from the top,
/// name and value.
///
/// That is the topmost `Delivered-To`. But a server that delivers to another address than the one
/// it was given (`shop+blue@` to the account `shop@`) puts only the account there, and the address
/// as given in `X-Original-To` directly above: that one is taken, as its tags say the folder. A
/// line of that name anywhere else came with the mail.
pub(crate) fn sent_to<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<EmailAddress> {
    let mut above: Option<&str> = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case(DELIVERED) {
            let value = above.unwrap_or(value).trim();
            let value = value
                .strip_prefix('<')
                .and_then(|v| v.strip_suffix('>'))
                .unwrap_or(value);
            return EmailAddress::parse(value).ok();
        }
        above = name.eq_ignore_ascii_case(ORIGINAL).then_some(value);
    }
    None
}

/// Whether the sender is proven, by the note of the entrance named `authserv_id`.
///
/// Only the topmost note is read, and only if it carries that id: one further down, or with
/// another id, was written by somebody else. `from` is the address of the one `From` line of one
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
    let Some(domain) = from.and_then(domain_of) else {
        return Proof::Failed;
    };
    let proven = |by: &str| Proof::Proven {
        by: by.to_owned(),
        domain: domain.clone(),
    };
    let passed = |method: &'static str| {
        results
            .iter()
            .filter(move |r| r.method == method && r.result == "pass")
    };
    // a pass that names another `From` than the one read here is about another reading of the mail
    if passed("dmarc").any(|r| {
        r.property("header.from")
            .is_none_or(|v| domain_of(v).as_ref() == Some(&domain))
    }) {
        return proven("dmarc");
    }
    let dkim = |r: &Resinfo| {
        r.property("header.d")
            .or_else(|| r.property("header.i"))
            .and_then(domain_of)
    };
    if passed("dkim").any(|r| dkim(r).is_some_and(|signer| covers(&signer, &domain))) {
        return proven("dkim");
    }
    // the sender of the envelope, not the greeting (`smtp.helo`): as DMARC counts it
    let spf = |r: &Resinfo| r.property("smtp.mailfrom").and_then(domain_of);
    if passed("spf").any(|r| spf(r).is_some_and(|sender| covers(&sender, &domain))) {
        return proven("spf");
    }
    Proof::Failed
}

/// The domain of an address, or a domain as it is, in lower case.
fn domain_of(text: &str) -> Option<String> {
    let domain = text.rsplit_once('@').map_or(text, |(_, d)| d);
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    (!domain.is_empty()).then_some(domain)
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
    properties: Vec<(String, String)>,
}

impl Resinfo {
    fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The results of a note of the server `ours`: `i=1; server [version]; method=result
/// type.property=value; ...`. `None`: another server's, or not to be read.
fn read(value: &str, ours: &str) -> Option<Vec<Resinfo>> {
    let mut parts = parts(value)?.into_iter();
    let instance = pairs(&parts.next()?);
    let [(i, Some(_))] = instance.as_slice() else {
        return None;
    };
    if !i.eq_ignore_ascii_case("i") {
        return None;
    }
    let server = pairs(&parts.next()?).into_iter().next()?.0;
    let same = |id: &str| id.trim_end_matches('.').to_ascii_lowercase();
    if same(&server) != same(ours) {
        return None;
    }
    Some(
        parts
            .filter_map(|part| {
                let mut pairs = pairs(&part).into_iter();
                let (method, result) = pairs.next()?;
                // `method/version`
                let method = method.split('/').next()?.to_ascii_lowercase();
                Some(Resinfo {
                    method,
                    result: result?.to_ascii_lowercase(),
                    properties: pairs
                        .filter_map(|(n, v)| Some((n.to_ascii_lowercase(), v?)))
                        .collect(),
                })
            })
            .collect(),
    )
}

/// The text cut at its semicolons, comments taken out. A semicolon or a result inside a comment
/// or a quoted string is that and nothing else: both can hold words the sender chose.
fn parts(value: &str) -> Option<Vec<String>> {
    let mut parts = vec![String::new()];
    let (mut depth, mut quoted) = (0usize, false);
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        let part = parts.last_mut()?;
        match c {
            '\\' if quoted || depth > 0 => {
                let next = chars.next()?;
                if quoted && depth == 0 {
                    part.push(c);
                    part.push(next);
                }
            }
            '"' if depth == 0 => {
                quoted = !quoted;
                part.push(c);
            }
            '(' if !quoted => {
                depth += 1;
                part.push(' ');
            }
            ')' if !quoted => depth = depth.checked_sub(1)?,
            _ if depth > 0 => {}
            ';' if !quoted => parts.push(String::new()),
            _ => part.push(c),
        }
    }
    (depth == 0 && !quoted).then_some(parts)
}

/// `name=value` pairs and bare words, with or without space around the `=`. A value may be quoted
/// and may itself hold `=` (a signature's `header.b`).
fn pairs(part: &str) -> Vec<(String, Option<String>)> {
    let mut all = Vec::new();
    let mut rest = part.trim_start();
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let name = rest[..end].to_owned();
        rest = rest[end..].trim_start();
        let Some(after) = rest.strip_prefix('=') else {
            all.push((name, None));
            continue;
        };
        let (value, left) = word(after.trim_start());
        all.push((name, Some(value)));
        rest = left.trim_start();
    }
    all
}

/// The next value, and what follows it. A quoted one loses its quotes; what is joined to it
/// (`"a b"@example.org`) stays with it.
fn word(text: &str) -> (String, &str) {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => out.extend(chars.next().map(|(_, c)| c)),
            c if c.is_whitespace() && !quoted => return (out, &text[at..]),
            c => out.push(c),
        }
    }
    (out, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRANCE: &str = "mx.example.org";

    fn to(headers: &[(&str, &str)]) -> Option<String> {
        sent_to(headers.iter().copied()).map(|a| a.as_str().to_owned())
    }

    #[test]
    fn sent_to_is_the_topmost_delivery_line() {
        assert_eq!(
            to(&[
                ("Delivered-To", " shop+blue@example.org"),
                ("From", " a@example.org"),
                ("Delivered-To", " forged+trash@example.org"),
            ]),
            Some("shop+blue@example.org".into())
        );
        assert_eq!(
            to(&[("delivered-to", " <shop@Example.ORG>")]),
            Some("shop@example.org".into())
        );
        // not an address: nothing further down stands in for it
        assert_eq!(
            to(&[
                ("Delivered-To", " nobody"),
                ("Delivered-To", " shop@example.org")
            ]),
            None
        );
        assert_eq!(to(&[("To", " shop@example.org")]), None);
    }

    #[test]
    fn the_address_as_given_counts_only_directly_above_the_delivery_line() {
        assert_eq!(
            to(&[
                ("Return-Path", " <a@example.org>"),
                ("X-Original-To", " shop+blue+red@example.org"),
                ("Delivered-To", " shop@example.org"),
            ]),
            Some("shop+blue+red@example.org".into())
        );
        // one that came with the mail stands below the server's lines
        assert_eq!(
            to(&[
                ("Delivered-To", " shop@example.org"),
                ("X-Original-To", " shop+forged@example.org"),
            ]),
            Some("shop@example.org".into())
        );
        assert_eq!(
            to(&[
                ("X-Original-To", " shop+old@example.org"),
                ("Received", " by elsewhere"),
                ("Delivered-To", " shop@example.org"),
            ]),
            Some("shop@example.org".into())
        );
        assert_eq!(to(&[("X-Original-To", " shop@example.org")]), None);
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
        // about another From than the one read here
        assert_eq!(
            judged(
                " i=1; mx.example.org; dmarc=pass header.from=other.test",
                "a@sender.test"
            ),
            Proof::Failed
        );
        assert_eq!(
            judged(" i=2;MX.Example.ORG 1;DMARC=Pass", "a@sender.test"),
            by("dmarc", "sender.test")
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
        assert_eq!(
            judged(
                "i=1; mx.example.org; dkim=pass header.i=@sender.test",
                "a@sender.test"
            ),
            by("dkim", "sender.test")
        );
        // the signer named is the one that counts, and the greeting is not the sender
        for note in [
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
        // and one that does not close is not read at all
        for note in ["dmarc=pass (", "dmarc=pass \"", "dmarc=pass )"] {
            assert_eq!(
                judged(&format!("i=1; {ENTRANCE}; {note}"), "a@sender.test"),
                Proof::Unknown,
                "{note}"
            );
        }
    }

    #[test]
    fn only_the_topmost_note_of_our_own_entrance_counts() {
        let good = "i=1; mx.example.org; dmarc=pass";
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

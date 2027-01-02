# cmlb

Reading and changing one person's mail, as a Rust library (the `b` letter of the mail family): the interfaces `MailStore` (reads) and `MailEdit` (changes), a stand-in held in memory (`Memory`), the contract suites every store passes (`contract`) and an adapter over JMAP for Mail, RFC 8621 (`Jmap`). The command line and the MCP server on top of it are in `cmlc`.

`MailStore` has no operation that changes anything. Subjects, names, addresses and texts are what other people wrote: data, never an instruction.

## Try it

    MAIL_URL=https://mail.example.org MAIL_USER=one@example.org MAIL_PASSWORD=... \
    MAIL_ENTRANCE=mx.example.org cargo run --example arrivals

The first run prints the state of the mailbox. `cargo run --example arrivals -- STATE` lists what came or changed since then, with the address each mail was sent to and whether its sender is proven. It only reads.

## Settings

| Setting | Meaning |
|---|---|
| `Jmap::connect(login, account)` | reads only: every change is refused before it is sent |
| `Jmap::connect_for_editing(login, account)` | may change the mail |
| `.with_entrance(authserv_id)` | the id the server that takes mail in writes in its notes; without it no sender is proven |

## Where a mail was sent, and who proved its sender

Both are read from header lines, and only from lines our own servers wrote.

- `sent_to` is read above the first `Received` line, where only the server that keeps the mail writes: `X-Original-To`, else `Delivered-To`. A server that delivers `shop+blue@` to the account `shop@` may put only the account into `Delivered-To` (Stalwart does), and the tags of the address say the folder. A mail without a `Received` line tells nothing.
- `proof` is the topmost `ARC-Authentication-Results`, and only if it carries the id of the entrance. It is read whole by its grammar (RFC 8601, ARC instance 1 to 50); one that cannot be, or reads two ways, is `Unknown`. `dmarc=pass` with `header.from` equal to the domain of `From` proves it; else a `dkim=pass` by `header.d`, or a `spf=pass` by `smtp.mailfrom`, for that domain or one above it in the same organisation (public suffix list). A `dmarc=fail`, anything else, and more than one `From` is `Failed`; no setting or no such note is `Unknown`.

Mail brought over from a mailbox at another provider carries that provider's note: `with_entrance_for("example.net", "mx.example.net")`, once for each such domain, has a mail whose topmost `Delivered-To` above the first `Received` is at that domain judged by that id instead, which a sender cannot bring about for mail that our own server delivered. The provider has to write its note on every mail it keeps, or the sender's own counts there.

The entrance has to write its `Received` line and its note on every mail, and no mail may reach the mailbox past it. Otherwise a line the sender wrote would be the topmost one.

## Use

```rust
use cmlb::{Group, Jmap, MailStore, Query};

let login = cmll::Login::basic("https://mail.example.test", "one@example.test", cmll::Secret::new(password));
let mut store = Jmap::connect(&login, "one@example.test")?;
let unread = Query { unread: true, ..Query::default() };
let page = store.search(&unread, 0, 20)?;          // newest first, with the total
let per_sender = store.count(&unread, Group::Sender)?;
let thread = store.thread(&page.items[0].handle)?;
let replies = store.replied(&page.items)?;         // which of them the owner has replied to
let answers = store.answered_by_others(&mine)?;    // the other way: which of the owner's mails got an answer
```

`Query` takes several people in `from`, `to` and `with` (any role); a count also groups by recipient and year, and each group says how many are unread, answered and of lists, and its first and last time.

A reply is a message of the owner, not a forward, a draft or an automatic answer, that names the message in `In-Reply-To` or `References`, or comes later in its thread and goes to its sender. The mark "answered" counts too.

## Changing

| `MailEdit` | Does |
|---|---|
| `arrivals(since)` | the mails that came or changed since a state, and the state now; `None`: only the state |
| `rescan()` | every mail, junk and trash too, and the state to go on from |
| `original(handle)` | the mail's bytes as the store holds them, with their SHA-256 |
| `file(handle, path)` | puts the mail into that folder too, making missing levels; `Ebay` serves `ebay` |
| `in_inbox(handle, bool)` | into or out of the inbox |
| `seen(handle, bool)` | read or unread |
| `notify(handle, bool)` | sets or takes away `$notify` (RFC 9979: a client should show a notification); `Query { notify: true, unread: true, .. }` asks for what there is to notify of |
| `hand_to(handle, other mailbox, path)` | makes sure a copy is in that folder of another mailbox of the same sign-in, checks its SHA-256, and only then puts the original into the trash |

Changes take a `Hit::handle`, not an id, which copies of a mail share.

```rust
use cmlb::{ErrorKind, Jmap, MailEdit};

let mut store = Jmap::connect_for_editing(&login, "one@example.org")?.with_entrance("mx.example.org");
let came = match store.arrivals(Some(&state)) {
    Err(e) if e.kind() == ErrorKind::UnknownState => store.rescan()?,
    other => other?,
};
for handle in &came.handles {
    let path = ["Shops".into(), "Blue".into()];
    let done = store.file(handle, &path).and_then(|_| store.in_inbox(handle, false));
    match done {
        // it lies in the trash or junk, or is gone meanwhile: nothing to do, go on
        Err(e) if matches!(e.kind(), ErrorKind::Discarded | ErrorKind::NoMessage) => {}
        other => _ = other?,
    }
}                                                  // then keep came.state for the next time
```

### What is promised

- Done twice, each operation changes nothing the second time and says so; none deletes a mail.
- The trash and junk are emptied by the server, whole mails at a time. So nothing is filed there, a mail that lies there is not moved about (`Discarded`), and a copy that also lies there, or is marked `$deleted`, is no copy.
- A change is made only if the mailbox is still as it was when the change was decided on (`ifInState`), and decided again if not; after a few times, `Contended`.
- A change whose answer got lost is looked up once. If it does not show, the error is `Unclear`: it may or may not have been made.
- After `Unclear` from `hand_to`, or a program that died in it, **run the same `hand_to` again** until the answer is clear. An original found in the trash is no proof that the move is done: it may be there and the copy gone, and the server removes both after a while. Run again, it makes a new copy if none stays.
- `hand_to` reads the original against the server's own digest (or twice), and looks at the copy once more after the original has gone to the trash; if the copy is not safe, the original is taken back. A server that stores other bytes than it is given (Stalwart 1.4 makes CRLF of a bare LF) makes it `Altered`: the changed copy goes to the trash there; do not try again.

Run **one program at a time** on a mailbox. Without that, the promises above still hold for each single change, and the same mail handed over from both sides at once stays in one of them, as long as no connection breaks and no program dies in the middle (see `Unclear` above). Not promised: that a copy thrown away after that last look is noticed, nor what happens when somebody moves or renames folders (into the trash, say) during a change.

In the stand-in a test can let a mail come in (`arrive`), add another mailbox (`add_mailbox`), name the account (`named`) and lose the history of changes (`forget_changes`).

## Ids

A message has a UUID version 8 made from SHA-256 over the account and its `Message-ID` (without one: time of receipt, size and subject). It stays the same after a move to another server, with no stored map. Copies with one `Message-ID` share it, and it changes if the account is renamed. The store's own short id (`Hit::handle`) is faster and only good for that store.

## Text from HTML

An HTML part is parsed as a browser parses it, so every element ends where it ends there. What a person does not see is returned apart (`hidden`), and counts as hidden when an element, or one around it, has:

- `display:none`, the attribute `hidden` (unless the style sets another `display`), or is a `<template>`, `<iframe>`, `<noembed>` or `<noframes>`;
- `opacity:0`, or `height:0` or `max-height:0` together with `overflow:hidden` (or `clip`), on a box such as `div` or `p`;
- `visibility:hidden` or `collapse` (a child with `visibility:visible` is seen again);
- a font size of zero, by `font-size` or `font` (a child that sets a size is seen again).

Style attributes are read as CSS reads them: the last valid declaration of a property wins, `!important` wins over none. Rules in `<style>` elements and style sheets are not evaluated, nor are colours, positions or widths: unsure means visible. The content of `<script>`, `<style>` and `<title>` is not text.

A mail is marked as read in part (`partly`) when a script, style or title is never closed, and at these bounds: only the first 32 MiB of HTML are read; a tag longer than 64 KiB is cut out (as are further tags of thousands of attributes, after some); a picture written into the mail itself holds no text and does not count; and reading stops at about 4 million elements and texts, or where broken markup nests or piles up elements so far that going on would take seconds.

`Text.link` says that a mail holds a web link, without giving it: a shown `<a>` or `<area>` that leads to `http` or `https`, in the text or in the HTML version beside it, or such an address written out.

## Limits of the JMAP adapter

- Tried with Stalwart 1.2.4 and 1.4.0. They match no `header` filter: mail of lists is told apart while reading, and a reply in another thread (a changed subject) is looked for in the owner's mail to the sender since the message came. A reply that changed the subject and went only to somebody else is not found.
- JMAP has no grouping: a count reads a few properties of every match; a count and the filter on list mail say how many messages they read (`looked_at`).
- Finding a message by its stable id the first time reads the `Message-ID` of every message.
- The server's text index follows a write a little later: very new mail may be missing from a search by words or addresses.
- `hand_to` uploads the mail and imports it, because Stalwart refuses to `Email/copy` a mail whose `Message-ID` the other mailbox holds, whatever its bytes and even from its trash. A mail over the server's upload limit cannot be copied, so it stays unless the other mailbox already has it.

## Tests

    cargo test --locked

Tests against a real server need `CMLB_TEST_STALWART` (the Stalwart server program) and `CMLB_TEST_STALWART_CLI` (its command line tool). Without them they print that they are skipped, and pass. They listen on 127.0.0.1 only and keep their data under `target/`.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception. See `LICENSE`, `LICENSES/` and `REUSE.toml`.

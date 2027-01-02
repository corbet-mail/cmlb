// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Readable text from an HTML part. The part is parsed as a browser parses it (the tokenizer and tree builder of
//! the HTML standard) into a small tree of its own, so every element ends where a browser ends it; the tree is
//! then walked without recursion. Tags are dropped, block ends become line breaks, and what stands in a
//! `blockquote` is marked with `>` as quoted lines are in plain text.
//!
//! The words are other people's, so the work and the memory are bounded; what a bound cuts off is said.

use html5ever::interface::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use html5ever::tree_builder::{TreeBuilder, TreeBuilderOpts};
use html5ever::{Attribute, ExpandedName, LocalName, QualName, TokenizerResult, ns};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// HTML beyond this many bytes is not read.
const MAX_HTML: usize = 32 << 20;
/// A longer tag is cut out: the tokenizer compares each attribute of a tag with all before it.
const MAX_TAG: usize = 64 << 10;
/// Tags from this length on also share an allowance, the sum of the squares of their attributes.
const LARGE_TAG: usize = 8 << 10;
const MAX_LARGE_WORK: u64 = 4_000_000_000;
/// Elements and texts of one tree; broken markup can make far more of them than it has tags.
const MAX_NODES: usize = 1 << 22;
/// The tree builder walks the open elements at a tag or text, and again for each formatting element it opens
/// anew: this bounds the sum of those walks.
/// The tests, which are not optimized, reach a smaller one sooner.
const MAX_WORK: u64 = if cfg!(all(test, debug_assertions)) {
    20_000_000
} else {
    400_000_000
};
/// It also compares each new formatting element (`<b>`, `<font>`) with the open ones of its name.
const MAX_FORMATTING_WORK: u64 = 20_000_000;

/// What a person reads of an HTML part, and what is in it that a person does not see.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Readable {
    pub text: String,
    /// Text the inline styles, `hidden` or `<template>` keep from a person.
    pub hidden: String,
    /// Not all of it was read: a script, style or title is never closed, or a bound above was reached.
    pub partly: bool,
    /// A link to `http` or `https` that a person can click: shown, whatever it holds (a picture
    /// as a button in a box with no font size is one).
    pub link: bool,
}

/// What an element's own name and attributes say about being seen.
#[derive(Clone, Copy, Default)]
struct Own {
    /// Not text at all: script, style, title.
    skip: bool,
    /// An `<a>` or `<area>` that leads to `http` or `https`.
    link: bool,
    /// Never shown: `<template>` and the fallbacks of frames.
    never: bool,
    hidden: bool,
    /// A box whose height can cut its content off.
    block: bool,
    styled: bool,
    style: Style,
}

/// The declarations of a style attribute that decide whether something is seen, after the cascade.
#[derive(Clone, Copy, Default)]
struct Style {
    /// `Some(true)`: `display:none`.
    no_display: Option<bool>,
    /// `Some(true)`: hidden or collapsed.
    invisible: Option<bool>,
    /// `Some(true)`: a size of nothing; `None`: as around it.
    zero_font: Option<bool>,
    transparent: bool,
    /// No height and what stands out of it is cut off, if the element is a box.
    clipped: bool,
    /// Whether its `display` makes it one.
    boxed: Option<bool>,
}

/// How the content of an element is shown. Each element starts from that of the one around it.
#[derive(Clone, Copy, Default)]
struct Shown {
    skip: bool,
    /// Nothing within can be shown again.
    gone: bool,
    /// These two a child can set back.
    zero_font: bool,
    invisible: bool,
}

impl Own {
    fn within(self, mut shown: Shown) -> Shown {
        let style = self.style;
        shown.skip |= self.skip;
        shown.gone |= self.gone();
        shown.invisible = style.invisible.unwrap_or(shown.invisible);
        shown.zero_font = style.zero_font.unwrap_or(shown.zero_font);
        shown
    }

    /// Nothing within can be shown.
    fn gone(self) -> bool {
        let style = self.style;
        // a `display` of its own shows an element with `hidden` again
        self.never
            || (self.hidden && style.no_display.is_none())
            || style.no_display == Some(true)
            || style.transparent
            || (style.clipped && style.boxed.unwrap_or(self.block))
    }

    fn attributes(&mut self, attributes: &[Attribute], font: bool) {
        let (had_style, mut sized) = (self.styled, false);
        for attribute in attributes {
            match &*attribute.name.local {
                "hidden" => self.hidden = true,
                "style" if !had_style => {
                    self.styled = true;
                    self.style = styled(&attribute.value);
                }
                "size" => sized = font,
                // only `a` and `area` are asked for this
                "href" if web(&attribute.value) => self.link = true,
                _ => {}
            }
        }
        if sized && self.style.zero_font.is_none() {
            self.style.zero_font = Some(false);
        }
    }
}

/// The declarations of a style attribute: split at the `;` that stand in no string or bracket, comments out.
fn declarations(style: &str) -> Vec<String> {
    let mut all = vec![String::new()];
    let (mut quote, mut depth) = (None, 0usize);
    let mut chars = style.chars().peekable();
    while let Some(c) = chars.next() {
        let last = all.len() - 1;
        if quote.is_none() && c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut star = false;
            for c in chars.by_ref() {
                if star && c == '/' {
                    break;
                }
                star = c == '*';
            }
            all[last].push(' ');
            continue;
        }
        match c {
            '\\' => {
                all[last].push(c);
                all[last].extend(chars.next());
                continue;
            }
            '"' | '\'' if quote.is_none() => quote = Some(c),
            c if quote == Some(c) => quote = None,
            '(' if quote.is_none() => depth += 1,
            ')' if quote.is_none() => depth = depth.saturating_sub(1),
            ';' if quote.is_none() && depth == 0 => {
                all.push(String::new());
                continue;
            }
            _ => {}
        }
        all[last].push(c.to_ascii_lowercase());
    }
    all
}

/// A number with its unit; `None`: no number.
fn number(value: &str) -> Option<(f64, &str)> {
    let end = value
        .find(|c: char| c.is_ascii_alphabetic() || c == '%')
        .unwrap_or(value.len());
    let (mut digits, mut unit) = value.split_at(end);
    // an exponent is part of the number, `em` and `ex` are units
    if let Some(rest) = unit.strip_prefix('e')
        && rest.starts_with(|c: char| c.is_ascii_digit())
    {
        let more = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        digits = &value[..end + 1 + more];
        unit = &rest[more..];
    }
    digits.parse().ok().map(|n| (n, unit))
}

const UNITS: &[&str] = &[
    "", "px", "pt", "pc", "in", "cm", "mm", "q", "em", "rem", "ex", "ch", "lh", "rlh", "ic", "cap",
    "vw", "vh", "vmin", "vmax", "%",
];

fn length(value: &str) -> Option<(f64, &str)> {
    number(value).filter(|(n, unit)| *n >= 0.0 && UNITS.contains(unit))
}

fn computed(value: &str) -> bool {
    ["calc(", "var(", "min(", "max(", "clamp(", "env("]
        .iter()
        .any(|f| value.contains(f))
}

fn wide(value: &str) -> bool {
    matches!(
        value,
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

/// The size of a `font-size` value; `None`: not one, the declaration does not count.
fn size(value: &str) -> Option<Option<bool>> {
    Some(match value {
        "inherit" | "unset" | "revert" | "revert-layer" | "smaller" | "larger" => None,
        "initial" | "xx-small" | "x-small" | "small" | "medium" | "large" | "x-large"
        | "xx-large" | "xxx-large" | "math" => Some(false),
        v if computed(v) => Some(false),
        // a size relative to nothing stays nothing
        v => match length(v)? {
            (0.0, _) => Some(true),
            (_, "em" | "ex" | "ch" | "%" | "lh" | "ic" | "cap") => None,
            _ => Some(false),
        },
    })
}

/// The size a `font` shorthand sets: the size stands before the family, with the line height after a `/`.
fn font(value: &str) -> Option<Option<bool>> {
    if wide(value) {
        return size(value);
    }
    if matches!(
        value,
        "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar"
    ) || value.starts_with("var(")
    {
        return Some(Some(false));
    }
    let spaced = value.replace('/', " / ");
    let words: Vec<&str> = spaced.split_ascii_whitespace().collect();
    // a number without a unit is a weight, except 0
    let at = words.iter().position(|w| {
        let unitless = number(w).is_some_and(|(n, unit)| unit.is_empty() && n != 0.0);
        !unitless && !wide(w) && size(w).is_some()
    })?;
    let family = match words.get(at + 1) {
        Some(&"/") => at + 3,
        _ => at + 1,
    };
    words.get(family)?;
    size(words[at])
}

const DISPLAY: &[&str] = &[
    "none",
    "block",
    "inline",
    "inline-block",
    "flex",
    "inline-flex",
    "grid",
    "inline-grid",
    "table",
    "inline-table",
    "table-row",
    "table-cell",
    "table-column",
    "table-caption",
    "table-row-group",
    "table-header-group",
    "table-footer-group",
    "table-column-group",
    "list-item",
    "contents",
    "flow",
    "flow-root",
    "run-in",
    "ruby",
    "math",
    "inherit",
    "initial",
    "unset",
    "revert",
    "revert-layer",
];

/// What a style attribute says about being seen: of each property the last valid declaration, and one marked
/// `!important` before any without the mark.
fn styled(style: &str) -> Style {
    let mut out = Style::default();
    let (mut height, mut max_height, mut overflow) = (false, false, false);
    let declarations = declarations(style);
    let mut parsed: Vec<(bool, &str, String)> = declarations
        .iter()
        .filter_map(|d| {
            let (key, value) = d.split_once(':')?;
            let (value, important) = match value.rsplit_once('!') {
                Some((v, mark)) if mark.trim() == "important" => (v, true),
                _ => (value, false),
            };
            let value: Vec<&str> = value.split_ascii_whitespace().collect();
            Some((important, key.trim(), value.join(" ")))
        })
        .collect();
    // a stable sort: the marked ones come last and so win
    parsed.sort_by_key(|(important, ..)| *important);
    for (_, key, value) in &parsed {
        let value = value.as_str();
        match *key {
            "display" => {
                let mut words = value.split(' ').peekable();
                let known = words.peek().is_some_and(|w| !w.is_empty())
                    && words.all(|w| DISPLAY.contains(&w) || w.starts_with('-'));
                if known || computed(value) {
                    out.no_display = Some(value == "none");
                    let boxes = ["block", "flex", "grid", "flow-root", "list-item"];
                    out.boxed = known.then(|| {
                        value
                            .split(' ')
                            .any(|w| boxes.contains(&w.trim_start_matches("inline-")))
                    });
                }
            }
            "visibility" => match value {
                "hidden" | "collapse" => out.invisible = Some(true),
                "visible" | "initial" => out.invisible = Some(false),
                "inherit" | "unset" | "revert" | "revert-layer" => out.invisible = None,
                v if computed(v) => out.invisible = Some(false),
                _ => {}
            },
            "font-size" => out.zero_font = size(value).unwrap_or(out.zero_font),
            "font" => out.zero_font = font(value).unwrap_or(out.zero_font),
            "opacity" => {
                if let Some((n, "" | "%")) = number(value) {
                    out.transparent = n <= 0.0;
                } else if wide(value) || computed(value) {
                    out.transparent = false;
                }
            }
            "height" | "max-height" => {
                let zero = match length(value) {
                    Some((n, unit)) if n == 0.0 || !unit.is_empty() => Some(n == 0.0),
                    _ => (wide(value)
                        || computed(value)
                        || matches!(value, "auto" | "none" | "min-content" | "max-content"))
                    .then_some(false),
                };
                let of = match *key {
                    "height" => &mut height,
                    _ => &mut max_height,
                };
                *of = zero.unwrap_or(*of);
            }
            "overflow" | "overflow-y" => {
                let known = |w: &str| {
                    matches!(w, "visible" | "hidden" | "clip" | "scroll" | "auto") || wide(w)
                };
                if value.split(' ').all(known) {
                    overflow = matches!(value.rsplit(' ').next(), Some("hidden" | "clip"));
                }
            }
            _ => {}
        }
    }
    out.clipped = (height || max_height) && overflow;
    out
}

/// What the end of an element does to the lines.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Line,
    Cell,
    Quote,
    Pre,
}

const NONE: u32 = u32::MAX;

struct Node {
    parent: u32,
    first: u32,
    last: u32,
    previous: u32,
    next: u32,
    depth: u32,
    content: Content,
}

enum Content {
    /// The document and the contents of a template.
    Root,
    Element(Kind, Own),
    Text(StrTendril),
}

#[derive(Clone)]
struct Handle {
    at: u32,
    /// Kept only as long as the tree builder holds the element.
    name: Option<Rc<QualName>>,
    /// The contents of a template.
    contents: u32,
    integration_point: bool,
}

impl Handle {
    fn bare(at: u32) -> Self {
        Handle {
            at,
            name: None,
            contents: NONE,
            integration_point: false,
        }
    }
}

#[derive(Default)]
struct Tree {
    nodes: RefCell<Vec<Node>>,
    /// The greatest depth of an element so far. The open elements are never many more, wherever broken markup
    /// makes the tree builder put the next one.
    depth: Cell<u32>,
}

impl Tree {
    fn add(&self, content: Content) -> u32 {
        let mut nodes = self.nodes.borrow_mut();
        let at = nodes.len() as u32;
        nodes.push(Node {
            parent: NONE,
            first: NONE,
            last: NONE,
            previous: NONE,
            next: NONE,
            depth: 0,
            content,
        });
        at
    }

    fn detach(nodes: &mut [Node], at: u32) {
        let Node {
            parent,
            previous,
            next,
            ..
        } = nodes[at as usize];
        if parent == NONE {
            return;
        }
        match previous {
            NONE => nodes[parent as usize].first = next,
            p => nodes[p as usize].next = next,
        }
        match next {
            NONE => nodes[parent as usize].last = previous,
            n => nodes[n as usize].previous = previous,
        }
        let node = &mut nodes[at as usize];
        (node.parent, node.previous, node.next) = (NONE, NONE, NONE);
    }

    /// Puts `at` into `parent`, before `before` or else as the last one.
    fn link(&self, nodes: &mut [Node], parent: u32, at: u32, before: u32) {
        Self::detach(nodes, at);
        let previous = match before {
            NONE => nodes[parent as usize].last,
            b => nodes[b as usize].previous,
        };
        match previous {
            NONE => nodes[parent as usize].first = at,
            p => nodes[p as usize].next = at,
        }
        match before {
            NONE => nodes[parent as usize].last = at,
            b => nodes[b as usize].previous = at,
        }
        let depth = nodes[parent as usize].depth + 1;
        let node = &mut nodes[at as usize];
        (node.parent, node.previous, node.next) = (parent, previous, before);
        node.depth = depth;
        let first = node.first;
        if matches!(node.content, Content::Element(..)) {
            self.depth.set(self.depth.get().max(depth));
        }
        // the contents of a `template` were put into it before it had its place
        if first != NONE && matches!(nodes[first as usize].content, Content::Root) {
            nodes[first as usize].depth = depth;
        }
    }

    fn insert(&self, parent: u32, child: NodeOrText<Handle>, before: u32) {
        match child {
            NodeOrText::AppendNode(node) => {
                if node.at != NONE {
                    self.link(&mut self.nodes.borrow_mut(), parent, node.at, before);
                }
            }
            NodeOrText::AppendText(text) => {
                {
                    let mut nodes = self.nodes.borrow_mut();
                    let previous = match before {
                        NONE => nodes[parent as usize].last,
                        b => nodes[b as usize].previous,
                    };
                    if previous != NONE
                        && let Content::Text(have) = &mut nodes[previous as usize].content
                    {
                        have.push_tendril(&text);
                        return;
                    }
                }
                let at = self.add(Content::Text(text));
                self.link(&mut self.nodes.borrow_mut(), parent, at, before);
            }
        }
    }
}

impl TreeSink for Tree {
    type Handle = Handle;
    type Output = Self;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Self {
        self
    }

    fn parse_error(&self, _message: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        Handle::bare(0)
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        // the tree builder asks for the names of elements only
        target
            .name
            .as_ref()
            .expect("an element has a name")
            .expanded()
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        let tag: &str = &name.local;
        let kind = match tag {
            "td" | "th" => Kind::Cell,
            "br" | "p" | "div" | "tr" | "li" | "ul" | "ol" | "table" | "hr" | "h1" | "h2"
            | "h3" | "h4" | "h5" | "h6" | "section" | "article" | "header" | "footer" => Kind::Line,
            "blockquote" => Kind::Quote,
            "pre" => Kind::Pre,
            _ => Kind::Plain,
        };
        let mut own = Own {
            skip: matches!(tag, "script" | "style" | "title"),
            never: matches!(tag, "template" | "iframe" | "noembed" | "noframes"),
            block: block(tag),
            ..Own::default()
        };
        own.attributes(&attrs, tag == "font");
        own.link &= matches!(tag, "a" | "area");
        let at = self.add(Content::Element(kind, own));
        let mut contents = NONE;
        if flags.template {
            contents = self.add(Content::Root);
            self.link(&mut self.nodes.borrow_mut(), at, contents, NONE);
        }
        Handle {
            at,
            name: Some(Rc::new(name)),
            contents,
            integration_point: flags.mathml_annotation_xml_integration_point,
        }
    }

    fn create_comment(&self, _text: StrTendril) -> Handle {
        Handle::bare(NONE)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Handle {
        Handle::bare(NONE)
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        self.insert(parent.at, child, NONE);
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        previous: &Handle,
        child: NodeOrText<Handle>,
    ) {
        let parent = self.nodes.borrow()[element.at as usize].parent;
        match parent {
            NONE => self.append(previous, child),
            _ => self.append_before_sibling(element, child),
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {}

    fn get_template_contents(&self, target: &Handle) -> Handle {
        Handle::bare(target.contents)
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        x.at == y.at
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn is_mathml_annotation_xml_integration_point(&self, handle: &Handle) -> bool {
        handle.integration_point
    }

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        let parent = self.nodes.borrow()[sibling.at as usize].parent;
        if parent != NONE {
            self.insert(parent, child, sibling.at);
        }
    }

    fn add_attrs_if_missing(&self, target: &Handle, attrs: Vec<Attribute>) {
        if let Content::Element(_, own) = &mut self.nodes.borrow_mut()[target.at as usize].content {
            own.attributes(&attrs, false);
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        Self::detach(&mut self.nodes.borrow_mut(), target.at);
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let mut nodes = self.nodes.borrow_mut();
        while nodes[node.at as usize].first != NONE {
            let child = nodes[node.at as usize].first;
            self.link(&mut nodes, new_parent.at, child, NONE);
        }
    }
}

fn formatting(name: &str) -> bool {
    matches!(
        name,
        "a" | "b"
            | "big"
            | "code"
            | "em"
            | "font"
            | "i"
            | "nobr"
            | "s"
            | "small"
            | "strike"
            | "strong"
            | "tt"
            | "u"
    )
}

/// Elements that are boxes by themselves; a height says nothing about a `span`, and a cell or the page grows
/// with its content.
fn block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "dd"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "ul"
    )
}

/// Leaves of a formatting element's attributes only what says whether its text is seen, in one way of writing,
/// and that a `font` has a colour, face or size (it then ends an `svg`). The tree builder keeps three alike
/// open at most, so this also bounds how many there are to compare with.
fn plain(name: &str, attributes: &mut Vec<Attribute>) {
    if attributes.is_empty() {
        return;
    }
    let font = name == "font";
    let mut own = Own::default();
    own.attributes(attributes, font);
    let has = |names: &[&str]| attributes.iter().any(|a| names.contains(&&*a.name.local));
    let (colour, size) = (font && has(&["color", "face"]), font && has(&["size"]));
    let mut style = String::new();
    let link = name == "a" && own.link;
    if own.gone() {
        style.push_str("display:none;");
    }
    match own.style.invisible {
        Some(true) => style.push_str("visibility:hidden;"),
        Some(false) => style.push_str("visibility:visible;"),
        None => {}
    }
    match own.style.zero_font {
        Some(true) => style.push_str("font-size:0;"),
        Some(false) => style.push_str("font-size:1px;"),
        None => {}
    }
    attributes.clear();
    let mut add = |name: &str, value: &str| {
        attributes.push(Attribute {
            name: QualName::new(None, ns!(), LocalName::from(name)),
            value: StrTendril::from_slice(value),
        });
    };
    if colour {
        add("color", "");
    }
    if size {
        add("size", "");
    }
    if !style.is_empty() {
        add("style", &style);
    }
    // that it leads to the web is all that is asked later, so all links stay alike
    if link {
        add("href", "http:");
    }
}

/// The formatting elements met so far, each kind once, and what comparing with them has cost.
#[derive(Default)]
struct Formatting {
    kinds: BTreeSet<(LocalName, Vec<Attribute>)>,
    of_name: BTreeMap<LocalName, u64>,
    cost: u64,
}

impl Formatting {
    fn start(&mut self, name: &LocalName, attributes: &[Attribute]) {
        // three alike can be open; those of another name are passed over quickly
        let same = self.of_name.get(name).copied().unwrap_or(0);
        self.cost += 1 + 3 * same + self.kinds.len() as u64 / 10;
        if self.kinds.insert((name.clone(), attributes.to_vec())) {
            *self.of_name.entry(name.clone()).or_default() += 1;
        }
    }
}

/// Stands between the tokenizer and the tree builder: keeps to the bounds and notes what was never closed.
struct Guard {
    builder: TreeBuilder<Handle, Tree>,
    work: Cell<u64>,
    formatting: RefCell<Formatting>,
    full: Cell<bool>,
    /// The open script, style or title, and whether it holds words.
    raw: RefCell<Option<(html5ever::LocalName, bool)>>,
    /// Null characters in the text as such, outside comments, scripts and tags.
    nulls: Cell<usize>,
}

impl TokenSink for Guard {
    type Handle = Handle;

    fn process_token(&self, mut token: Token, line: u64) -> TokenSinkResult<Handle> {
        match &token {
            // a browser drops it in text; here it also tells that a probe stood in text
            Token::NullCharacterToken => {
                self.nulls.set(self.nulls.get() + 1);
                return TokenSinkResult::Continue;
            }
            Token::EOFToken => return self.builder.process_token(token, line),
            _ => {}
        }
        if self.full.get() {
            return TokenSinkResult::Continue;
        }
        let mut opened = None;
        match &mut token {
            Token::TagToken(tag) => {
                let start = tag.kind == TagKind::StartTag;
                let name: &str = &tag.name;
                if start && formatting(name) {
                    plain(name, &mut tag.attrs);
                    self.formatting.borrow_mut().start(&tag.name, &tag.attrs);
                }
                if tag.kind == TagKind::StartTag {
                    opened = Some(tag.name.clone());
                } else {
                    let mut raw = self.raw.borrow_mut();
                    if raw.as_ref().is_some_and(|(name, _)| *name == tag.name) {
                        *raw = None;
                    }
                }
            }
            Token::CharacterTokens(text) => {
                if let Some((_, words)) = self.raw.borrow_mut().as_mut() {
                    *words |= !text.trim().is_empty();
                }
            }
            _ => {}
        }
        let before = self.builder.sink.nodes.borrow().len();
        let result = self.builder.process_token(token, line);
        let made = self.builder.sink.nodes.borrow().len() - before;
        self.work
            .set(self.work.get() + (made as u64).max(1) * u64::from(self.builder.sink.depth.get()));
        if let Some(name) = opened
            && matches!(result, TokenSinkResult::RawData(_))
            && matches!(&*name, "script" | "style" | "title")
        {
            *self.raw.borrow_mut() = Some((name, false));
        }
        if self.work.get() > MAX_WORK
            || self.formatting.borrow().cost > MAX_FORMATTING_WORK
            || self.builder.sink.nodes.borrow().len() >= MAX_NODES - 2
        {
            self.full.set(true);
        }
        result
    }

    fn end(&self) {
        self.builder.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.builder
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

/// Where a tag longer than `LARGE_TAG` would stand, were its `<` the start of a tag: from there to behind its
/// `>`. One pass from the end, with the states of the tokenizer within a tag.
fn long_tags(html: &[u8]) -> Vec<(usize, usize)> {
    const NAME: usize = 0;
    const BEFORE: usize = 1;
    const ATTRIBUTE: usize = 2;
    const AFTER: usize = 3;
    const VALUE: usize = 4;
    const DOUBLE: usize = 5;
    const SINGLE: usize = 6;
    const UNQUOTED: usize = 7;
    let mut found = Vec::new();
    if html.len() <= LARGE_TAG {
        return found;
    }
    // for each state: behind which byte a tag ends that is in this state here
    let mut end = [html.len(); 8];
    for at in (0..html.len()).rev() {
        let c = html[at];
        let space = matches!(c, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ');
        let next = end;
        for (state, end) in end.iter_mut().enumerate() {
            let to = match (state, c) {
                (DOUBLE, b'"') | (SINGLE, b'\'') => Some(BEFORE),
                (DOUBLE | SINGLE, _) => Some(state),
                (_, b'>') => None,
                (NAME, b'/') => Some(BEFORE),
                (NAME, _) => Some(if space { BEFORE } else { NAME }),
                (VALUE, b'"') => Some(DOUBLE),
                (VALUE, b'\'') => Some(SINGLE),
                (VALUE, _) => Some(if space { VALUE } else { UNQUOTED }),
                (UNQUOTED, _) => Some(if space { BEFORE } else { UNQUOTED }),
                (BEFORE, b'/') => Some(BEFORE),
                (BEFORE, _) => Some(if space { BEFORE } else { ATTRIBUTE }),
                (_, b'/') => Some(BEFORE),
                (_, b'=') => Some(VALUE),
                _ => Some(if space { AFTER } else { ATTRIBUTE }),
            };
            *end = to.map_or(at + 1, |to| next[to]);
        }
        if c.is_ascii_alphabetic() {
            let start = match html[..at] {
                [.., b'<'] => at - 1,
                [.., b'<', b'/'] => at - 2,
                _ => continue,
            };
            if end[NAME] - start > LARGE_TAG {
                found.push((start, end[NAME]));
            }
        }
    }
    found.reverse();
    found
}

fn feed(tokenizer: &Tokenizer<Guard>, input: &BufferQueue, mut text: &str) {
    while !text.is_empty() && !tokenizer.sink.full.get() {
        let mut to = text.len().min(MAX_TAG);
        while !text.is_char_boundary(to) {
            to -= 1;
        }
        input.push_back(StrTendril::from_slice(&text[..to]));
        // no script is run: after one the tokenizer goes on
        while !matches!(tokenizer.feed(input), TokenizerResult::Done) {}
        text = &text[to..];
    }
}

/// The tree of an HTML part, and whether not all of it was read.
fn parse(mut html: &str) -> (Tree, bool) {
    let mut partly = html.len() > MAX_HTML;
    if partly {
        let mut to = MAX_HTML;
        while !html.is_char_boundary(to) {
            to -= 1;
        }
        html = &html[..to];
    }
    let tree = Tree::default();
    tree.add(Content::Root);
    // without scripts, what stands in `noscript` is shown
    let options = TreeBuilderOpts {
        scripting_enabled: false,
        ..TreeBuilderOpts::default()
    };
    let guard = Guard {
        builder: TreeBuilder::new(tree, options),
        work: Cell::new(0),
        formatting: RefCell::default(),
        full: Cell::new(false),
        raw: RefCell::new(None),
        nulls: Cell::new(0),
    };
    let tokenizer = Tokenizer::new(guard, Default::default());
    let input = BufferQueue::default();
    // up to where the input is fed or cut out, where the last large tag ends, and what those have cost
    let (mut read, mut tag_end, mut cost) = (0, 0, 0u64);
    for (start, end) in long_tags(html.as_bytes()) {
        if start < tag_end {
            continue;
        }
        feed(&tokenizer, &input, &html[read..start]);
        read = start;
        // is this `<` in text, and so the start of a tag? A null character tells, and changes nothing
        let nulls = tokenizer.sink.nulls.get();
        feed(&tokenizer, &input, "\0");
        if tokenizer.sink.nulls.get() == nulls {
            continue;
        }
        tag_end = end;
        // no more attributes than there are blanks and slashes
        let apart = html.as_bytes()[start..end]
            .split(|c| c.is_ascii_whitespace() || *c == b'/')
            .filter(|part| !part.is_empty())
            .count() as u64;
        cost = cost.saturating_add(apart * apart);
        if end - start > MAX_TAG || cost > MAX_LARGE_WORK {
            read = end;
            let tag = &html.as_bytes()[start..end];
            // a picture written into the mail itself: it holds no text, and none is missing without it
            let picture = tag[..4].eq_ignore_ascii_case(b"<img")
                && (tag[4].is_ascii_whitespace() || tag[4] == b'/')
                && end < html.len()
                && !tag.windows(3).any(|end| end == b"]]>");
            if picture {
                feed(&tokenizer, &input, "<img>");
            } else {
                partly = true;
            }
        }
    }
    feed(&tokenizer, &input, &html[read..]);
    tokenizer.end();
    let guard = tokenizer.sink;
    partly |= guard.full.get() || guard.raw.borrow().as_ref().is_some_and(|(_, words)| *words);
    (guard.builder.sink, partly)
}

#[derive(Default)]
struct Lines {
    lines: Vec<String>,
    line: String,
}

impl Lines {
    fn end_line(&mut self, quoted: bool) {
        let line = std::mem::take(&mut self.line);
        let line = line.trim();
        if !line.is_empty() {
            let mark = if quoted { "> " } else { "" };
            self.lines.push(format!("{mark}{line}"));
        }
    }

    fn text(&mut self, text: &str, pre: bool, quoted: bool) {
        for c in text.chars() {
            match c {
                '\n' if pre => self.end_line(quoted),
                c if c.is_ascii_whitespace() || c == '\u{a0}' => {
                    if !self.line.is_empty() && !self.line.ends_with(' ') {
                        self.line.push(' ');
                    }
                }
                c => self.line.push(c),
            }
        }
    }
}

#[derive(Default)]
struct Out {
    seen: Lines,
    unseen: Lines,
    quote: usize,
    pre: usize,
}

impl Out {
    fn end_line(&mut self) {
        let quoted = self.quote > 0;
        self.seen.end_line(quoted);
        self.unseen.end_line(quoted);
    }

    fn text(&mut self, text: &str, shown: Shown) {
        if shown.skip {
            return;
        }
        let into = match shown.gone || shown.zero_font || shown.invisible {
            true => &mut self.unseen,
            false => &mut self.seen,
        };
        into.text(text, self.pre > 0, self.quote > 0);
    }

    /// The start (`true`) or the end of an element.
    fn edge(&mut self, kind: Kind, start: bool, shown: Shown) {
        let count = |n: usize| match start {
            true => n + 1,
            false => n.saturating_sub(1),
        };
        match kind {
            Kind::Plain => {}
            Kind::Cell => self.text(" ", shown),
            Kind::Line => self.end_line(),
            Kind::Quote => {
                self.end_line();
                self.quote = count(self.quote);
            }
            Kind::Pre => {
                self.end_line();
                self.pre = count(self.pre);
            }
        }
    }
}

pub(crate) fn read_html(html: &str) -> Readable {
    let (tree, partly) = parse(html);
    let nodes = tree.nodes.into_inner();
    let mut out = Out::default();
    let mut link = false;
    // how the content of each element around `at` is shown
    let mut around = vec![Shown::default()];
    let mut at = nodes[0].first;
    while at != NONE {
        let node = &nodes[at as usize];
        let shown = around.last().copied().unwrap_or_default();
        match &node.content {
            Content::Text(text) => out.text(text, shown),
            Content::Element(kind, own) => {
                let shown = own.within(shown);
                link |= own.link && !(shown.skip || shown.gone || shown.invisible);
                out.edge(*kind, true, shown);
                around.push(shown);
            }
            Content::Root => around.push(shown),
        }
        if node.first != NONE {
            at = node.first;
            continue;
        }
        // leave this one and every one that ends with it
        loop {
            let node = &nodes[at as usize];
            if !matches!(node.content, Content::Text(_)) {
                let shown = around.pop().unwrap_or_default();
                if let Content::Element(kind, _) = node.content {
                    out.edge(kind, false, shown);
                }
            }
            if node.next != NONE {
                at = node.next;
                break;
            }
            at = node.parent;
            if at == 0 {
                at = NONE;
                break;
            }
        }
    }
    out.end_line();
    Readable {
        text: out.seen.lines.join("\n"),
        hidden: out.unseen.lines.join("\n"),
        partly,
        link,
    }
}

/// Whether an `href` leads to `http` or `https`, read as a browser reads an address: space around
/// it and line breaks within it do not count.
fn web(href: &str) -> bool {
    let address: String = href
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .take(6)
        .collect::<String>()
        .to_ascii_lowercase();
    address.starts_with("http:") || address.starts_with("https:")
}

/// Whether a text has an `http` or `https` address written out.
pub(crate) fn names_address(text: &str) -> bool {
    text.match_indices("://").any(|(at, mark)| {
        let before = &text.as_bytes()[..at];
        let scheme = |name: &str| {
            before.len() >= name.len()
                && before[before.len() - name.len()..].eq_ignore_ascii_case(name.as_bytes())
        };
        let after = text[at + mark.len()..].chars().next();
        (scheme("http") || scheme("https"))
            && after.is_some_and(|c| c.is_alphanumeric() || c == '[')
    })
}

/// The text of an HTML part that a person sees.
pub fn html_to_text(html: &str) -> String {
    read_html(html).text
}

#[cfg(test)]
mod tests {
    use super::html_to_text as text;

    #[test]
    fn a_link_a_person_can_click_is_told() {
        let link = |html: &str| super::read_html(html).link;
        for html in [
            "<a href=\"https://example.test/in\">Sign in</a>",
            "<p><A HREF=' HTTP://example.test '>x</A></p>",
            "<a href=\"htt\nps://example.test\">x</a>",
            // a picture as a button, in a cell with no font size
            "<td style=\"font-size:0px\"><a href=\"https://example.test\"><img src=x></a></td>",
            "<map><area href=\"https://example.test\"></map>",
            // the formatting elements are rewritten while parsing, and opened again
            "<b><a class=c href=\"https://example.test\"><p>one</p></a></b>",
        ] {
            assert!(link(html), "{html}");
        }
        for html in [
            "<a href=\"mailto:a@example.test\">x</a>",
            "<a href=\"#top\">x</a>",
            "<a href=\"/in\">x</a>",
            "<a>x</a>",
            "<link href=\"https://example.test/s.css\">x",
            "<base href=\"https://example.test/\">x",
            "<img src=\"https://example.test/p.png\">",
            "<div style=\"display:none\"><a href=\"https://example.test\">x</a></div>",
            "<a hidden href=\"https://example.test\">x</a>",
            "<a style=\"visibility:hidden\" href=\"https://example.test\">x</a>",
            "<template><a href=\"https://example.test\">x</a></template>",
            "<!-- <a href=\"https://example.test\">x</a> -->",
        ] {
            assert!(!link(html), "{html}");
        }
    }

    #[test]
    fn an_address_written_out_is_one() {
        for text in [
            "https://example.test",
            "see HTTP://[::1]/x.",
            "(http://example.test)",
        ] {
            assert!(super::names_address(text), "{text}");
        }
        for text in [
            "",
            "http:// is how they start",
            "ftp://example.test",
            "://example.test",
            "example.test/https",
            "Ünï://x",
        ] {
            assert!(!super::names_address(text), "{text}");
        }
    }

    #[test]
    fn tags_go_and_lines_stay() {
        let html = "<head><title>no</title></head><style>p{}</style><p>One &amp; two?</p><div>Äh <b>bold</b></div>";
        assert_eq!(text(html), "One & two?\nÄh bold");
    }

    #[test]
    fn odd_html() {
        for (html, want) in [
            // no end of head
            (
                "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><body><p>Friday?</p></body></html>",
                "Friday?",
            ),
            (
                "<p>zur&uuml;ck&#63; &#x3f; &euro;5 a&nbsp;&nbsp;b &amp;lt;",
                "zurück? ? €5 a b &lt;",
            ),
            ("<a title=\"x>y\">link</a> 1 < 2", "link 1 < 2"),
            (
                "<!-- a > b -->seen<SCRIPT>if (a</b) {}</SCRIPT> too",
                "seen too",
            ),
            ("<style>p{content:'</p>'}</style>after", "after"),
            ("one\n two<br/>three", "one two\nthree"),
            ("<table><tr><td>a</td><td>b</td></tr></table>", "a b"),
            (
                "top<blockquote><p>old?</p></blockquote>new",
                "top\n> old?\nnew",
            ),
            ("<pre>x\ny</pre>", "x\ny"),
            ("cut <div", "cut"),
        ] {
            assert_eq!(text(html), want, "{html}");
        }
    }

    #[test]
    fn a_slash_closes_only_in_svg_and_math() {
        let ask = "<p>Are you coming?</p>";
        for name in ["title", "style", "script", "textarea"] {
            for root in ["svg", "math"] {
                for html in [
                    format!("<{root}><{name}/></{root}>{ask}"),
                    format!("<{root}><{name}/>{ask}"),
                ] {
                    let read = super::read_html(&html);
                    assert_eq!(read.text, "Are you coming?", "{html}");
                    assert!(!read.partly, "{html}");
                }
            }
        }
        // in HTML the slash says nothing: what follows belongs to the element, and it is said
        for name in ["title", "style", "script"] {
            let read = super::read_html(&format!("a<{name}/>{ask}"));
            assert_eq!((read.text.as_str(), read.partly), ("a", true), "{name}");
        }
        assert_eq!(text(&format!("<textarea/>{ask}")), ask);
        assert!(!super::read_html("<style>p{}</style>x").partly);
        assert_eq!(text("<svg><style>p{}</style><![CDATA[c]]></svg>d"), "cd");
    }

    #[test]
    fn what_a_person_does_not_see_stands_apart() {
        for (html, seen, hidden) in [
            (
                "a<div style=\"display: NONE !important\">b<p>c</p></div>d",
                "a\nd",
                "b\nc",
            ),
            ("<p hidden>b<p>a", "a", "b"),
            ("<template><p>b</p></template>a", "a", "b"),
            ("<div><span style=\"font-size:0px\">b</div>a", "a", "b"),
            (
                "<table><td style=\"font-size:0\">b<div style=\"font-size:14px\">a</div></td></table>",
                "a",
                "b",
            ),
            ("a <span style='visibility:hidden'>b</span> c", "a c", "b"),
            ("<img hidden><br style=display:none>a", "a", ""),
            ("<li style=display:none>b<li>a", "a", "b"),
            ("<p style=\"font-size:0.9em;line-height:0\">a</p>", "a", ""),
        ] {
            let read = super::read_html(html);
            assert_eq!(
                (read.text.as_str(), read.hidden.as_str()),
                (seen, hidden),
                "{html}"
            );
        }
    }

    #[test]
    fn elements_end_as_in_a_browser() {
        for next in [
            "<center>b</center>",
            "<address>b</address>",
            "<form>b</form>",
            "<dl><dt>b</dl>",
        ] {
            let read = super::read_html(&format!("<p hidden>a{next}"));
            assert_eq!(
                (read.text.as_str(), read.hidden.as_str()),
                ("b", "a"),
                "{next}"
            );
        }
        for (html, seen, hidden) in [
            ("<h1 hidden>a<h2>b</h2>", "b", "a"),
            ("<image hidden>b", "b", ""),
            ("<span hidden>a<div>a2</div></span>b", "b", "a\na2"),
            ("<div hidden>a</div >b", "b", "a"),
            ("<table>b<tr><td>c</td></tr></table>", "b\nc", ""),
            ("<template><tr><td>a</td></tr></template>b", "b", "a"),
            ("<noscript><p>b</p></noscript>", "b", ""),
            ("<iframe><p>a</p></iframe>b", "b", "<p>a</p>"),
            ("<body>b<body hidden>", "", "b"),
        ] {
            let read = super::read_html(html);
            assert_eq!(
                (read.text.as_str(), read.hidden.as_str()),
                (seen, hidden),
                "{html}"
            );
        }
    }

    #[test]
    fn styles_read_as_css_reads_them() {
        let seen = [
            r#"<p style="display:none;display:block;display:">x"#,
            r#"<p style="display:block !important;display:none">x"#,
            r#"<td style="font-size:0"><div style="font:14px/20px Arial">x</div></td>"#,
            r#"<div style="font-size:0"><span style="font: bold 14px Arial">x</span></div>"#,
            r#"<div style="font-size:0"><font size="2">x</font></div>"#,
            r#"<p style="font:12px/0 Arial">x"#,
            r#"<p style="font:400 12px / 0 'a;font-size:0'">x"#,
            r#"<p style="font-size:14px;font:0">x"#,
            r#"<div style="visibility:hidden"><b style="VISIBILITY : Visible">x</b></div>"#,
            r#"<p style="opacity:0.5">x"#,
            r#"<p style="height:0">x"#,
            r#"<p style="overflow:hidden;max-height:0;max-height:none">x"#,
            r#"<p style="/* display:none */color:red">x"#,
            r#"<p hidden style="display:block">x"#,
        ];
        for html in seen {
            let read = super::read_html(html);
            assert_eq!(
                (read.text.as_str(), read.hidden.as_str()),
                ("x", ""),
                "{html}"
            );
        }
        let hidden = [
            r#"<p style="DISPLAY : None">x"#,
            r#"<p style="display:none ! IMPORTANT;display:block">x"#,
            r#"<div style="display:none"><div style="display:block">x</div></div>"#,
            r#"<p style="visibility:collapse">x"#,
            r#"<p style="font:0/0 a">x"#,
            r#"<p style="font: italic 0px/20px Arial, sans-serif">x"#,
            r#"<div style="font-size:0"><span style="font-size:larger">x</span></div>"#,
            r#"<div style="font-size:0"><span style="font-size:">x</span></div>"#,
            r#"<p style="opacity:0"><b style="opacity:1">x</b>"#,
            r#"<p style="max-height:0px;overflow:hidden">x"#,
            r#"<p style="overflow: hidden; height: 0">x"#,
            r#"<div hidden="until-found">x</div>"#,
        ];
        for html in hidden {
            let read = super::read_html(html);
            assert_eq!(
                (read.text.as_str(), read.hidden.as_str()),
                ("", "x"),
                "{html}"
            );
        }
    }

    #[test]
    fn a_height_cuts_off_only_what_a_box_holds() {
        for (tag, seen) in [("div", false), ("p", false), ("span", true), ("b", true)] {
            let html = format!("<{tag} style='max-height:0;overflow:hidden'>x</{tag}>");
            let read = super::read_html(&html);
            assert_eq!(read.text == "x", seen, "{tag}");
            assert_eq!(read.hidden.trim() == "x", !seen, "{tag}");
        }
        for (display, seen) in [("block", false), ("inline-block", false), ("inline", true)] {
            for tag in ["span", "b", "div"] {
                let html = format!("<{tag} style='display:{display};height:0;overflow:hidden'>x");
                assert_eq!(super::read_html(&html).text == "x", seen, "{tag} {display}");
            }
        }
        for (start, end) in [
            ("<table style='S'><tr><td>", ""),
            ("<table><tr><td style='S'>", ""),
        ] {
            let html = start.replace('S', "height:0;overflow:hidden") + "x" + end;
            assert_eq!(super::read_html(&html).text, "x");
        }
        assert_eq!(
            super::read_html("<body style='height:0;overflow:hidden'>x").text,
            "x"
        );
    }

    #[test]
    fn a_formatting_element_hides_and_shows_as_before() {
        for (html, text, hidden) in [
            ("<b hidden>x</b>y", "y", "x"),
            ("<font style='DISPLAY: none' color=red>x</font>y", "y", "x"),
            ("<i style='opacity:0'>x</i>y", "y", "x"),
            (
                "<b style='visibility:hidden'>x<i style='visibility:visible'>y</i></b>",
                "y",
                "x",
            ),
            (
                "<b style='font-size:0'>x<font size=2>y</font></b>",
                "y",
                "x",
            ),
            ("<b hidden style='display:inline'>x</b>", "x", ""),
            ("<svg><font color=red><p>x</p></font></svg>", "x", ""),
        ] {
            let read = super::read_html(html);
            assert_eq!(
                (read.text.trim(), read.hidden.trim()),
                (text, hidden),
                "{html}"
            );
        }
    }

    #[test]
    fn a_picture_in_the_mail_itself_is_no_missing_text() {
        let data = "QUJD".repeat(super::MAX_TAG);
        let read = super::read_html(&format!(
            "a<IMG alt=\"logo\" src=\"data:image/png;base64,{data}\">b<p hidden>c</p>d"
        ));
        assert_eq!((read.text.as_str(), read.partly), ("ab\nd", false));
        // never closed, it takes the rest of the mail with it
        assert!(super::read_html(&format!("a<img src=\"{data} b")).partly);
        assert!(super::read_html(&format!("a<image src=\"{data}\">b")).partly);
        let html = format!("<svg><![CDATA[<img src=\"{data}]]>\">b");
        assert!(super::read_html(&html).partly);
    }

    #[test]
    fn a_long_tag_is_cut_out() {
        let attributes: String = (0..400_000).map(|i| format!(" a{i}")).collect();
        for html in [
            format!("a<div hidden{attributes}>b"),
            format!("a<div title=\"{}\" hidden>b", ">".repeat(super::MAX_TAG)),
            format!("a</div{attributes}>b"),
        ] {
            let read = super::read_html(&html);
            assert_eq!((read.text.as_str(), read.partly), ("ab", true));
        }
        // the same length in a comment, a script or a quoted value is no tag
        let long = "x".repeat(super::MAX_TAG);
        for html in [
            format!("a<!-- <q {long} -->b"),
            format!("a<script>\"<q {long}\"</script>b"),
            format!("a<i title='<q {long}'></i>b"),
        ] {
            let read = super::read_html(&html);
            // the last one is itself a long tag
            let cut = html.starts_with("a<i");
            assert_eq!(
                (read.text.as_str(), read.partly),
                ("ab", cut),
                "{}",
                &html[..12]
            );
        }
    }

    #[test]
    fn the_bounds_hold_and_are_said() {
        let deep = format!("{}b", "<div>".repeat(100_000));
        let read = super::read_html(&deep);
        assert!(read.partly || read.text == "b");
        let deep = format!("{}b", "<span>".repeat(5_000));
        assert_eq!(super::read_html(&deep).text, "b");
        let formatting: String = (0..500).map(|i| format!("<b id={i}>")).collect();
        let many = format!("<p>{formatting}{}", "<p>x</p>".repeat(3_000));
        let read = super::read_html(&many);
        assert_eq!(
            (read.text.matches('x').count(), read.partly),
            (3_000, false)
        );
        // no end tag, of whatever name, makes the work look smaller than it is
        let sizes = ["", " size=1", " color=a", " style='font-size:0'", " hidden"];
        let kinds: String = sizes
            .iter()
            .map(|k| format!("<font{k}>").repeat(3))
            .collect();
        let spans = "<span>".repeat(50_000);
        for (before, piece) in [
            (kinds.clone(), "<font></i>"),
            (kinds.clone(), "<table><td></font></table><font>"),
            (format!("<b>{spans}"), "<br>"),
            (format!("<b>{spans}"), "<img>x"),
            (format!("{spans}<div>{kinds}</div>"), "<div>x</div>"),
            (
                "<template>".repeat(50_000) + "<div><b></div>",
                "<div>x</div>",
            ),
        ] {
            let html = before + &piece.repeat((512 << 10) / piece.len());
            let start = std::time::Instant::now();
            super::read_html(&html);
            assert!(start.elapsed().as_secs() < 20, "{piece}");
        }
        let big = format!("a<!--{}-->b", " ".repeat(super::MAX_HTML));
        let read = super::read_html(&big);
        assert_eq!((read.text.as_str(), read.partly), ("a", true));
    }

    /// Times and sizes, by hand: `test --release --lib measure -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn measure() {
        let fill = |piece: &str, bytes: usize| piece.repeat(bytes / piece.len());
        let attributes: String = (0..9_000).map(|i| format!(" a{i}")).collect();
        let ark: String = (0..20_000).map(|i| format!("<b id={i}>")).collect();
        let which = std::env::var("MEASURE").unwrap_or_default();
        println!("node: {} bytes", std::mem::size_of::<super::Node>());
        for (name, html) in [
            (
                "newsletter",
                fill(
                    "<table><tr><td style=\"font-size:14px;color:#333\"><p>Hello <a href=\"https://example.test/a\">there</a>, news.</p></td></tr></table>\n",
                    25 << 20,
                ),
            ),
            ("paragraphs", fill("<p>x", 25 << 20)),
            ("cells", fill("<table><td>x</table>", 25 << 20)),
            ("divs 100k", "<div style=x>a".repeat(100_000)),
            ("spans 100k", "<span>a".repeat(100_000)),
            ("lists", "<ul><li>a".repeat(200_000)),
            ("formatting", ark),
            ("stray ends", fill("<font c=1></i>", 25 << 20)),
            (
                "far below",
                format!("<b>{}", "<span>".repeat(400_000)) + &fill("<br>", 5 << 20),
            ),
            (
                "templates",
                "<template>".repeat(200_000) + "<div><b></div>" + &fill("<div>x</div>", 3 << 20),
            ),
            (
                "below 20k",
                format!("<b>{}", "<span>".repeat(20_000)) + &fill("<br>", 5 << 20),
            ),
            ("opened anew", {
                let names = [
                    "a", "b", "big", "code", "em", "font", "i", "s", "small", "tt", "u",
                ];
                let styles = [
                    "",
                    " hidden",
                    " style=visibility:hidden",
                    " style=visibility:visible",
                    " style=font-size:0",
                    " style=font-size:1px",
                    " style='font-size:0;visibility:hidden'",
                    " style='font-size:1px;visibility:hidden'",
                ];
                let all: String = names
                    .iter()
                    .flat_map(|n| styles.iter().map(move |s| format!("<{n}{s}>").repeat(3)))
                    .collect();
                format!("{}<div>{all}</div>", "<span>".repeat(20_000))
                    + &fill("<div>x</div>", 5 << 20)
            }),
            (
                "unknown ends",
                "<span>".repeat(20_000) + &fill("</x>", 25 << 20),
            ),
            (
                "tags under the limit",
                fill(&format!("<i{attributes}>"), 25 << 20),
            ),
        ] {
            if !name.starts_with(&which) {
                continue;
            }
            let start = std::time::Instant::now();
            let read = super::read_html(&html);
            println!(
                "{name}: {} bytes, {:?}, {} bytes of text, partly {}",
                html.len(),
                start.elapsed(),
                read.text.len(),
                read.partly
            );
        }
    }
}

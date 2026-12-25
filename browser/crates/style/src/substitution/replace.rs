//! The replacement algorithms: see the [module notes](super).

use std::ops::Range;
use std::rc::Rc;

use optimal_css::{Parsed, Token, Tokenizer, parse_component_values};
use optimal_wtf8::{Wtf8, Wtf8Buf};

use super::syntax::{Reference, is_custom_property_name, is_spread, reference, var_arguments};
use super::text::{Edge, Joined, Piece, closed};
use crate::cascade::{Entry, Source};
use crate::defaulting::{Outcome, Walk};
use crate::property::{Classified, Keyword};

/// The most bytes a value may grow to by substitution. A value that would
/// pass it is invalid at computed-value time.
pub const MAX_TEXT: usize = 1 << 21;

/// The most bytes substitution copies for one element, over all its
/// properties. Once it is used up, every value that needs more is invalid
/// at computed-value time, custom properties first, in the order of their
/// names. Without it, many properties just under [`MAX_TEXT`] would still
/// use memory without bound.
pub const MAX_WORK: usize = 1 << 25;

/// A parse that a value is in.
#[derive(Clone, Debug)]
pub(crate) enum Src<'n> {
    Borrowed(&'n Parsed<'n>),
    Owned(Rc<Parsed<'static>>),
}

impl Src<'_> {
    fn get(&self) -> &Parsed<'_> {
        match self {
            Src::Borrowed(p) => p,
            Src::Owned(p) => p,
        }
    }
}

/// A declaration, for substitution.
#[derive(Clone, Debug)]
pub(crate) struct Declared<'n> {
    pub(crate) parsed: &'n Parsed<'n>,
    pub(crate) value: Range<u32>,
    pub(crate) classified: Classified,
}

impl<'n> Declared<'n> {
    /// Its value, with nothing left open at its end.
    fn closed(&self) -> (Src<'n>, Range<u32>) {
        match closed(self.parsed, self.value.clone()) {
            Some((p, r)) => (Src::Owned(Rc::new(p)), r),
            None => (Src::Borrowed(self.parsed), self.value.clone()),
        }
    }
}

/// A custom property's computed text.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Text<'n> {
    /// A declaration's own.
    Source(Wtf8<'n>),
    /// Put together by substitution (or closed at the end of the input).
    Owned(Rc<Wtf8Buf>),
}

/// A custom property's computed value (one that isn't the
/// guaranteed-invalid value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomValue<'n> {
    /// The declaration it comes from.
    pub source: Source,
    /// The key of the element the declaration applies to (see
    /// [`crate::Session::style`]): the element itself, or the ancestor the
    /// value is inherited from.
    pub element: u32,
    text: Text<'n>,
    first: Edge,
    last: Edge,
}

impl CustomValue<'_> {
    /// Its serialization (css-variables-2 #serializing-custom-props): the
    /// author's text, with every reference replaced.
    pub fn text(&self) -> Wtf8<'_> {
        match &self.text {
            Text::Source(t) => *t,
            Text::Owned(t) => t.as_wtf8(),
        }
    }

    fn piece(&self) -> Piece<'_> {
        Piece {
            text: self.text(),
            first: self.first,
            last: self.last,
        }
    }
}

/// A declaration's value after substitution, valid for its property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Substituted {
    /// The declaration. For a longhand it may be a shorthand's, and then
    /// the value is the whole shorthand's.
    pub source: Source,
    text: Wtf8Buf,
}

impl Substituted {
    pub(crate) fn new(source: Source, text: Wtf8Buf) -> Self {
        Substituted { source, text }
    }

    /// The value's text.
    pub fn text(&self) -> Wtf8<'_> {
        self.text.as_wtf8()
    }

    /// The value, parsed: the parse and its component values' range.
    pub fn parse(&self) -> (Parsed<'_>, Range<u32>) {
        parse_component_values(self.text.as_wtf8())
    }
}

/// The only token of a text besides whitespace and comments, if it is an
/// identifier. Reads no further than the second token.
fn only_ident(text: Wtf8<'_>) -> Option<String> {
    let mut t = Tokenizer::new(text);
    let mut tokens = std::iter::from_fn(|| t.next_token())
        .map(|s| s.token)
        .filter(|t| !matches!(t, Token::Comment | Token::Whitespace));
    match (tokens.next(), tokens.next()) {
        (Some(Token::Ident(i)), None) => Some(i.into_owned()),
        _ => None,
    }
}

/// The CSS-wide keyword a text is, if it is only that (css-values-5
/// #resolve-property).
fn keyword(text: Wtf8<'_>) -> Option<Keyword> {
    Keyword::parse(&only_ident(text)?)
}

/// The text of the number of a dimension with a variable unit. The unit
/// starts with `--`, so an `e` can only be the number's exponent.
fn number_text(dimension: &[u8]) -> &str {
    let digits = |mut i: usize| {
        while dimension.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let mut i = digits(usize::from(matches!(dimension[0], b'+' | b'-')));
    if dimension[i] == b'.' {
        i = digits(i + 1);
    }
    if matches!(dimension[i], b'e' | b'E') {
        let sign = usize::from(matches!(dimension[i + 1], b'+' | b'-'));
        i = digits(i + 1 + sign);
    }
    std::str::from_utf8(&dimension[..i]).expect("a number is ASCII")
}

/// What to put in place of a reference once its custom property is known.
#[derive(Debug)]
struct Pending<'n> {
    /// The fallback of a `var()`.
    fallback: Option<(Src<'n>, Range<u32>)>,
    /// The number of a variable unit reference.
    number: Option<String>,
}

/// A run of tokens being substituted into the innermost text.
#[derive(Debug)]
struct Run<'n> {
    src: Src<'n>,
    /// The next token, and the first byte not yet in the text.
    at: u32,
    from: usize,
    end: u32,
    /// Whether only early-invoked functions are replaced (css-values-5
    /// "substitute early-invoked functions").
    early: bool,
}

impl<'n> Run<'n> {
    fn new(src: &Src<'n>, tokens: Range<u32>, early: bool) -> Self {
        let from = if tokens.is_empty() {
            0
        } else {
            src.get().tokens.get(tokens.start).start
        };
        Run {
            src: src.clone(),
            at: tokens.start,
            from,
            end: tokens.end,
            early,
        }
    }
}

/// What is left to do, innermost last.
#[derive(Debug)]
enum Frame<'n> {
    Run(Run<'n>),
    /// The innermost text is a `var()`'s contents after early substitution.
    Contents,
    /// The innermost text is a `var()`'s name.
    Name(Pending<'n>),
    /// The property's value is known now.
    Reference(u32, Pending<'n>),
    /// The innermost text is the property's value, from this entry.
    Property(u32, Walk, Entry),
}

/// How far a property's computation is.
#[derive(Debug, Default)]
struct Slot<'n> {
    /// Whether it has been started, and its place in Tarjan's algorithm:
    /// the order it was started in and the earliest one it reaches.
    started: bool,
    index: u32,
    low: u32,
    /// Whether its component is still open.
    open: bool,
    /// Whether it is in a cycle.
    cyclic: bool,
    /// Its value, `None` if it is guaranteed-invalid.
    value: Option<CustomValue<'n>>,
}

/// A text being put together, and whether it has the guaranteed-invalid
/// value in it. An invalid one is still gone through to the end, because
/// what it refers to can still make a cycle.
#[derive(Debug)]
struct Buffer {
    joined: Joined,
    invalid: bool,
}

/// Substitution for one element.
pub(crate) struct Resolver<'r, 'n> {
    /// The custom properties declared for the element, sorted by name.
    own: &'r [(&'n str, Vec<Entry>)],
    /// Its parent's, which the others are inherited from.
    inherited: &'r [(&'n str, CustomValue<'n>)],
    element: u32,
    declaration: &'r dyn Fn(Source) -> Declared<'n>,
    slots: Vec<Slot<'n>>,
    started: u32,
    /// The properties whose component is open, in the order started.
    open: Vec<u32>,
    /// The properties being computed, innermost last.
    active: Vec<u32>,
    frames: Vec<Frame<'n>>,
    texts: Vec<Buffer>,
    copied: usize,
}

impl<'r, 'n> Resolver<'r, 'n> {
    pub(crate) fn new(
        own: &'r [(&'n str, Vec<Entry>)],
        inherited: &'r [(&'n str, CustomValue<'n>)],
        element: u32,
        declaration: &'r dyn Fn(Source) -> Declared<'n>,
    ) -> Self {
        Resolver {
            own,
            inherited,
            element,
            declaration,
            slots: own.iter().map(|_| Slot::default()).collect(),
            started: 0,
            open: Vec::new(),
            active: Vec::new(),
            frames: Vec::new(),
            texts: Vec::new(),
            copied: 0,
        }
    }

    fn inherited(&self, name: &str) -> Option<&'r CustomValue<'n>> {
        let i = self
            .inherited
            .binary_search_by(|(n, _)| (*n).cmp(name))
            .ok()?;
        Some(&self.inherited[i].1)
    }

    /// Computes every custom property declared for the element, in order.
    pub(crate) fn custom_properties(&mut self) -> Vec<Option<CustomValue<'n>>> {
        for i in 0..self.own.len() as u32 {
            if !self.slots[i as usize].started {
                self.start(i);
                self.work();
            }
        }
        self.slots.iter().map(|s| s.value.clone()).collect()
    }

    /// The text a declaration's value becomes, `None` if it is invalid at
    /// computed-value time. The custom properties must have been computed.
    pub(crate) fn value(&mut self, d: &Declared<'n>) -> Option<Wtf8Buf> {
        self.run_value(d);
        self.work();
        let b = self.texts.pop().expect("the value's text");
        (!b.invalid).then_some(b.joined.text)
    }

    /// The CSS-wide keyword a value after substitution is, if it is one.
    pub(crate) fn keyword(text: &Wtf8Buf) -> Option<Keyword> {
        keyword(text.as_wtf8())
    }

    fn text(&mut self) -> &mut Buffer {
        self.texts.last_mut().expect("a text is being put together")
    }

    fn push_text(&mut self) {
        self.texts.push(Buffer {
            joined: Joined::new(),
            invalid: false,
        });
    }

    fn run_value(&mut self, d: &Declared<'n>) {
        let (src, range) = d.closed();
        self.push_text();
        self.frames.push(Frame::Run(Run::new(&src, range, false)));
    }

    fn work(&mut self) {
        while let Some(f) = self.frames.pop() {
            match f {
                Frame::Run(r) => self.run(r),
                Frame::Contents => {
                    let b = self.texts.pop().expect("the contents' text");
                    // Read again, and copied again by what it becomes, once
                    // for each level it is nested.
                    self.copied += b.joined.text.len();
                    if b.invalid || self.copied > MAX_WORK {
                        self.text().invalid = true;
                        continue;
                    }
                    let (p, range) = b.joined.parse();
                    self.replace_var(&Src::Owned(Rc::new(p.into_owned())), range);
                }
                Frame::Name(pending) => {
                    let b = self.texts.pop().expect("the name's text");
                    let name = (!b.invalid)
                        .then(|| only_ident(b.joined.text.as_wtf8()))
                        .flatten();
                    self.replace(name.as_deref(), pending);
                }
                Frame::Reference(i, pending) => {
                    let s = &self.slots[i as usize];
                    let (value, open, low) = (s.value.clone(), s.open, s.low);
                    if open {
                        self.reaches(low);
                    }
                    self.put(value.as_ref(), pending);
                }
                Frame::Property(i, walk, entry) => {
                    let b = self.texts.pop().expect("the property's text");
                    self.computed(i, walk, entry, b);
                }
            }
        }
    }

    /// The property being computed refers to one started at `index` whose
    /// component is still open, so both are in a cycle.
    fn reaches(&mut self, index: u32) {
        let &v = self
            .active
            .last()
            .expect("an open component has a property being computed");
        let v = &mut self.slots[v as usize];
        v.low = v.low.min(index);
        v.cyclic = true;
    }

    /// Goes on with a run up to its next reference.
    fn run(&mut self, mut r: Run<'n>) {
        let src = r.src.clone();
        let p = src.get();
        let list = &p.tokens;
        let first = r.at;
        while r.at < r.end {
            let k = r.at;
            let found = if r.early {
                if is_spread(list, k) {
                    Some(k + 3)
                } else if matches!(
                    reference(&list.get(k).token),
                    Some(Reference::Var | Reference::Other)
                ) {
                    // Left for later, contents and all.
                    r.at = list.value(k).end();
                    continue;
                } else {
                    None
                }
            } else {
                reference(&list.get(k).token).map(|_| k)
            };
            let Some(at) = found else {
                r.at += 1;
                continue;
            };
            self.push_source(p, first..k, r.from, list.get(k).start);
            let v = list.value(at);
            r.at = v.end();
            r.from = list.get(r.at - 1).end;
            self.frames.push(Frame::Run(r));
            match reference(v.token()).expect("a reference was found") {
                Reference::Other => self.text().invalid = true,
                Reference::Unit(name) => {
                    let d = list.get(at);
                    let number = number_text(p.source(d.start..d.end).as_bytes()).to_string();
                    self.replace(
                        Some(name),
                        Pending {
                            fallback: None,
                            number: Some(number),
                        },
                    );
                }
                Reference::Var => {
                    // The closer isn't part of the contents; every source
                    // is closed.
                    let contents = at + 1..v.end() - 1;
                    if has_spread(p, contents.clone()) {
                        self.push_text();
                        self.frames.push(Frame::Contents);
                        self.frames.push(Frame::Run(Run::new(&src, contents, true)));
                    } else {
                        self.replace_var(&src, contents);
                    }
                }
            }
            return;
        }
        if first < r.end {
            let to = list.get(r.end - 1).end;
            self.push_source(p, first..r.end, r.from, to);
        }
    }

    /// Adds source text to the innermost text. This isn't counted as work:
    /// it is no longer than the source, which is a declaration's, or was
    /// counted when it was put together.
    fn push_source(&mut self, p: &Parsed<'_>, tokens: Range<u32>, from: usize, to: usize) {
        let b = self.text();
        if !b.invalid {
            b.joined.push(Piece::new(p, tokens, from, to));
        }
    }

    /// Replaces a `var()` with these contents.
    fn replace_var(&mut self, src: &Src<'n>, contents: Range<u32>) {
        let p = src.get();
        let Some(args) = var_arguments(&p.tokens, contents) else {
            // Only after early substitution: the parser has checked the
            // arguments as written.
            self.text().invalid = true;
            return;
        };
        let pending = Pending {
            fallback: args.fallback.map(|f| (src.clone(), f)),
            number: None,
        };
        let mut name = args
            .name
            .clone()
            .map(|i| &p.tokens.get(i).token)
            .filter(|t| **t != Token::Whitespace);
        match (name.next(), name.next()) {
            (Some(Token::Ident(n)), None) => self.replace(Some(n), pending),
            // A name that isn't one yet, but may be after substitution.
            _ if args
                .name
                .clone()
                .any(|i| reference(&p.tokens.get(i).token).is_some()) =>
            {
                self.frames.push(Frame::Name(pending));
                self.push_text();
                self.frames
                    .push(Frame::Run(Run::new(src, args.name, false)));
            }
            _ => self.replace(None, pending),
        }
    }

    /// Replaces a reference to the custom property `name` (`None` if the
    /// name isn't one).
    fn replace(&mut self, name: Option<&str>, pending: Pending<'n>) {
        let Some(name) = name.filter(|n| is_custom_property_name(n)) else {
            return self.put(None, pending);
        };
        let Ok(i) = self.own.binary_search_by(|(n, _)| (*n).cmp(name)) else {
            return self.put(self.inherited(name), pending);
        };
        let s = &self.slots[i];
        if !s.started {
            self.frames.push(Frame::Reference(i as u32, pending));
            self.start(i as u32);
        } else if s.open {
            let index = s.index;
            self.reaches(index);
            self.put(None, pending);
        } else {
            let value = s.value.clone();
            self.put(value.as_ref(), pending);
        }
    }

    /// Puts a custom property's value in place of a reference to it, or if
    /// it has none, the reference's fallback.
    fn put(&mut self, value: Option<&CustomValue<'n>>, pending: Pending<'n>) {
        match (value, pending.fallback) {
            (Some(v), _) => {
                let piece = v.piece();
                self.copied += piece.text.len();
                let over = self.copied > MAX_WORK;
                let b = self.text();
                b.invalid |= over || b.joined.text.len() + piece.text.len() > MAX_TEXT;
                if b.invalid {
                    return;
                }
                if let Some(n) = pending.number {
                    // As `calc(X * (var(Y)))` (css-variables-2
                    // #variable-units).
                    b.joined.push_calc(&n);
                    b.joined.push(piece);
                    b.joined.push_str("))");
                } else {
                    b.joined.push(piece);
                }
            }
            (None, Some((src, range))) => {
                self.frames.push(Frame::Run(Run::new(&src, range, false)))
            }
            (None, None) => self.text().invalid = true,
        }
    }

    /// Starts computing a property.
    fn start(&mut self, i: u32) {
        let s = &mut self.slots[i as usize];
        s.started = true;
        s.open = true;
        s.index = self.started;
        s.low = self.started;
        self.started += 1;
        self.open.push(i);
        self.active.push(i);
        self.walk(i, Walk::default());
    }

    /// Goes on with the property's declarations, in decreasing precedence.
    fn walk(&mut self, i: u32, mut walk: Walk) {
        let (name, entries) = &self.own[i as usize];
        while let Some(e) = walk.next(entries) {
            if let Some(k) = e.keyword {
                match walk.keyword(&e, k) {
                    Some(o) => return self.defaulted(i, name, o),
                    None => continue,
                }
            }
            let d = (self.declaration)(e.source);
            if d.classified.references {
                self.frames.push(Frame::Property(i, walk, e));
                self.run_value(&d);
                return;
            }
            let (src, range) = d.closed();
            let value = match src {
                Src::Borrowed(p) => {
                    let piece = Piece::of(p, range);
                    self.custom_value(e, Text::Source(piece.text), piece.first, piece.last)
                }
                Src::Owned(p) => {
                    let piece = Piece::of(&p, range);
                    self.owned_value(e, piece)
                }
            };
            return self.finish(i, Some(value));
        }
        self.defaulted(i, name, Outcome::Unset);
    }

    fn custom_value(&self, e: Entry, text: Text<'n>, first: Edge, last: Edge) -> CustomValue<'n> {
        CustomValue {
            source: e.source,
            element: self.element,
            text,
            first,
            last,
        }
    }

    fn owned_value(&self, e: Entry, piece: Piece<'_>) -> CustomValue<'n> {
        let mut text = Wtf8Buf::with_capacity(piece.text.len());
        text.push_wtf8(piece.text);
        self.custom_value(e, Text::Owned(Rc::new(text)), piece.first, piece.last)
    }

    /// The property's value after substitution is in `b`.
    fn computed(&mut self, i: u32, mut walk: Walk, e: Entry, b: Buffer) {
        if b.invalid {
            return self.finish(i, None);
        }
        if let Some(k) = keyword(b.joined.text.as_wtf8()) {
            return match walk.keyword(&e, k) {
                Some(o) => self.defaulted(i, self.own[i as usize].0, o),
                None => self.walk(i, walk),
            };
        }
        // Without the whitespace around it, as when the parser reads a
        // value.
        let (p, range) = b.joined.parse();
        let blank = |i: u32| p.tokens.get(i).token == Token::Whitespace;
        let start = range.clone().find(|&i| !blank(i)).unwrap_or(range.end);
        let end = range.rev().find(|&i| !blank(i)).map_or(start, |i| i + 1);
        let value = self.owned_value(e, Piece::of(&p, start..end));
        self.finish(i, Some(value));
    }

    /// The property's declarations come down to defaulting. It is inherited
    /// and its initial value is the guaranteed-invalid value.
    fn defaulted(&mut self, i: u32, name: &str, o: Outcome) {
        let value = match o {
            Outcome::Initial => None,
            _ => self.inherited(name).cloned(),
        };
        self.finish(i, value);
    }

    fn finish(&mut self, i: u32, value: Option<CustomValue<'n>>) {
        self.active.pop();
        let s = &mut self.slots[i as usize];
        s.value = if s.cyclic { None } else { value };
        if s.low == s.index {
            // The first of its component, and the last to finish.
            while let Some(m) = self.open.pop() {
                self.slots[m as usize].open = false;
                if m == i {
                    break;
                }
            }
        }
    }
}

/// Whether an early-invoked function is in these contents, outside other
/// functions' contents.
fn has_spread(p: &Parsed<'_>, contents: Range<u32>) -> bool {
    let list = &p.tokens;
    let mut at = contents.start;
    while at != contents.end {
        if is_spread(list, at) {
            return true;
        }
        at = match reference(&list.get(at).token) {
            Some(Reference::Var | Reference::Other) => list.value(at).end(),
            _ => at + 1,
        };
    }
    false
}

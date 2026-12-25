//! Substituted text. Substitution works on tokens, not text (css-values-5
//! #resolve-property), and its result has to keep the text as the author
//! wrote it (css-variables-2 #serializing-custom-props). So a result is the
//! pieces' own text, joined with an empty comment wherever joining alone
//! would read back as different tokens (css-syntax-3 #serialization).

use optimal_css::{ErrorKind, Kind, ParseError, Parsed, Token, parse_component_values};
use optimal_wtf8::{Wtf8, Wtf8Buf};
use std::ops::Range;

/// What kind of token is at an end of a piece of text, as far as joining it
/// to another matters: the rows and columns of css-syntax-3's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EdgeKind {
    /// Nothing that can join: no text, a comment, or any token not below.
    None,
    Ident,
    /// The identifier `--`, which `>` turns into a CDC.
    DoubleDash,
    Function,
    Url,
    AtKeyword,
    Hash,
    Dimension,
    Number,
    Percentage,
    Cdc,
    OpenParen,
    Whitespace,
    /// A delimiter that can start or continue another token.
    Delim(char),
}

/// An end of a piece of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Edge {
    kind: EdgeKind,
    /// Whether the token has an escape: one in hex at its end would take a
    /// whitespace after it as its terminator.
    escape: bool,
}

impl Edge {
    pub(crate) const NONE: Edge = Edge {
        kind: EdgeKind::None,
        escape: false,
    };

    fn of(p: &Parsed<'_>, i: u32) -> Edge {
        let s = p.tokens.get(i);
        let kind = match &s.token {
            Token::Ident(n) if n == "--" => EdgeKind::DoubleDash,
            Token::Ident(_) => EdgeKind::Ident,
            Token::Function(_) => EdgeKind::Function,
            Token::Url(_) => EdgeKind::Url,
            Token::AtKeyword(_) => EdgeKind::AtKeyword,
            Token::Hash(..) => EdgeKind::Hash,
            Token::Dimension(..) => EdgeKind::Dimension,
            Token::Number(_) => EdgeKind::Number,
            Token::Percentage { .. } => EdgeKind::Percentage,
            Token::Cdc => EdgeKind::Cdc,
            Token::OpenParen => EdgeKind::OpenParen,
            Token::Whitespace => EdgeKind::Whitespace,
            Token::Delim(c) => EdgeKind::Delim(*c),
            _ => EdgeKind::None,
        };
        let escape = matches!(
            kind,
            EdgeKind::Ident | EdgeKind::AtKeyword | EdgeKind::Hash | EdgeKind::Dimension
        ) && p.source(s.start..s.end).as_bytes().contains(&b'\\');
        Edge { kind, escape }
    }
}

/// What has to go between two tokens with nothing between them, so that
/// they read back as themselves.
fn separator(last: Edge, first: Edge) -> &'static str {
    use EdgeKind::*;
    if last.kind == Delim('\\') {
        // A backslash is only a delimiter in front of a newline.
        return "\n";
    }
    if last.escape && first.kind == Whitespace {
        return "/**/";
    }
    let name = matches!(first.kind, Ident | DoubleDash | Function | Url | Cdc);
    let numeric = matches!(first.kind, Number | Percentage | Dimension);
    let minus = first.kind == Delim('-');
    let joins = match last.kind {
        Ident | DoubleDash => {
            name || numeric
                || minus
                || first.kind == OpenParen
                // Not in the table: `--` and `>` make a CDC.
                || (last.kind == DoubleDash && first.kind == Delim('>'))
        }
        AtKeyword | Hash | Dimension | Delim('#' | '-') => name || numeric || minus,
        Number => name || numeric || first.kind == Delim('%'),
        Delim('@') => name || minus,
        Delim('.' | '+') => numeric,
        Delim('/') => first.kind == Delim('*'),
        // Not in the table: `<!` and `--` make a CDO.
        Delim('!') => name,
        _ => false,
    };
    if joins { "/**/" } else { "" }
}

/// A piece of text with its ends.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece<'t> {
    pub(crate) text: Wtf8<'t>,
    pub(crate) first: Edge,
    pub(crate) last: Edge,
}

impl<'t> Piece<'t> {
    /// The text from byte `from` through `to`, whose tokens are `tokens`.
    /// Whatever else is in it is comments.
    pub(crate) fn new(p: &'t Parsed<'_>, tokens: Range<u32>, from: usize, to: usize) -> Self {
        let mut first = Edge::NONE;
        let mut last = Edge::NONE;
        if !tokens.is_empty() {
            if p.tokens.get(tokens.start).start == from {
                first = Edge::of(p, tokens.start);
            }
            if p.tokens.get(tokens.end - 1).end == to {
                last = Edge::of(p, tokens.end - 1);
            }
        }
        Piece {
            text: p.source(from..to),
            first,
            last,
        }
    }

    /// The text of `tokens`, without the comments around them.
    pub(crate) fn of(p: &'t Parsed<'_>, tokens: Range<u32>) -> Self {
        if tokens.is_empty() {
            return Piece {
                text: Wtf8::EMPTY,
                first: Edge::NONE,
                last: Edge::NONE,
            };
        }
        let from = p.tokens.get(tokens.start).start;
        let to = p.tokens.get(tokens.end - 1).end;
        Piece::new(p, tokens, from, to)
    }
}

/// Text being put together from pieces.
#[derive(Clone, Debug)]
pub(crate) struct Joined {
    pub(crate) text: Wtf8Buf,
    last: Edge,
}

impl Joined {
    pub(crate) fn new() -> Self {
        Joined {
            text: Wtf8Buf::default(),
            last: Edge::NONE,
        }
    }

    pub(crate) fn push(&mut self, p: Piece<'_>) {
        if p.text.is_empty() {
            return;
        }
        self.text.push_str(separator(self.last, p.first));
        self.text.push_wtf8(p.text);
        self.last = p.last;
    }

    /// Adds text that no token joins with at either end.
    pub(crate) fn push_str(&mut self, s: &str) {
        self.push(Piece {
            text: Wtf8::from_str(s),
            first: Edge::NONE,
            last: Edge::NONE,
        });
    }

    /// Adds `calc(` and a number to multiply by what comes next, up to the
    /// parenthesis around that.
    pub(crate) fn push_calc(&mut self, number: &str) {
        self.push(Piece {
            text: Wtf8::from_str("calc("),
            first: Edge {
                kind: EdgeKind::Function,
                escape: false,
            },
            last: Edge::NONE,
        });
        self.push_str(number);
        self.push_str(" * (");
    }

    /// The text, parsed.
    pub(crate) fn parse(&self) -> (Parsed<'_>, Range<u32>) {
        parse_component_values(self.text.as_wtf8())
    }
}

/// If a value runs to the end of its input with something still open (a
/// function, block, string, URL or escape), the same value closed, parsed on
/// its own: at the end of input css-syntax-3 closes them all, so their
/// contents must not take in what a substitution puts after them.
pub(crate) fn closed(p: &Parsed<'_>, value: Range<u32>) -> Option<(Parsed<'static>, Range<u32>)> {
    if value.is_empty() || value.end as usize != p.tokens.len() {
        return None;
    }
    let mut suffix = String::new();
    let last = p.tokens.get(value.end - 1);
    let text = p.source(last.start..last.end);
    let at_end = |k| {
        p.errors
            .iter()
            .any(|e| matches!(e, ParseError::Token(t) if t.kind == k))
    };
    match &last.token {
        Token::String(_) if at_end(ErrorKind::EofInString) => {
            // A backslash at the end of a string is dropped, as one before
            // a newline is.
            let slashes = text.as_bytes().iter().rev().take_while(|&&b| b == b'\\');
            if slashes.count() % 2 == 1 {
                suffix.push('\n');
            }
            suffix.push(char::from(text.as_bytes()[0]));
        }
        t => {
            // A backslash at the end of anything else is U+FFFD.
            if at_end(ErrorKind::EofInEscape) {
                suffix.push('\u{FFFD}');
            }
            if matches!(t, Token::Url(_)) && at_end(ErrorKind::EofInUrl) {
                suffix.push(')');
            }
        }
    }
    // Only the last value of a level can be open. Collect the closers from
    // the outside in.
    let mut closers = Vec::new();
    let mut level = Some(p.tokens.values(value.clone()));
    while let Some(vs) = level {
        level = None;
        if let Some(v) = vs.last()
            && !v.is_closed()
        {
            let (closer, inner) = match v.kind() {
                Kind::Function(_, inner) => (')', inner),
                Kind::Block(optimal_css::BlockKind::Paren, inner) => (')', inner),
                Kind::Block(optimal_css::BlockKind::Square, inner) => (']', inner),
                Kind::Block(optimal_css::BlockKind::Curly, inner) => ('}', inner),
                Kind::Token(_) => unreachable!("only functions and blocks can be open"),
            };
            closers.push(closer);
            level = Some(inner);
        }
    }
    suffix.extend(closers.iter().rev());
    if suffix.is_empty() {
        return None;
    }
    let mut out = Wtf8Buf::default();
    out.push_wtf8(p.source(p.tokens.get(value.start).start..last.end));
    out.push_str(&suffix);
    let (parsed, range) = parse_component_values(out.as_wtf8());
    Some((parsed.into_owned(), range))
}

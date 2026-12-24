//! What an arbitrary substitution function looks like in a value: finding
//! them, and splitting `var()`'s contents by its argument grammar
//! (css-variables-2 #using-variables, css-values-5
//! #component-function-commas).

use optimal_css::{BlockKind, Kind, Token, TokenList, Values};
use std::ops::Range;

/// The arbitrary substitution functions besides `var()` (css-values-5
/// appendix A, with css-env-1 for `env()` and css-mixins-1 for dashed
/// functions, which start with `--`). A value holding one is assumed
/// valid, its arguments unchecked; none is replaced yet.
const NOT_REPLACED_YET: &[&str] = &["attr", "env", "ident", "if", "inherit", "random-item"];

/// An arbitrary substitution function, or a variable unit reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reference<'t> {
    /// `var()`
    Var,
    /// A dimension whose unit is a `<dashed-ident>`: the unit
    /// (css-variables-2 #variable-units).
    Unit(&'t str),
    /// Another one, not replaced yet.
    Other,
}

/// Whether an identifier can name a custom property: `--` followed by
/// something (`--` alone is reserved, css-variables-2
/// #typedef-custom-property-name).
pub(crate) fn is_custom_property_name(ident: &str) -> bool {
    ident.len() > 2 && ident.starts_with("--")
}

/// The reference that starts at a token, if one does.
pub(crate) fn reference<'t>(token: &'t Token<'_>) -> Option<Reference<'t>> {
    match token {
        Token::Function(name) if name.eq_ignore_ascii_case("var") => Some(Reference::Var),
        Token::Function(name)
            if name.starts_with("--")
                || NOT_REPLACED_YET
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case(name)) =>
        {
            Some(Reference::Other)
        }
        Token::Dimension(_, unit) if is_custom_property_name(unit) => Some(Reference::Unit(unit)),
        _ => None,
    }
}

/// `var()`'s arguments, as token ranges: the name (one token or more) and
/// the fallback, if there was a comma (it may be empty).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Arguments {
    pub(crate) name: Range<u32>,
    pub(crate) fallback: Option<Range<u32>>,
}

/// Whether a token can't be at the top level of a `<declaration-value>`
/// (css-syntax-3), besides what can't be anywhere in one.
fn ends_declaration_value(t: &Token<'_>) -> bool {
    matches!(t, Token::Semicolon | Token::Delim('!'))
}

/// Whether the top level of `range` is that of a `<declaration-value>`,
/// and whether it holds anything but whitespace.
fn top_level(list: &TokenList<'_>, range: Range<u32>) -> Option<bool> {
    let mut any = false;
    for v in list.values(range) {
        if ends_declaration_value(v.token()) {
            return None;
        }
        any |= *v.token() != Token::Whitespace;
    }
    Some(any)
}

/// The first token of `range` that isn't whitespace.
fn skip_whitespace(list: &TokenList<'_>, range: Range<u32>) -> u32 {
    let mut at = range.start;
    while at < range.end && list.get(at).token == Token::Whitespace {
        at += 1;
    }
    at
}

/// The contents of the `{}`-block at token `at`, and where it ends.
fn curly(list: &TokenList<'_>, at: u32, end: u32) -> Option<(Range<u32>, u32)> {
    if at == end {
        return None;
    }
    let v = list.value(at);
    match v.kind() {
        Kind::Block(BlockKind::Curly, inner) => Some((inner.range(), v.end())),
        _ => None,
    }
}

/// Splits the contents of a `var()` by its argument grammar, `var(
/// <declaration-value> , <declaration-value>? )`. Both are free-form
/// productions: a `{}`-block around one isn't part of it. Without one, the
/// name ends at the first comma and holds no `{}`-block; the fallback is a
/// non-strict one, which may hold both.
pub(crate) fn var_arguments(list: &TokenList<'_>, contents: Range<u32>) -> Option<Arguments> {
    let end = contents.end;
    let mut at = skip_whitespace(list, contents);
    let name = if let Some((inner, after)) = curly(list, at, end) {
        at = skip_whitespace(list, after..end);
        if at < end && list.get(at).token != Token::Comma {
            return None;
        }
        inner
    } else {
        let start = at;
        while at < end && list.get(at).token != Token::Comma {
            if list.get(at).token == Token::OpenCurly {
                return None;
            }
            at = list.value(at).end();
        }
        start..at
    };
    if !top_level(list, name.clone())? {
        return None;
    }
    let fallback = if at == end {
        None
    } else {
        let rest = at + 1..end;
        let at = skip_whitespace(list, rest.clone());
        let fallback = if let Some((inner, after)) = curly(list, at, end) {
            if skip_whitespace(list, after..end) != end {
                return None;
            }
            inner
        } else {
            rest
        };
        top_level(list, fallback.clone())?;
        Some(fallback)
    };
    Some(Arguments { name, fallback })
}

/// What [`check`] found in a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Checked {
    /// Whether it holds an arbitrary substitution function or a variable
    /// unit reference.
    pub(crate) references: bool,
    /// Whether it is a `<declaration-value>?` whose `var()`s all match
    /// their argument grammar.
    pub(crate) valid: bool,
}

/// Looks through a declaration's value. Iterative, so deeply nested values
/// can't exhaust the stack.
pub(crate) fn check(values: Values<'_, '_>) -> Checked {
    let list = values.tokens();
    let mut out = Checked {
        references: false,
        valid: top_level(list, values.range()).is_some(),
    };
    let mut stack = vec![values];
    while let Some(vs) = stack.pop() {
        for v in vs {
            let r = reference(v.token());
            out.references |= r.is_some();
            match v.kind() {
                Kind::Function(_, inner) => {
                    if r == Some(Reference::Var) && var_arguments(list, inner.range()).is_none() {
                        out.valid = false;
                    }
                    stack.push(inner);
                }
                Kind::Block(_, inner) => stack.push(inner),
                // A closer left on its own is unmatched.
                Kind::Token(
                    Token::BadString
                    | Token::BadUrl
                    | Token::CloseParen
                    | Token::CloseSquare
                    | Token::CloseCurly,
                ) => out.valid = false,
                Kind::Token(_) => {}
            }
        }
    }
    out
}

/// Whether the spread syntax starts at token `at`: `...` with nothing
/// between the dots, or between them and the arbitrary substitution
/// function after them (css-values-5 #early-resolution). `at` is in the
/// contents of a function that is closed, so the closer is after it.
pub(crate) fn is_spread(list: &TokenList<'_>, at: u32) -> bool {
    (at..at + 3)
        .all(|i| list.get(i).token == Token::Delim('.') && list.get(i).end == list.get(i + 1).start)
        && matches!(
            reference(&list.get(at + 3).token),
            Some(Reference::Var | Reference::Other)
        )
}

//! A literal model of arbitrary substitution (css-values-5 appendix A,
//! css-variables-2), for differential tests: values are trees of nodes,
//! substitution is the spec's recursion step by step, and each property is
//! computed from scratch, with the guards of css-values-5
//! #substitution-context as a list, not as part of a search that visits
//! each property once. It shares the CSS parser with the production code,
//! and not the way results are joined into text: it gives tokens.

#![allow(dead_code)]

use optimal_css::{BlockKind, ComponentValue, Kind, Number, Parsed, Token};
use std::ops::Range;

/// A component value, owned.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// A token, and whether the next one follows it with nothing between.
    Token(Token<'static>, bool),
    Function(String, Vec<Node>),
    Block(BlockKind, Vec<Node>),
}

fn node(v: ComponentValue<'_, '_>, p: &Parsed<'_>) -> Node {
    let children = |inner: optimal_css::Values<'_, '_>| inner.map(|v| node(v, p)).collect();
    match v.kind() {
        Kind::Token(t) => {
            let next = v.index() + 1;
            let glued = (next as usize) < p.tokens.len()
                && p.tokens.get(next).start == p.tokens.get(v.index()).end;
            Node::Token(t.clone().into_owned(), glued)
        }
        Kind::Function(n, inner) => Node::Function(n.to_string(), children(inner)),
        Kind::Block(k, inner) => Node::Block(k, children(inner)),
    }
}

/// A declaration's value.
pub fn nodes(p: &Parsed<'_>, value: Range<u32>) -> Vec<Node> {
    p.values(value).map(|v| node(v, p)).collect()
}

/// The tokens of a value, for comparing. Whitespace next to whitespace
/// counts as one: no grammar tells them apart, and css-syntax-3's
/// serialization joins them.
pub fn tokens(v: &[Node]) -> String {
    let mut out = String::new();
    for (i, n) in v.iter().enumerate() {
        if i > 0 && blank(n) && blank(&v[i - 1]) {
            continue;
        }
        match n {
            Node::Token(t, _) => out += &format!("{t:?} "),
            Node::Function(n, inner) => out += &format!("Function({n:?}) {}) ", tokens(inner)),
            Node::Block(k, inner) => out += &format!("{k:?} {}/{k:?} ", tokens(inner)),
        }
    }
    out
}

/// A value as text that parses to the same tokens: an empty comment between
/// every two, and anything unusual in a name escaped.
pub fn text(v: &[Node]) -> String {
    let escape = |c: char| format!("\\{:x} ", c as u32);
    let name = |n: &str, ident: bool| -> String {
        n.char_indices()
            .map(|(i, c)| match c {
                '0'..='9' if ident && i == 0 => escape(c),
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => c.to_string(),
                '-' if i > 0 || matches!(n.as_bytes().get(1), Some(b'-' | b'a'..=b'z')) => {
                    c.to_string()
                }
                c => escape(c),
            })
            .collect()
    };
    let real = |v: f64| {
        if v.is_infinite() {
            // How a number out of range is read.
            format!("{}1e999", if v < 0.0 { "-" } else { "" })
        } else {
            format!("{v:?}")
        }
    };
    let number = |n: &Number| {
        if n.is_integer && n.value.is_finite() {
            format!("{}", n.value)
        } else {
            real(n.value)
        }
    };
    v.iter()
        .map(|n| match n {
            Node::Function(n, inner) => format!("{}({})", name(n, true), text(inner)),
            Node::Block(BlockKind::Curly, inner) => format!("{{{}}}", text(inner)),
            Node::Block(BlockKind::Square, inner) => format!("[{}]", text(inner)),
            Node::Block(BlockKind::Paren, inner) => format!("({})", text(inner)),
            Node::Token(t, _) => match t {
                Token::Ident(n) => name(n, true),
                Token::AtKeyword(n) => format!("@{}", name(n, true)),
                Token::Hash(n, _) => format!("#{}", name(n, false)),
                Token::String(s) => format!("\"{}\"", s.chars().map(escape).collect::<String>()),
                Token::Url(s) => format!("url({})", s.chars().map(escape).collect::<String>()),
                Token::Delim('\\') => "\\\n".into(),
                Token::Delim(c) => c.to_string(),
                Token::Number(n) => number(n),
                Token::Percentage { value, .. } => format!("{}%", real(*value)),
                Token::Dimension(n, u) => match u.chars().next() {
                    // `e` would read as an exponent.
                    Some(c @ ('e' | 'E')) => number(n) + &escape(c) + &name(&u[1..], false),
                    _ => number(n) + &name(u, true),
                },
                Token::Whitespace => " ".into(),
                Token::Cdo => "<!--".into(),
                Token::Cdc => "-->".into(),
                Token::Colon => ":".into(),
                Token::Semicolon => ";".into(),
                Token::Comma => ",".into(),
                t => unreachable!("{t:?} in a valid value"),
            },
        })
        .collect::<Vec<_>>()
        .join("/**/")
}

fn blank(n: &Node) -> bool {
    matches!(n, Node::Token(Token::Whitespace, _))
}

/// A value without the whitespace around it.
pub fn trim(v: &[Node]) -> &[Node] {
    let Some(start) = v.iter().position(|n| !blank(n)) else {
        return &[];
    };
    let end = v.iter().rposition(|n| !blank(n)).unwrap() + 1;
    &v[start..end]
}

/// "An arbitrary substitution function": here also a variable unit.
fn is_reference(n: &Node) -> bool {
    match n {
        Node::Function(n, _) => {
            n.starts_with("--")
                || [
                    "var",
                    "env",
                    "attr",
                    "if",
                    "inherit",
                    "ident",
                    "random-item",
                ]
                .contains(&n.to_ascii_lowercase().as_str())
        }
        Node::Token(Token::Dimension(_, u), _) => u.starts_with("--") && u.len() > 2,
        _ => false,
    }
}

fn is_function_reference(n: &Node) -> bool {
    is_reference(n) && matches!(n, Node::Function(..))
}

fn is_var(n: &Node) -> bool {
    matches!(n, Node::Function(n, _) if n.eq_ignore_ascii_case("var"))
}

/// Whether a value has something to substitute, at any depth.
pub fn has_references(v: &[Node]) -> bool {
    v.iter().any(|n| {
        is_reference(n)
            || match n {
                Node::Function(_, inner) | Node::Block(_, inner) => has_references(inner),
                Node::Token(..) => false,
            }
    })
}

/// `<declaration-value>?` (css-syntax-3), and every `var()` in it matches
/// its argument grammar.
pub fn is_declaration_value(v: &[Node]) -> bool {
    fn inside(v: &[Node]) -> bool {
        v.iter().all(|n| match n {
            Node::Token(t, _) => !matches!(
                t,
                Token::BadString
                    | Token::BadUrl
                    | Token::CloseParen
                    | Token::CloseSquare
                    | Token::CloseCurly
            ),
            Node::Function(_, inner) => inside(inner) && (!is_var(n) || arguments(inner).is_some()),
            Node::Block(_, inner) => inside(inner),
        })
    }
    top_level(v) && inside(v)
}

fn top_level(v: &[Node]) -> bool {
    !v.iter()
        .any(|n| matches!(n, Node::Token(Token::Semicolon | Token::Delim('!'), _)))
}

fn comma(n: &Node) -> bool {
    matches!(n, Node::Token(Token::Comma, _))
}

/// `var( <declaration-value> , <declaration-value>? )`: the name and the
/// fallback. Tries every place the first production could end.
fn arguments(v: &[Node]) -> Option<(Vec<Node>, Option<Vec<Node>>)> {
    // A free-form production (css-values-5 #component-function-commas):
    // its contents, if `v` is one.
    let free_form = |v: &[Node], strict: bool| -> Option<Vec<Node>> {
        let t = trim(v);
        match t.first() {
            Some(Node::Block(BlockKind::Curly, inner)) => {
                (t.len() == 1 && top_level(inner)).then(|| inner.clone())
            }
            _ => {
                let bare = !v
                    .iter()
                    .any(|n| comma(n) || matches!(n, Node::Block(BlockKind::Curly, _)));
                ((bare || !strict) && top_level(v)).then(|| v.to_vec())
            }
        }
    };
    let split = v.iter().position(comma);
    let name = free_form(&v[..split.unwrap_or(v.len())], true)?;
    if trim(&name).is_empty() {
        return None;
    }
    let fallback = match split {
        None => None,
        Some(c) => Some(free_form(&v[c + 1..], false)?),
    };
    Some((name, fallback))
}

/// What the model needs of the element: the value of a custom property.
pub trait Element {
    /// The computed value of a custom property (`None`: the
    /// guaranteed-invalid value), computed under the guards in `s`.
    fn custom(&self, name: &str, s: &mut Guards) -> Option<Vec<Node>>;
}

/// The guarded substitution contexts, outermost first: a property's name
/// and whether it was marked cyclic.
#[derive(Debug, Default)]
pub struct Guards(Vec<(String, bool)>);

impl Guards {
    /// Runs `f` with the property guarded; `None` if it is cyclic.
    pub fn guard<T>(&mut self, name: &str, f: impl FnOnce(&mut Guards) -> Option<T>) -> Option<T> {
        if let Some(at) = self.0.iter().position(|(n, _)| n == name) {
            for g in &mut self.0[at..] {
                g.1 = true;
            }
            return None;
        }
        self.0.push((name.to_string(), false));
        let v = f(self);
        let (_, cyclic) = self.0.pop().unwrap();
        if cyclic { None } else { v }
    }
}

/// "Substitute arbitrary substitution functions". `None` is a result with
/// the guaranteed-invalid value in it; every function is still replaced.
pub fn substitute(v: &[Node], el: &dyn Element, s: &mut Guards) -> Option<Vec<Node>> {
    let mut out = Some(Vec::new());
    for n in v {
        let with = match n {
            _ if is_reference(n) => replace(n, el, s),
            Node::Function(name, inner) => {
                substitute(inner, el, s).map(|i| vec![Node::Function(name.clone(), i)])
            }
            Node::Block(k, inner) => substitute(inner, el, s).map(|i| vec![Node::Block(*k, i)]),
            n => Some(vec![n.clone()]),
        };
        out = match (out, with) {
            (Some(mut o), Some(w)) => {
                o.extend(w);
                Some(o)
            }
            _ => None,
        };
    }
    out
}

fn replace(n: &Node, el: &dyn Element, s: &mut Guards) -> Option<Vec<Node>> {
    if let Node::Token(Token::Dimension(number, unit), _) = n {
        // calc(X * (var(Y)))
        let ws = || Node::Token(Token::Whitespace, true);
        let value = el.custom(unit, s)?;
        return Some(vec![Node::Function(
            "calc".into(),
            vec![
                Node::Token(Token::Number(*number), true),
                ws(),
                Node::Token(Token::Delim('*'), true),
                ws(),
                Node::Block(BlockKind::Paren, value),
            ],
        )]);
    }
    let Node::Function(_, contents) = n else {
        unreachable!()
    };
    if !is_var(n) {
        return None;
    }
    let early = substitute_early(contents, el, s)?;
    let (name, fallback) = arguments(&early)?;
    let name = substitute(&name, el, s);
    let value = match name.as_deref().map(trim) {
        Some([Node::Token(Token::Ident(i), _)]) if i.starts_with("--") && i.len() > 2 => {
            el.custom(i, s)
        }
        _ => None,
    };
    match (value, fallback) {
        (Some(v), _) => Some(v),
        (None, Some(f)) => substitute(&f, el, s),
        (None, None) => None,
    }
}

/// "Substitute early-invoked functions".
fn substitute_early(v: &[Node], el: &dyn Element, s: &mut Guards) -> Option<Vec<Node>> {
    let dot = |n: Option<&Node>| matches!(n, Some(Node::Token(Token::Delim('.'), true)));
    let mut out = Some(Vec::new());
    let mut i = 0;
    while i < v.len() {
        let spread = dot(v.get(i))
            && dot(v.get(i + 1))
            && dot(v.get(i + 2))
            && v.get(i + 3).is_some_and(is_function_reference);
        let with = if spread {
            i += 3;
            replace(&v[i], el, s)
        } else {
            match &v[i] {
                n if is_function_reference(n) => Some(vec![n.clone()]),
                Node::Function(name, inner) => {
                    substitute_early(inner, el, s).map(|i| vec![Node::Function(name.clone(), i)])
                }
                Node::Block(k, inner) => {
                    substitute_early(inner, el, s).map(|i| vec![Node::Block(*k, i)])
                }
                n => Some(vec![n.clone()]),
            }
        };
        i += 1;
        out = match (out, with) {
            (Some(mut o), Some(w)) => {
                o.extend(w);
                Some(o)
            }
            _ => None,
        };
    }
    out
}

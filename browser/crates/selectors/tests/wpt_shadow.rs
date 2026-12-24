//! Runs the shadow tree tests of web-platform-tests (`css/css-shadow` with
//! its `part` directory, `css/selectors/featureless-*`, and
//! `css/css-nesting/host-nesting-*`; BSD 3-clause licence).
//!
//! Each file is parsed with our HTML parser, its declarative shadow roots
//! are attached, and its scripts are read by a small interpreter for what
//! these tests do in a straight line: `attachShadow()`, `innerHTML`, class
//! and attribute changes, custom elements made from a template, and
//! asserts. A small cascade (selector matching, specificity, tree order of
//! contexts, `!important`, nesting, inheritance through the flat tree)
//! gives the values that `getComputedStyle()` is asked for. In a reference
//! test, which asks for a green box and no red, no element that is rendered
//! may end up red, and one must be green.
//!
//! `browser/conformance/wpt-shadow.json` lists the files that are left out,
//! each with the reason (crash tests aside), the red boxes that a reference test covers with a
//! green one, and the corrections where the suite contradicts the
//! specifications. A file that the list doesn't name must run, with at
//! least one check, and a stale entry fails.
//!
//! Suite location: `WPT_SELECTORS` (default `browser/build/wpt-selectors`)
//! and `WPT_CSS` (default `browser/build/wpt-css`), filled by
//! `browser/scripts/fetch-test-suites.sh`. A missing suite fails.

mod common;

use common::js::{Tok, lex};
use common::tree::{El, HTML, Kind, Tree};
use optimal_css::{AcceptAll, BlockItem, Declaration, Parsed, Rule, parse_stylesheet};
use optimal_dom::Document;
use optimal_html::tree_builder::{ParseOptions, parse_document};
use optimal_selectors::{
    MatchContext, MatchSession, Namespaces, PseudoElement, Scope, SelectorList, Specificity,
    parse_selector,
};
use optimal_wtf8::Wtf8;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// A style rule: its selectors, those of the rules around it, and its
/// declarations (name, value, important).
struct StyleRule {
    list: SelectorList,
    nesting: Vec<SelectorList>,
    declarations: Vec<(String, String, bool)>,
}

fn source(p: &Parsed<'_>, range: std::ops::Range<u32>) -> String {
    let mut spans = p.values(range).map(|v| v.span());
    let Some(first) = spans.next() else {
        return String::new();
    };
    let end = spans.last().map_or(first.end, |s| s.end);
    p.source(first.start..end)
        .to_string_lossy()
        .trim()
        .to_string()
}

/// The style rules of a style sheet, in order. `@media` counts as true (the
/// tests only ask whether the width is at least zero).
fn style_rules(css: &str) -> Vec<StyleRule> {
    let (p, top) = parse_stylesheet(Wtf8::from_str(css), &mut AcceptAll);
    let mut ns = Namespaces::new();
    let mut out = Vec::new();
    for id in top {
        rule(&p, &p.rules[id as usize], &mut ns, &[], &mut out);
    }
    out
}

fn declarations(p: &Parsed<'_>, decls: &[Declaration]) -> Vec<(String, String, bool)> {
    decls
        .iter()
        .map(|d| {
            let name = p.name(d.name);
            let name = if name.starts_with("--") {
                name.to_string()
            } else {
                name.to_ascii_lowercase()
            };
            (name, source(p, d.value.clone()), d.important)
        })
        .collect()
}

fn rule(
    p: &Parsed<'_>,
    r: &Rule,
    ns: &mut Namespaces,
    nesting: &[SelectorList],
    out: &mut Vec<StyleRule>,
) {
    let nested = |declarations| StyleRule {
        list: parse_selector("&", &Namespaces::new()).unwrap(),
        nesting: nesting.to_vec(),
        declarations,
    };
    match r {
        Rule::At {
            name,
            prelude,
            block,
        } => match (p.name(*name), block) {
            ("namespace", None) => {
                let text = source(p, prelude.clone());
                let (prefix, url) = text.split_once("url(").expect("@namespace url()");
                let url = url.trim_end_matches(')');
                match prefix.trim() {
                    "" => ns.set_default(url),
                    prefix => ns.declare(prefix, url),
                }
            }
            ("media", Some(items)) => {
                for item in items {
                    match item {
                        BlockItem::Rule(id) => rule(p, &p.rules[*id as usize], ns, nesting, out),
                        BlockItem::Declarations(d) => out.push(nested(declarations(p, d))),
                    }
                }
            }
            (other, _) => panic!("@{other} is not read"),
        },
        Rule::Qualified {
            prelude,
            declarations: d,
            children,
        } => {
            let mut text = source(p, prelude.clone());
            if !nesting.is_empty() && !text.contains('&') {
                text = format!("& {text}");
            }
            // An invalid selector drops the rule.
            let Ok(list) = parse_selector(&text, ns) else {
                return;
            };
            out.push(StyleRule {
                list: list.clone(),
                nesting: nesting.to_vec(),
                declarations: declarations(p, d),
            });
            let mut inner = nesting.to_vec();
            inner.push(list);
            for id in children {
                rule(p, &p.rules[*id as usize], ns, &inner, out);
            }
        }
        Rule::NestedDeclarations(d) => out.push(nested(declarations(p, d))),
    }
}

/// The largest specificity in the innermost of `nesting`, for `&`.
fn nesting_specificity(nesting: &[SelectorList]) -> Specificity {
    let Some((last, outer)) = nesting.split_last() else {
        return Specificity::ZERO;
    };
    let outer = nesting_specificity(outer);
    last.0.iter().map(|s| s.specificity(outer)).max().unwrap()
}

/// The longhands that `name: value` sets, of those the tests use.
fn longhands(name: &str, value: &str) -> Vec<(String, String)> {
    match name {
        "background" => vec![("background-color".into(), value.into())],
        "border" => {
            let mut out = Vec::new();
            for word in value.split_whitespace() {
                let part = match word {
                    w if w.starts_with(|c: char| c.is_ascii_digit()) => "width",
                    "solid" | "double" | "dashed" | "dotted" => "style",
                    _ => "color",
                };
                for side in ["top", "right", "bottom", "left"] {
                    out.push((format!("border-{side}-{part}"), word.to_string()));
                }
            }
            out
        }
        _ => vec![(name.into(), value.into())],
    }
}

/// A colour as `getComputedStyle()` gives it; other values unchanged.
fn computed(value: &str) -> String {
    let rgb = match value.to_ascii_lowercase().as_str() {
        "red" | "#ff0000" => [255, 0, 0],
        "green" => [0, 128, 0],
        "lime" | "#00ff00" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        v => match v.strip_prefix("rgb(") {
            Some(rest) => {
                let n: Vec<u32> = rest
                    .split(|c: char| !c.is_ascii_digit())
                    .filter_map(|w| w.parse().ok())
                    .collect();
                [n[0], n[1], n[2]]
            }
            None => return value.into(),
        },
    };
    format!("rgb({}, {}, {})", rgb[0], rgb[1], rgb[2])
}

const RED: &str = "rgb(255, 0, 0)";
const YELLOW: &str = "rgb(255, 255, 0)";
const GREEN: &str = "rgb(0, 128, 0)";
const LIME: &str = "rgb(0, 255, 0)";

/// The shadow host of the tree `n` is in.
fn host_of(t: &Tree, n: usize) -> Option<usize> {
    t.shadow_hosts.get(&t.root_of(n)).copied()
}

/// The parent in the flat tree.
fn flat_parent(t: &Tree, n: usize) -> Option<usize> {
    let parent = t.nodes[n].parent?;
    if let Some(&host) = t.shadow_hosts.get(&parent) {
        return Some(host);
    }
    if t.shadow_roots.contains_key(&parent) {
        return t.find_slot(n);
    }
    t.is_element(parent).then_some(parent)
}

/// The children in the flat tree.
fn flat_children(t: &Tree, n: usize) -> Vec<usize> {
    if let Some(&root) = t.shadow_roots.get(&n) {
        return t.nodes[root].children.clone();
    }
    if t.is_shadow_slot(n) && !t.slottables(n).is_empty() {
        return t.slottables(n);
    }
    t.nodes[n].children.clone()
}

fn text_of(t: &Tree, n: usize) -> String {
    t.nodes[n]
        .children
        .iter()
        .filter_map(|&c| match &t.nodes[c].kind {
            Kind::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

/// The style rules of each tree (by its host, `None` for the document).
type Sheets = Vec<(Option<usize>, Vec<StyleRule>)>;

fn sheets(t: &Tree) -> Sheets {
    let mut trees = vec![(None, 0)];
    trees.extend(t.shadow_roots.iter().map(|(&h, &r)| (Some(h), r)));
    trees
        .into_iter()
        .map(|(host, root)| {
            let css: Vec<String> = t
                .subtree(root)
                .into_iter()
                .filter(|&n| {
                    matches!(&t.nodes[n].kind, Kind::Element { local, .. } if local == "style")
                })
                .map(|n| text_of(t, n))
                .collect();
            (host, css.iter().flat_map(|c| style_rules(c)).collect())
        })
        .collect()
}

/// Whether one selector (`sel`, a list of one) applies to `n`, or to its
/// pseudo-element.
fn applies(
    t: &Tree,
    host: Option<usize>,
    sel: &SelectorList,
    nesting: &[SelectorList],
    n: usize,
    pseudo: Option<&str>,
) -> bool {
    let mut sel = sel.clone();
    let s = &mut sel.0[0];
    let subject = s.rest.last_mut().map_or(&mut s.first, |(_, u)| u);
    // The pseudo-element of an element, taken off.
    let mut last = None;
    if let Some(p) = subject.pseudos.last()
        && let PseudoElement::Keyword(k) = &p.element
    {
        assert!(p.classes.is_empty());
        last = Some(k.name());
        subject.pseudos.pop();
    }
    if last != pseudo {
        return false;
    }
    let in_other_tree = !subject.pseudos.is_empty();
    let nesting: Vec<&SelectorList> = nesting.iter().collect();
    let cx = MatchContext {
        nesting: &nesting,
        ..MatchContext::new()
    };
    let e = El::new(t, n);
    let session = match host {
        None => MatchSession::new(&cx),
        Some(h) => MatchSession::in_shadow_tree(&cx, El::new(t, h)),
    };
    if in_other_tree {
        session.matches_slotted_or_part(&sel, &nesting, &e)
    } else {
        (host_of(t, n) == host || host == Some(n)) && session.matches(&sel, &e)
    }
}

/// The computed value of `prop`, empty if it isn't set (and has no initial
/// value here).
fn style(t: &Tree, sheets: &Sheets, n: usize, pseudo: Option<&str>, prop: &str) -> String {
    let mut best = None;
    let mut add = |important: bool, depth: i32, attr: bool, spec, order: usize, value: String| {
        // The outer tree wins, or the inner one for important declarations.
        let depth = if important { depth } else { -depth };
        let key = (important, depth, attr, spec, order);
        if best.as_ref().is_none_or(|(k, _)| *k <= key) {
            best = Some((key, value));
        }
    };
    let depth = |mut host: Option<usize>| {
        let mut d = 0;
        while let Some(h) = host {
            d += 1;
            host = host_of(t, h);
        }
        d
    };
    for (host, rules) in sheets {
        for (order, r) in rules.iter().enumerate() {
            let values: Vec<_> = r
                .declarations
                .iter()
                .flat_map(|(name, value, important)| {
                    longhands(name, value)
                        .into_iter()
                        .map(|(n, v)| (n, v, *important))
                })
                .filter(|(name, _, _)| name == prop)
                .collect();
            if values.is_empty() {
                continue;
            }
            for s in &r.list.0 {
                let one = SelectorList(vec![s.clone()]);
                if applies(t, *host, &one, &r.nesting, n, pseudo) {
                    let spec = s.specificity(nesting_specificity(&r.nesting));
                    for (_, value, important) in &values {
                        add(*important, depth(*host), false, spec, order, value.clone());
                    }
                }
            }
        }
    }
    if let Some(attr) = t.attr(n, "", "style").filter(|_| pseudo.is_none()) {
        for r in style_rules(&format!("* {{ {attr} }}")) {
            for (name, value, important) in r.declarations {
                for (name, value) in longhands(&name, &value) {
                    if name == prop {
                        let d = depth(host_of(t, n));
                        add(important, d, true, Specificity::ZERO, 0, value);
                    }
                }
            }
        }
    }
    let is = |n: usize, name: &str| matches!(&t.nodes[n].kind, Kind::Element { local, .. } if local == name);
    let inherit = || match (pseudo, flat_parent(t, n)) {
        (Some(_), _) => Some(style(t, sheets, n, None, prop)),
        (None, Some(p)) if is(p, "details") && !is(n, "summary") => {
            Some(style(t, sheets, p, Some("details-content"), prop))
        }
        (None, Some(p)) => Some(style(t, sheets, p, None, prop)),
        (None, None) => None,
    };
    let inherited = prop == "color" || prop == "font-family" || prop.starts_with("--");
    let value = match best {
        Some((_, v)) if v == "inherit" => inherit(),
        Some((_, v)) => Some(computed(&v)),
        None if inherited => inherit(),
        None => None,
    };
    value.unwrap_or_else(|| match prop {
        "color" => "rgb(0, 0, 0)".into(),
        "background-color" => "rgba(0, 0, 0, 0)".into(),
        _ => String::new(),
    })
}

/// A value of the script interpreter.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    /// An element, a shadow root, a text node, or the document (0).
    Node(usize),
    /// A string or a number.
    Str(String),
    Bool(bool),
    Null,
    /// `getComputedStyle()`, live.
    Style(usize, Option<String>),
    /// The words of an attribute, such as `classList`.
    Words(usize, &'static str),
    /// An element's `style`.
    Inline(usize),
    List(Vec<Val>),
    /// What the interpreter doesn't follow.
    Unknown,
}

/// How a custom element fills its shadow root.
#[derive(Clone)]
enum Shadow {
    Html(String),
    /// The contents of the template with this ID.
    Template(String),
}

struct Page {
    t: Tree,
    vars: HashMap<String, Val>,
    custom: Vec<(String, Shadow)>,
    /// Asserts that were checked, those that failed, and those on values
    /// that the interpreter doesn't follow.
    checks: usize,
    failures: Vec<String>,
    unknown: Vec<String>,
}

fn punct(toks: &[Tok], i: usize, c: char) -> bool {
    toks.get(i) == Some(&Tok::Punct(c))
}

fn word(toks: &[Tok], i: usize) -> Option<&str> {
    match toks.get(i) {
        Some(Tok::Word(w)) => Some(w),
        _ => None,
    }
}

/// The index after the bracket that closes the one at `i`.
fn after_group(toks: &[Tok], mut i: usize) -> usize {
    let mut depth = 0;
    loop {
        match &toks[i] {
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => depth -= 1,
            _ => {}
        }
        i += 1;
        if depth == 0 {
            return i;
        }
    }
}

/// Whether an `=` that assigns is at `i` (not `==` or `=>`).
fn assigns(toks: &[Tok], i: usize) -> bool {
    punct(toks, i, '=') && !punct(toks, i + 1, '=') && !punct(toks, i + 1, '>')
}

impl Page {
    fn new(src: &str) -> Page {
        let doc = parse_document(src, ParseOptions::default()).document;
        let mut page = Page {
            t: Tree::from_dom(&doc),
            vars: HashMap::new(),
            custom: Vec::new(),
            checks: 0,
            failures: Vec::new(),
            unknown: Vec::new(),
        };
        for n in page.t.subtree(0) {
            if matches!(&page.t.nodes[n].kind, Kind::Element { local, .. } if local == "script") {
                let script = text_of(&page.t, n);
                page.run(&lex(&script));
            }
        }
        page
    }

    fn set_inner_html(&mut self, to: usize, html: &str) {
        for c in self.t.nodes[to].children.clone() {
            self.t.remove(c);
        }
        let doc = parse_document(
            &format!("<!doctype html><body>{html}"),
            ParseOptions::default(),
        )
        .document;
        let find = |parent, name: &str| {
            doc.children(parent)
                .find(|&c| {
                    doc.element(c)
                        .is_some_and(|e| doc.name_text(e.local).to_string_lossy() == name)
                })
                .unwrap()
        };
        let body = find(find(Document::ROOT, "html"), "body");
        self.t.copy_children(&doc, body, to);
        self.upgrade();
    }

    /// Gives the custom elements that lack it their shadow root.
    fn upgrade(&mut self) {
        let trees: Vec<usize> = std::iter::once(0)
            .chain(self.t.shadow_roots.values().copied())
            .collect();
        let nodes: Vec<usize> = trees.into_iter().flat_map(|r| self.t.subtree(r)).collect();
        for n in nodes {
            let Kind::Element { local, .. } = &self.t.nodes[n].kind else {
                continue;
            };
            let Some((_, shadow)) = self.custom.iter().find(|(name, _)| name == local) else {
                continue;
            };
            if self.t.shadow_roots.contains_key(&n) {
                continue;
            }
            let shadow = shadow.clone();
            let root = self.t.attach_shadow(n);
            match shadow {
                Shadow::Html(html) => self.set_inner_html(root, &html),
                Shadow::Template(id) => {
                    let template = self.t.by_id(0, &id).expect("the template");
                    let contents = self.t.templates[&template];
                    for c in self.t.nodes[contents].children.clone() {
                        let copy = self.t.clone_subtree(c);
                        self.t.append(root, copy);
                    }
                    self.upgrade();
                }
            }
        }
    }

    fn run(&mut self, toks: &[Tok]) {
        let mut i = 0;
        while i < toks.len() {
            match word(toks, i) {
                Some("for" | "while" | "if" | "setTimeout" | "requestAnimationFrame") => {
                    self.unknown.push(format!("{:?}", toks[i]));
                    i += 1;
                }
                // What it holds runs after the test.
                Some("add_cleanup") => i = after_group(toks, i + 1),
                // Nothing throws.
                Some("catch") => i = after_group(toks, after_group(toks, i + 1)),
                Some("function") => {
                    while !punct(toks, i, '(') {
                        i += 1;
                    }
                    i = after_group(toks, i);
                }
                Some("installCustomElement") if punct(toks, i + 1, '(') => {
                    i += 1;
                    let args = self.args(toks, &mut i);
                    let [Val::Str(name), Val::Str(template)] = &args[..] else {
                        panic!("{args:?}")
                    };
                    self.custom
                        .push((name.clone(), Shadow::Template(template.clone())));
                    self.upgrade();
                }
                // define(name, class { ... attachShadow(...).innerHTML = "..." })
                Some("customElements") => {
                    let end = after_group(toks, i + 3);
                    let Tok::Str(name) = &toks[i + 4] else {
                        panic!("{:?}", toks[i + 4])
                    };
                    let html = (i..end)
                        .find(|&k| word(toks, k) == Some("innerHTML") && assigns(toks, k + 1))
                        .and_then(|k| match &toks[k + 2] {
                            Tok::Str(s) => Some(s.clone()),
                            _ => None,
                        });
                    match html {
                        Some(html) => self.custom.push((name.clone(), Shadow::Html(html))),
                        None => self.unknown.push(format!("define {name}")),
                    }
                    self.upgrade();
                    i = end;
                }
                Some(
                    name @ ("assert_equals" | "assert_not_equals" | "assert_true" | "assert_false"),
                ) => {
                    let name = name.to_string();
                    i += 1;
                    let args = self.args(toks, &mut i);
                    self.assert(&name, &args);
                }
                Some(name) if assigns(toks, i + 1) => {
                    let name = name.to_string();
                    i += 2;
                    let value = self.expr(toks, &mut i).unwrap_or(Val::Unknown);
                    self.vars.insert(name, value);
                }
                _ => {
                    if self.expr(toks, &mut i).is_none() {
                        i += 1;
                    }
                }
            }
        }
    }

    fn assert(&mut self, name: &str, args: &[Val]) {
        let known = |v: &Val| !matches!(v, Val::Unknown);
        let two = name.ends_with("equals");
        if !known(&args[0]) || (two && !known(&args[1])) {
            self.unknown.push(format!("{name} {args:?}"));
            return;
        }
        self.checks += 1;
        let ok = match name {
            "assert_equals" => args[0] == args[1],
            "assert_not_equals" => args[0] != args[1],
            "assert_true" => args[0] == Val::Bool(true),
            _ => args[0] == Val::Bool(false),
        };
        if !ok {
            self.failures.push(format!("{name} {args:?}"));
        }
    }

    /// The arguments between the parentheses, the first of which is at
    /// `*i`.
    fn args(&mut self, toks: &[Tok], i: &mut usize) -> Vec<Val> {
        let end = after_group(toks, *i);
        *i += 1;
        let mut out = Vec::new();
        while *i < end - 1 {
            let value = self.expr(toks, i).unwrap_or(Val::Unknown);
            let read_all = punct(toks, *i, ',') || *i == end - 1;
            out.push(if read_all { value } else { Val::Unknown });
            while *i < end - 1 && !punct(toks, *i, ',') {
                *i = match &toks[*i] {
                    Tok::Punct('(' | '[' | '{') => after_group(toks, *i),
                    _ => *i + 1,
                };
            }
            if *i < end - 1 {
                *i += 1;
            }
        }
        *i = end;
        out
    }

    /// An expression, with string concatenation. `None` (and `*i`
    /// unchanged) if it doesn't start one that is known.
    fn expr(&mut self, toks: &[Tok], i: &mut usize) -> Option<Val> {
        let mut value = self.postfix(toks, i)?;
        while punct(toks, *i, '+') {
            *i += 1;
            let more = self.postfix(toks, i);
            value = match (value, more) {
                (Val::Str(a), Some(Val::Str(b))) => Val::Str(a + &b),
                _ => Val::Unknown,
            };
        }
        Some(value)
    }

    fn postfix(&mut self, toks: &[Tok], i: &mut usize) -> Option<Val> {
        if word(toks, *i) == Some("window") && punct(toks, *i + 1, '.') {
            *i += 2;
        }
        let mut value = match toks.get(*i)? {
            Tok::Str(s) => {
                *i += 1;
                Val::Str(s.clone())
            }
            Tok::Punct('[') => {
                let list = self.args(toks, i);
                Val::List(list)
            }
            Tok::Punct(_) => return None,
            Tok::Word(w) => {
                let call = punct(toks, *i + 1, '(');
                match w.as_str() {
                    "true" => Val::Bool(true),
                    "false" => Val::Bool(false),
                    "null" => Val::Null,
                    "document" => Val::Node(0),
                    "getComputedStyle" if call => {
                        *i += 1;
                        let args = self.args(toks, i);
                        *i -= 1;
                        match &args[..] {
                            [Val::Node(n)] => Val::Style(*n, None),
                            [Val::Node(n), Val::Str(p)] => {
                                Val::Style(*n, Some(p.trim_start_matches(':').into()))
                            }
                            _ => Val::Unknown,
                        }
                    }
                    "getElementByShadowIds" if call => {
                        *i += 1;
                        let args = self.args(toks, i);
                        *i -= 1;
                        let Val::List(ids) = &args[1] else {
                            panic!("{args:?}")
                        };
                        let mut at = 0;
                        for (k, id) in ids.iter().enumerate() {
                            let Val::Str(id) = id else { panic!("{id:?}") };
                            if k > 0 {
                                at = self.t.shadow_roots[&at];
                            }
                            at = self.t.by_id(at, id).unwrap_or_else(|| panic!("no {id}"));
                        }
                        Val::Node(at)
                    }
                    _ if call => return None,
                    n if n.bytes().all(|b| b.is_ascii_digit()) => Val::Str(n.into()),
                    n => match self.vars.get(n) {
                        Some(v) => v.clone(),
                        // An element's ID names it.
                        None => Val::Node(self.t.by_id(0, n)?),
                    },
                }
                .also(|| *i += 1)
            }
        };
        loop {
            if punct(toks, *i, '[') {
                let index = self.args(toks, i);
                value = match (value, &index[..]) {
                    (Val::List(l), [Val::Str(k)]) => l
                        .get(k.parse::<usize>().unwrap())
                        .cloned()
                        .unwrap_or(Val::Null),
                    _ => Val::Unknown,
                };
                continue;
            }
            let Some(name) = word(toks, *i + 1).filter(|_| punct(toks, *i, '.')) else {
                return Some(value);
            };
            let name = name.to_string();
            *i += 2;
            value = if punct(toks, *i, '(') {
                let args = self.args(toks, i);
                self.call(&value, &name, &args)
            } else if assigns(toks, *i) {
                *i += 1;
                let to = self.expr(toks, i).unwrap_or(Val::Unknown);
                self.set(&value, &name, &to);
                to
            } else {
                self.get(&value, &name)
            };
        }
    }

    fn set(&mut self, on: &Val, name: &str, to: &Val) {
        if let (Val::Inline(n), Val::Str(to)) = (on, to) {
            let old = self.t.attr(*n, "", "style").unwrap_or("");
            let new = format!("{old}; {name}: {to}");
            self.t.set_attribute(*n, "", "style", &new);
            return;
        }
        let (Val::Node(n), Val::Str(to)) = (on, to) else {
            self.unknown.push(format!("{on:?}.{name} = {to:?}"));
            return;
        };
        match name {
            "innerHTML" => self.set_inner_html(*n, to),
            "textContent" if to.is_empty() => self.set_inner_html(*n, ""),
            "className" => self.t.set_attribute(*n, "", "class", to),
            "id" | "slot" | "name" | "part" => self.t.set_attribute(*n, "", name, to),
            _ => self.unknown.push(format!("{on:?}.{name} = {to:?}")),
        }
    }

    fn get(&mut self, on: &Val, name: &str) -> Val {
        let t = &self.t;
        let node = |n: Option<usize>| n.map_or(Val::Null, Val::Node);
        match on {
            Val::Node(n) => match name {
                "shadowRoot" => node(t.shadow_roots.get(n).copied()),
                "host" => node(t.shadow_hosts.get(n).copied()),
                "firstChild" => node(t.nodes[*n].children.first().copied()),
                "firstElementChild" => node(t.first_element_child(*n)),
                "content" => node(t.templates.get(n).copied()),
                "body" => self
                    .query(*n, "body")
                    .into_iter()
                    .next()
                    .unwrap_or(Val::Null),
                "classList" => Val::Words(*n, "class"),
                "part" => Val::Words(*n, "part"),
                "style" => Val::Inline(*n),
                "parentNode" => node(t.nodes[*n].parent),
                // A getter that two of the tests define.
                "inner" => {
                    let root = t.shadow_roots[n];
                    self.query(root, "[part]").remove(0)
                }
                _ => Val::Unknown,
            },
            Val::Style(n, pseudo) => {
                let mut prop = String::new();
                for c in name.chars() {
                    if c.is_ascii_uppercase() {
                        prop.push('-');
                    }
                    prop.push(c.to_ascii_lowercase());
                }
                Val::Str(style(t, &sheets(t), *n, pseudo.as_deref(), &prop))
            }
            Val::Inline(n) if name == "length" => {
                let style = t.attr(*n, "", "style").unwrap_or("");
                Val::Str(style.matches(':').count().to_string())
            }
            Val::List(l) if name == "length" => Val::Str(l.len().to_string()),
            _ => Val::Unknown,
        }
    }

    /// The nodes that `querySelectorAll()` on `n` gives.
    fn query(&self, n: usize, selector: &str) -> Vec<Val> {
        let t = &self.t;
        let list = parse_selector(selector, &Namespaces::new()).unwrap();
        let cx = MatchContext {
            scope: if t.is_element(n) {
                Scope::Element(El::new(t, n))
            } else {
                Scope::Root {
                    first_child: t.first_element_child(n).map(|c| El::new(t, c)),
                }
            },
            ..MatchContext::new()
        };
        let session = match host_of(t, n) {
            None => MatchSession::new(&cx),
            Some(h) => MatchSession::in_shadow_tree(&cx, El::new(t, h)),
        };
        session
            .query_all(&list)
            .into_iter()
            .map(|e| Val::Node(e.i))
            .collect()
    }

    fn call(&mut self, on: &Val, name: &str, args: &[Val]) -> Val {
        match (on, name, args) {
            (Val::Node(n), "attachShadow", _) => Val::Node(self.t.attach_shadow(*n)),
            (Val::Node(n), "querySelector", [Val::Str(s)]) => {
                self.query(*n, s).into_iter().next().unwrap_or(Val::Null)
            }
            (Val::Node(n), "querySelectorAll" | "getElementsByTagName", [Val::Str(s)]) => {
                Val::List(self.query(*n, s))
            }
            (Val::Node(n), "getElementById", [Val::Str(id)]) => {
                self.t.by_id(*n, id).map_or(Val::Null, Val::Node)
            }
            (Val::Node(n), "matches", [Val::Str(s)]) => {
                let t = &self.t;
                let list = parse_selector(s, &Namespaces::new()).unwrap();
                let e = El::new(t, *n);
                let cx = MatchContext {
                    scope: Scope::Element(e),
                    ..MatchContext::new()
                };
                Val::Bool(match host_of(t, *n) {
                    None => MatchSession::new(&cx).matches(&list, &e),
                    Some(h) => MatchSession::in_shadow_tree(&cx, El::new(t, h)).matches(&list, &e),
                })
            }
            (Val::Node(0), "createElement", [Val::Str(name)]) => {
                Val::Node(self.t.element(HTML, name, &[]))
            }
            (Val::Node(0), "createTextNode", [Val::Str(s)]) => {
                Val::Node(self.t.create(Kind::Text(s.clone())))
            }
            (Val::Node(n), "cloneNode", _) => Val::Node(self.t.clone_subtree(*n)),
            (Val::Node(n), "remove", []) => {
                self.t.remove(*n);
                Val::Null
            }
            (Val::Node(n), "removeChild", [Val::Node(c)]) => {
                assert_eq!(self.t.nodes[*c].parent, Some(*n));
                self.t.remove(*c);
                Val::Node(*c)
            }
            (Val::Node(n), "insertBefore" | "replaceChild", [Val::Node(a), Val::Node(b)]) => {
                self.t.remove(*a);
                let at = self.t.nodes[*b].index;
                let after = self.t.nodes[*n].children[at..].to_vec();
                for &c in &after {
                    self.t.remove(c);
                }
                self.t.append(*n, *a);
                for c in after {
                    if name == "insertBefore" || c != *b {
                        self.t.append(*n, c);
                    }
                }
                Val::Node(*a)
            }
            (Val::Node(_), "getBoundingClientRect", []) => Val::Unknown,
            (Val::Node(n), "append" | "appendChild" | "replaceChildren", _) => {
                if name == "replaceChildren" {
                    for c in self.t.nodes[*n].children.clone() {
                        self.t.remove(c);
                    }
                }
                for a in args {
                    let Val::Node(c) = a else {
                        self.unknown.push(format!("{name} {a:?}"));
                        continue;
                    };
                    let nodes = match self.t.nodes[*c].kind {
                        Kind::Fragment => self.t.nodes[*c].children.clone(),
                        _ => vec![*c],
                    };
                    for c in nodes {
                        self.t.remove(c);
                        self.t.append(*n, c);
                    }
                }
                self.upgrade();
                args.first().cloned().unwrap_or(Val::Null)
            }
            (Val::Node(n), "setAttribute", [Val::Str(k), Val::Str(v)]) => {
                self.t.set_attribute(*n, "", k, v);
                Val::Null
            }
            (Val::Node(n), "removeAttribute", [Val::Str(k)]) => {
                if let Kind::Element { attrs, .. } = &mut self.t.nodes[*n].kind {
                    attrs.retain(|a| a.local != *k);
                }
                Val::Null
            }
            (Val::Words(n, attr), "add" | "remove", [Val::Str(class)]) => {
                let old = self.t.attr(*n, "", attr).unwrap_or("").to_string();
                let mut words: Vec<&str> = old.split_whitespace().filter(|w| w != class).collect();
                if name == "add" {
                    words.push(class);
                }
                self.t.set_attribute(*n, "", attr, &words.join(" "));
                Val::Null
            }
            (Val::Style(..), "getPropertyValue", [Val::Str(p)]) => {
                let p = p.clone();
                self.get(on, &p)
            }
            (Val::Str(s), "trim", []) => Val::Str(s.trim().into()),
            (_, "attachInternals" | "define", _) => Val::Unknown,
            _ => {
                self.unknown.push(format!("{on:?}.{name}({args:?})"));
                Val::Unknown
            }
        }
    }

    /// What a reference test shows: its red boxes and text, by element, and
    /// how many are green.
    fn shown(&self) -> (BTreeSet<String>, usize) {
        let t = &self.t;
        let sheets = sheets(t);
        let (mut red, mut green) = (BTreeSet::new(), 0);
        let mut stack = vec![t.first_element_child(0).unwrap()];
        while let Some(n) = stack.pop() {
            let Kind::Element { local, attrs, .. } = &t.nodes[n].kind else {
                continue;
            };
            if matches!(local.as_str(), "head" | "style" | "script" | "template") {
                continue;
            }
            let get = |pseudo, prop| style(t, &sheets, n, pseudo, prop);
            let display = get(None, "display");
            if display == "none" {
                continue;
            }
            let children = flat_children(t, n);
            let mut see = |what: &str, value: String| match value.as_str() {
                RED | YELLOW => {
                    let named = attrs.iter().find(|a| a.local == "id" || a.local == "class");
                    let name = named.map_or(local.clone(), |a| format!("{local}.{}", a.value));
                    red.insert(format!("{what} of {name}"));
                }
                GREEN | LIME => green += 1,
                _ => {}
            };
            // A slot has no box unless it is given one.
            if local != "slot" || !display.is_empty() {
                see("background", get(None, "background-color"));
                see("border", get(None, "border-top-color"));
            }
            if children
                .iter()
                .any(|&c| matches!(&t.nodes[c].kind, Kind::Text(s) if !s.trim().is_empty()))
            {
                see("text", get(None, "color"));
            }
            for pseudo in ["before", "after"] {
                let content = get(Some(pseudo), "content");
                if !matches!(content.as_str(), "" | "none") {
                    see(pseudo, get(Some(pseudo), "background-color"));
                    see(pseudo, get(Some(pseudo), "color"));
                }
            }
            match local.as_str() {
                "input" | "textarea" => see("placeholder", get(Some("placeholder"), "color")),
                "details" => see("content", get(Some("details-content"), "color")),
                _ => {}
            }
            if local == "input" {
                see("button", get(Some("file-selector-button"), "color"));
            }
            stack.extend(children);
        }
        (red, green)
    }
}

trait Also: Sized {
    fn also(self, f: impl FnOnce()) -> Self {
        f();
        self
    }
}
impl Also for Val {}

fn build_dir(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../build")
            .join(default)
    })
}

/// The test files, by path from `css/`.
fn files() -> BTreeMap<String, String> {
    let selectors = build_dir("WPT_SELECTORS", "wpt-selectors").join("css");
    let css = build_dir("WPT_CSS", "wpt-css").join("css");
    let mut out = BTreeMap::new();
    for (root, dir, prefix) in [
        (&selectors, "css-shadow", ""),
        (&selectors, "css-shadow/part", ""),
        (&selectors, "selectors", "featureless-"),
        (&css, "css-nesting", "host-nesting-"),
    ] {
        let entries = std::fs::read_dir(root.join(dir))
            .expect("the WPT suites (run browser/scripts/fetch-test-suites.sh)");
        for entry in entries {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            if name.starts_with(prefix)
                && name.ends_with(".html")
                && !name.ends_with("-ref.html")
                && !name.ends_with("-crash.html")
            {
                out.insert(
                    format!("{dir}/{name}"),
                    std::fs::read_to_string(&path).unwrap(),
                );
            }
        }
    }
    out
}

fn manifest() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/wpt-shadow.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The table-driven tests: selectors against a host with class `host`.
const TABLES: [&str; 2] = [
    "selectors/featureless-006.html",
    "selectors/featureless-007.html",
];

#[test]
fn shadow_tests() {
    let manifest = manifest();
    let mut skipped = BTreeSet::new();
    for group in manifest["skipped"].as_array().unwrap() {
        for f in group["files"].as_array().unwrap() {
            assert!(skipped.insert(f.as_str().unwrap().to_string()), "{f} twice");
        }
    }
    let covered = manifest["covered"].as_object().unwrap();
    let mut covered_used = 0;
    let mut problems = Vec::new();
    let (mut run, mut checks) = (0, 0);
    for (name, src) in files() {
        if skipped.remove(&name) || TABLES.contains(&&*name) {
            continue;
        }
        // What the interpreter or the cascade can't read panics.
        let read = std::panic::catch_unwind(|| {
            let page = Page::new(&src);
            let shown = (page.checks == 0).then(|| page.shown());
            (page, shown)
        });
        let Ok((page, shown)) = read else {
            problems.push(format!("{name}: can't be read"));
            continue;
        };
        run += 1;
        let mut wrong = page.failures.clone();
        if !page.unknown.is_empty() {
            wrong.push(format!("not followed: {:?}", page.unknown));
        }
        checks += page.checks;
        if let Some((red, green)) = shown {
            let expected: BTreeSet<String> = covered
                .get(&name)
                .map(|v| {
                    covered_used += 1;
                    let list = v.as_array().unwrap();
                    list.iter().map(|s| s.as_str().unwrap().into()).collect()
                })
                .unwrap_or_default();
            if red != expected || green == 0 {
                wrong.push(format!("red: {red:?}, {green} green"));
            }
            checks += 1;
        }
        if !wrong.is_empty() {
            problems.push(format!("{name}: {}", wrong.join("\n    ")));
        }
    }
    println!("{run} files, {checks} checks");
    assert!(
        problems.is_empty(),
        "{} files:\n{}",
        problems.len(),
        problems.join("\n")
    );
    assert!(skipped.is_empty(), "skipped, but not there: {skipped:?}");
    assert_eq!(covered_used, covered.len(), "stale entries in \"covered\"");
}

/// Whether a style sheet with one rule for `selector` in the shadow tree of
/// a host with class `host` applies to the host, or its pseudo-element.
fn host_matches(prelude: &str, selector: &str, pseudo: Option<&str>) -> bool {
    let page = Page::new(&format!(
        "<div id=h class=host><template shadowrootmode=open><style>{prelude} {selector} \
         {{ --matched: yes }}</style><div class=inner></div></template></div>"
    ));
    let host = page.t.by_id(0, "h").unwrap();
    style(&page.t, &sheets(&page.t), host, pseudo, "--matched") == "yes"
}

#[test]
fn featureless_tables() {
    let files = files();
    let manifest = manifest();
    let mut errata: BTreeSet<&str> = manifest["errata"]["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    let mut problems = Vec::new();
    let mut cases = 0;
    let mut check = |name: String, got: bool, expected: bool| {
        cases += 1;
        if (got == expected) == errata.remove(&*name) {
            problems.push(name);
        }
    };
    // featureless-006: one call a line.
    for line in files[TABLES[0]].lines() {
        let pseudo = match line.trim().split_once('(') {
            Some(("test_host", _)) => None,
            Some(("test_host_before", _)) => Some("before"),
            _ => continue,
        };
        if let [
            _,
            Tok::Punct('('),
            Tok::Str(sel),
            Tok::Punct(','),
            Tok::Word(expected),
            ..,
        ] = &lex(line)[..]
        {
            let got = host_matches("", sel, pseudo);
            check(format!("{sel} ({pseudo:?})"), got, expected == "true");
        }
    }
    // featureless-007: its loops, written out.
    let src = &files[TABLES[1]];
    let mut namespaces = Vec::new();
    for name in ["NONE", "FOREIGN", "HOSTS_OWN", "PREFIXED"] {
        let line = src
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("const {name} = ")))
            .unwrap();
        let toks = lex(line);
        let Tok::Str(prelude) = &toks[3] else {
            panic!("{toks:?}")
        };
        namespaces.push((name, prelude.clone()));
    }
    for (name, prelude) in &namespaces {
        let mut cases = vec![(":host", true), (":host:host", true)];
        for sel in [":is(:host)", ":where(:host)", ":not(:not(:host))"] {
            assert!(src.contains(&format!("\"{sel}\"")));
            cases.push((sel, matches!(*name, "NONE" | "PREFIXED")));
        }
        cases.push((":host(.host)", *name != "FOREIGN"));
        for (sel, expected) in cases {
            let got = host_matches(prelude, sel, None);
            check(format!("{name} {sel}"), got, expected);
        }
    }
    // 42 calls in featureless-006, and 4 namespaces with 6 selectors.
    assert_eq!(cases, 42 + 24);
    assert!(problems.is_empty(), "{problems:#?}");
    assert!(errata.is_empty(), "stale errata: {errata:?}");
}

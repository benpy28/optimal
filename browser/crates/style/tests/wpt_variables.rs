//! The web-platform-tests of css/css-variables (WPT commit 6852422, fetched
//! into `browser/build/wpt-css` by `scripts/fetch-test-suites.sh`;
//! `WPT_CSS` overrides the path).
//!
//! There is no script engine, so the harness reads what the pages' scripts
//! do and does the same: the page's `<style>` elements are its author
//! sheets and its markup is the tree.
//!
//! - Reftests whose reference is green text: every innermost element of the
//!   page must compute to green. `@supports` isn't built, so for the pages
//!   that test it, its condition is evaluated here, each declaration in it
//!   supported if a style attribute takes it.
//! - Pages with a table of cases: the table is read and each case run.
//! - Pages of single asserts: [`ASSERTS`] lists them, and the harness
//!   checks that the page asserts what the list says.
//!
//! The pages' `test_valid_value` and `test_computed_value` calls run in
//! `tests/wpt_values.rs` and `tests/wpt_computed.rs`. The pages not run at
//! all are in [`NOT_RUN`], with the reason; every page must be accounted
//! for. Cases this engine fails on purpose are listed in
//! `conformance/wpt-variables-expected.json` with the reason; the harness
//! fails when a listed case passes.

mod common;

use common::computed::compute;
use common::js::{js_string, scripts, strip_comments};
use common::page::{Page, page, select};
use optimal_css::{BlockKind, ComponentValue, Kind, Parsed, Token, parse_component_values};
use optimal_style::{Origin, StyleAttribute};
use optimal_wtf8::Wtf8;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const GREEN: &str = "rgb(0, 128, 0)";

fn dir() -> PathBuf {
    std::env::var_os("WPT_CSS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/wpt-css"))
        .join("css/css-variables")
}

fn load(file: &str) -> String {
    let p = dir().join(file);
    std::fs::read_to_string(&p).unwrap_or_else(|e| {
        panic!(
            "{}: {e} (run browser/scripts/fetch-test-suites.sh)",
            p.display()
        )
    })
}

/// Why a page isn't run.
const NOT_RUN: &[(&str, &[&str])] = &[
    (
        "crash test, with nothing to compare (`tests/substitution_scaling.rs` runs the like)",
        &[
            "long-variable-reference-crash.html",
            "missing-closing-nested-fallback-crash.html",
            "url-syntax-crash.html",
            "variable-exponential-blowup.html",
            "whitespace-in-fallback-crash.html",
        ],
    ),
    (
        "animations and transitions",
        &[
            "transition-with-attribute-taint.html",
            "variable-animation-from-to.html",
            "variable-animation-guaranteed-invalid.html",
            "variable-animation-over-transition.html",
            "variable-animation-substitute-into-keyframe-shorthand.html",
            "variable-animation-substitute-into-keyframe-transform.html",
            "variable-animation-substitute-into-keyframe.html",
            "variable-animation-substitute-within-keyframe-fallback.html",
            "variable-animation-substitute-within-keyframe-multiple.html",
            "variable-animation-substitute-within-keyframe.html",
            "variable-animation-to-only.html",
            "variable-animation-visited-link.html",
            "variable-transitions-transition-property-all-before-value.html",
            "variable-transitions-value-before-transition-property-all.html",
            "variables-animation-math-functions.html",
        ],
    ),
    (
        "CSSOM: serialization of specified values, or changes by script",
        &[
            "css-variable-change-style-001.html",
            "css-variable-change-style-002.html",
            "empty-custom-property-serialization.html",
            "url-token-serialization.html",
            "variable-created-document.html",
            "variable-created-element.html",
            "variable-cssText.html",
            "variable-definition-border-shorthand-serialize.html",
            "variable-invalidation.html",
            "variable-reference-cssom.html",
            "variable-reference-refresh.html",
            "variable-reference-shorthands-cssom.html",
            "variable-reference-shorthands.html",
            "variable-reference-variable.html",
            "vars-border-shorthand-serialize.html",
        ],
    ),
    (
        "pseudo-element styles",
        &[
            "variable-first-letter.html",
            "variable-first-line.html",
            "variable-generated-content-dynamic-001.html",
            "variable-pseudo-element.html",
            "variable-reference-12.html",
            "variable-reference-without-whitespace.html",
        ],
    ),
    (
        "external style sheets",
        &[
            "variable-external-declaration-01.html",
            "variable-external-font-face-01.html",
            "variable-external-reference-01.html",
            "variable-external-supports-01.html",
        ],
    ),
    (
        "a picture, or several longhands of a shorthand, against a reference page",
        &[
            "variable-reference-37.html",
            "variable-reference-38.html",
            "variable-reference-40.html",
            "vars-background-shorthand-001.html",
            "vars-font-shorthand-001.html",
        ],
    ),
    (
        "`@font-face`",
        &["variable-font-face-01.html", "variable-font-face-02.html"],
    ),
    (
        "a property not in the table (filter, perspective-origin, transition)",
        &[
            "variable-reference-perspective-origin.html",
            "variable-substitution-filters.html",
        ],
    ),
    (
        "attr() and its taint",
        &["variable-reference-name-substitution-attr-taint.html"],
    ),
    (
        "SVG presentation attributes",
        &["variable-presentation-attribute.html"],
    ),
    ("`light-dark()`", &["registered-property-light-dark.html"]),
    (
        ":visited, which never matches",
        &["variable-reference-visited.html"],
    ),
    (
        "calls run by tests/wpt_values.rs and tests/wpt_computed.rs",
        &["var-fallback-braces.html", "var-parsing.html"],
    ),
];

/// A selector, a property and its computed value.
type Assert = (&'static str, &'static str, &'static str);

/// Asserts of single values: (page, selector, property, value).
const ASSERTS: &[(&str, &[Assert])] = &[
    (
        "css-vars-custom-property-case-sensitive-001.html",
        &[("body > div", "background-color", GREEN)],
    ),
    (
        "css-vars-custom-property-inheritance.html",
        &[("body > div", "background-color", GREEN)],
    ),
    (
        "custom-properties-inherit.html",
        &[
            ("#one", "--font-size", "10px"),
            ("#two", "--font-size", "20px"),
            ("#three", "--font-size", "30px"),
            ("#four", "--font-size", "20px"),
            ("#five", "--font-size", "50px"),
            ("#six", "--font-size", "60px"),
        ],
    ),
    (
        "missing-closing-nested-fallback.html",
        &[(
            "div",
            "box-shadow",
            "rgb(245, 245, 245) 10px 10px 10px 10px, rgb(1, 255, 148) 0px 0px 4px 2px",
        )],
    ),
    (
        "revert-in-fallback.html",
        &[
            (".revert", "--x", ""),
            (".revert", "margin-left", "8px"),
            (".revert", "display", "block"),
        ],
    ),
    (
        "revert-layer-in-fallback.html",
        &[
            ("#child", "--x", "PASS"),
            ("#child", "margin-left", "1px"),
            ("#child", "padding-left", "1px"),
        ],
    ),
    (
        "revert-rule-in-fallback.html",
        &[
            ("#child", "--x", "PASS"),
            ("#child", "margin-left", "1px"),
            ("#child", "padding-left", "1px"),
        ],
    ),
    ("revert-rule-to-var.html", &[("#target", "color", GREEN)]),
    (
        "var-ident-function.html",
        &[
            ("#target", "--var-with-ident-fn", "PASS"),
            ("#target", "--unparsed", "x"),
            ("#target", "--nodash", ""),
            ("#target", "--nodash-fallback", "PASS"),
            ("#target", "--nodash-fallback-inherit", "PASS"),
        ],
    ),
    (
        "variable-css-wide-keywords-after-substitution.html",
        &[
            // Each must be what the keyword alone gives.
            (".initial", "--x", ""),
            (".inherit", "--x", ""),
            (".unset", "--x", ""),
            (".revert", "--x", ""),
            ("#parent > .revert-layer", "--x", "layer-a-value"),
            (".use-as-sibling", "background-color", GREEN),
        ],
    ),
    (
        "variable-css-wide-keywords.html",
        &[(".test", "background-color", "rgb(144, 238, 144)")],
    ),
    (
        "variable-recalc-with-initial.html",
        &[("#target", "color", GREEN)],
    ),
    (
        "variable-reference-36.html",
        &[("p", "background-color", GREEN)],
    ),
    (
        "variable-resolution-during-prioritary-properties.html",
        &[
            ("#a", "font-family", "monospace"),
            ("#b", "font-family", "monospace"),
            ("#c", "font-family", "monospace"),
            ("#d", "font-family", "monospace"),
            ("#w", "font-weight", "700"),
        ],
    ),
    (
        "variable-substitution-replaced-size.html",
        &[
            (".testcases > *", "width", "30px"),
            (".testcases > *", "height", "30px"),
        ],
    ),
    (
        "variables-substitute-guaranteed-invalid.html",
        &[
            ("#target1", "--var1", ""),
            ("#target1", "--var2", ""),
            ("#target1", "--var3", ""),
            ("#target1", "--var4", ""),
        ],
    ),
    (
        "variable-declaration-15.html",
        &[("p", "font-family", "Ahem, sans-serif")],
    ),
    (
        "variable-declaration-16.html",
        &[("p", "font-family", "Ahem, sans-serif")],
    ),
    (
        "variable-declaration-17.html",
        &[("p", "font-family", "SomeUnknownFont, Ahem")],
    ),
    (
        "variable-declaration-18.html",
        &[("p", "font-family", "Ahem, sans-serif")],
    ),
    // The border has the initial color, not transparent.
    (
        "wide-keyword-fallback-001.html",
        &[("#inner", "color", "rgb(0, 0, 0)")],
    ),
    (
        "wide-keyword-fallback-002.html",
        &[(".inner", "color", GREEN)],
    ),
];

/// The user agent sheet `revert-in-fallback.html` reverts to: what the HTML
/// standard's rendering section gives `body`.
const UA: &str = "body, div, p { display: block } body { margin: 8px; margin-left: 8px }";

/// A JavaScript literal.
#[derive(Clone, Debug, PartialEq)]
enum Js {
    String(String),
    Array(Vec<Js>),
    Object(Vec<(String, Js)>),
}

impl Js {
    fn str(&self) -> &str {
        match self {
            Js::String(s) => s,
            v => panic!("not a string: {v:?}"),
        }
    }
    fn array(&self) -> &[Js] {
        match self {
            Js::Array(a) => a,
            v => panic!("not an array: {v:?}"),
        }
    }
    fn get(&self, key: &str) -> &Js {
        let Js::Object(o) = self else {
            panic!("not an object: {self:?}")
        };
        let v = o.iter().find(|(k, _)| k == key);
        &v.unwrap_or_else(|| panic!("no {key}: {self:?}")).1
    }
    fn field(&self, key: &str) -> &str {
        self.get(key).str()
    }
}

/// Reads a literal at the start of `s`: strings, arrays and objects.
fn literal(s: &str) -> (Js, &str) {
    let s = s.trim_start();
    let list = |mut s: &str, close: char, item: &mut dyn FnMut(&str) -> usize| -> usize {
        let len = s.len();
        loop {
            s = s.trim_start();
            if let Some(rest) = s.strip_prefix(close) {
                return len - rest.len();
            }
            s = &s[item(s)..];
            s = s.trim_start();
            s = s.strip_prefix(',').unwrap_or(s);
        }
    };
    if let Some(inner) = s.strip_prefix('[') {
        let mut out = Vec::new();
        let used = list(inner, ']', &mut |s| {
            let (v, rest) = literal(s);
            out.push(v);
            s.len() - rest.len()
        });
        return (Js::Array(out), &inner[used..]);
    }
    if let Some(inner) = s.strip_prefix('{') {
        let mut out = Vec::new();
        let used = list(inner, '}', &mut |s| {
            let (key, rest) = js_string(s).unwrap_or_else(|| {
                let end = s.find(':').expect("a key");
                (s[..end].trim().to_string(), &s[end..])
            });
            let rest = rest.trim_start().strip_prefix(':').expect("a colon");
            let (v, rest) = literal(rest);
            out.push((key, v));
            s.len() - rest.len()
        });
        return (Js::Object(out), &inner[used..]);
    }
    let (v, rest) = js_string(s).unwrap_or_else(|| panic!("not a literal: {:.80}", s));
    (Js::String(v), rest)
}

/// The array `name` is set to in the page's scripts.
fn table(html: &str, name: &str) -> Vec<Js> {
    let js = strip_comments(&scripts(html));
    let at = js.find(&format!("{name} = [")).expect("the table");
    let (v, _) = literal(&js[at + name.len() + 3..]);
    let rows = v.array().to_vec();
    assert!(!rows.is_empty(), "{name} is empty");
    rows
}

/// Evaluates an `@supports` condition of declarations, `not`, `and` and
/// `or`.
fn supports(p: &Parsed<'_>, condition: &[ComponentValue<'_, '_>]) -> bool {
    let mut value = None;
    let (mut negate, mut or) = (false, false);
    for v in condition {
        match v.kind() {
            Kind::Token(Token::Whitespace) => {}
            Kind::Token(Token::Ident(w)) => match &**w {
                "not" => negate = true,
                "and" => or = false,
                "or" => or = true,
                w => panic!("{w} in a condition"),
            },
            Kind::Block(BlockKind::Paren, inner) => {
                let inner: Vec<_> = inner.collect();
                let nested = inner.iter().any(|v| {
                    matches!(v.kind(), Kind::Block(BlockKind::Paren, _))
                        && matches!(inner[0].token(), Token::Ident(w) if w == "not")
                });
                let holds = if nested {
                    supports(p, &inner)
                } else {
                    let (first, last) = (inner[0], inner[inner.len() - 1]);
                    let text = p.source(first.span().start..last.span().end);
                    // A `;` can't be in a declaration, though it would only
                    // end one in a style attribute.
                    let whole = !inner
                        .iter()
                        .any(|v| matches!(v.kind(), Kind::Token(Token::Semicolon)));
                    whole && StyleAttribute::parse(text).decls.len() == 1
                } != negate;
                negate = false;
                value = Some(match value {
                    None => holds,
                    Some(v) if or => v || holds,
                    Some(v) => v && holds,
                });
            }
            k => panic!("{k:?} in a condition"),
        }
    }
    value.expect("a condition")
}

/// A sheet with its top-level `@supports` rules replaced by their contents,
/// or dropped if the condition doesn't hold.
fn apply_supports(css: &str) -> String {
    if !css.contains("@supports") {
        return css.to_string();
    }
    let (p, range) = parse_component_values(Wtf8::from_str(css));
    let values: Vec<_> = p.values(range).collect();
    let mut out = String::new();
    let mut i = 0;
    while i < values.len() {
        if !matches!(values[i].token(), Token::AtKeyword(k) if k == "supports") {
            let s = values[i].span();
            out += &p.source(s.start..s.end).to_string_lossy();
            i += 1;
            continue;
        }
        let end = (i..values.len())
            .find(|&j| matches!(values[j].kind(), Kind::Block(BlockKind::Curly, _)))
            .expect("the rule's block");
        if supports(&p, &values[i + 1..end]) {
            let s = values[end].span();
            out += &p.source(s.start + 1..s.end - 1).to_string_lossy();
        }
        i = end + 1;
    }
    out
}

/// The cases run, by name, with what came out wrong.
#[derive(Default)]
struct Results {
    run: usize,
    failing: BTreeMap<String, String>,
    pages: BTreeSet<String>,
}

impl Results {
    fn check(&mut self, file: &str, case: &str, got: &str, want: &str) {
        self.run += 1;
        self.pages.insert(file.to_string());
        if got != want {
            let k = format!("{file} | {case}");
            assert!(
                self.failing
                    .insert(k, format!("gives {got:?}, expected {want:?}"))
                    .is_none(),
                "{file} | {case}: two cases with one name"
            );
        }
    }

    /// Checks the computed value of `property` on every element that
    /// matches, with `extra` added to the style attributes of the elements
    /// its selector matches.
    fn computed(
        &mut self,
        file: &str,
        p: &Page,
        selector: &str,
        property: &str,
        want: &str,
        extra: Option<(&str, &str)>,
    ) {
        let mut styles: Vec<_> = vec![(UA, Origin::UserAgent)];
        let own: Vec<String> = p.styles.iter().map(|s| apply_supports(s)).collect();
        styles.extend(own.iter().map(|s| (&**s, Origin::Author)));
        let extra: Vec<(usize, String)> = extra.map_or(vec![], |(sel, style)| {
            let e = select(&p.tree, sel);
            e.into_iter().map(|e| (e, style.to_string())).collect()
        });
        let all = compute(&styles, &p.tree, &extra);
        let elements = select(&p.tree, selector);
        assert!(!elements.is_empty(), "{file}: no {selector}");
        for (n, &e) in elements.iter().enumerate() {
            let got = all[e]
                .get(property)
                // `-var4` is no property at all.
                .or(property.starts_with("-").then(String::new))
                .unwrap_or_else(|| "(not a longhand in the table)".into());
            let with = extra.first().map_or("", |x| &x.1);
            self.check(
                file,
                &format!("{selector} {n} | {property} | {with}"),
                &got,
                want,
            );
        }
    }
}

/// Every page whose reference is green text.
fn green_reftests(r: &mut Results, files: &[String]) {
    for file in files {
        let html = load(file);
        if !html.contains("href=\"support/color-green-ref.html\"")
            || html.contains("rel=\"stylesheet\"")
            || NOT_RUN.iter().any(|(_, l)| l.contains(&&**file))
        {
            continue;
        }
        let p = page(&html);
        let selector = "body :not(:has(*), style, script)";
        r.computed(file, &p, selector, "color", GREEN, None);
    }
}

/// The pages with a table of cases.
fn tables(r: &mut Results) {
    let file = "variable-substitution-basic.html";
    let html = load(file);
    let made = html.replace(
        "<div id=\"testArea\"></div>",
        "<div id=\"testArea\"><div></div></div>",
    );
    let p = page(&made);
    for c in table(&html, "templates") {
        let (prop, want) = (c.field("propertyName"), c.field("expectedValue"));
        let extra = Some(("#testArea > div", c.field("style")));
        r.computed(file, &p, "#testArea > div", prop, want, extra);
    }

    for file in [
        "variable-substitution-variable-declaration.html",
        "variable-substitution-shorthands.html",
    ] {
        let html = load(file);
        let p = page(&html);
        for c in table(&html, "testcases") {
            let selector = format!("#{}", c.field("element"));
            let extra = (html.contains("borderLeft = \"var(--border2)\"")
                && selector == "#target9")
                .then_some(("#target9", "border-left: var(--border2)"));
            let want = c.field("expectedPropertyValue");
            r.computed(file, &p, &selector, c.field("propertyName"), want, extra);
        }
    }

    for (file, property) in [
        (
            "variable-substitution-background-properties.html",
            "propertyName",
        ),
        ("variable-substitution-shadow-properties.html", "property"),
    ] {
        let html = load(file);
        let p = page(&html);
        for c in table(&html, "templates") {
            let selector = format!("#{}", c.field("testName"));
            let want = c.field("expectedValue");
            r.computed(file, &p, &selector, c.field(property), want, None);
        }
    }

    let file = "variable-definition.html";
    let html = load(file);
    let p = page("<div id=made><div></div></div>");
    for c in table(&html, "templates") {
        let (name, want) = (c.field("varName"), c.field("expectedValue"));
        let extra = Some(("#made", c.field("style")));
        r.computed(file, &p, "#made", name, want, extra);
        r.computed(file, &p, "#made > div", name, want, extra);
    }

    let file = "variable-definition-cascading.html";
    let html = load(file);
    let p = page(&html);
    for c in table(&html, "tests") {
        let selector = format!("#{}", c.field("divid"));
        let values = c.get("expectedValues").array();
        for i in 0..5 {
            let want = values.get(i).map_or("", Js::str);
            r.computed(file, &p, &selector, &format!("--var{i}"), want, None);
        }
    }

    let file = "variable-definition-keywords.html";
    let html = load(file);
    let p = page(&html);
    for c in table(&html, "computedStyle") {
        let selector = format!("#{}", c.field("elementId"));
        let want = c.field("expectedValue");
        r.computed(file, &p, &selector, c.field("property"), want, None);
    }

    // Whether each declaration is valid, and its text if it is.
    let file = "variable-reference.html";
    for c in table(&load(file), "testcases") {
        let css = c.field("cssText");
        let a = StyleAttribute::parse(Wtf8::from_str(css));
        let got = a.decls.first().map_or(String::new(), |(_, d, _)| {
            let spans: Vec<_> = a.parsed.values(d.value.clone()).map(|v| v.span()).collect();
            let text = a.parsed.source(spans[0].start..spans[spans.len() - 1].end);
            text.to_string_lossy()
        });
        r.check(file, css, &got, c.field("expectedPropertyValue"));
    }
}

/// The calls of a function in a page's scripts, with literal arguments.
fn calls(js: &str, name: &str) -> Vec<Vec<Js>> {
    let open = format!("{name}(");
    let mut out = Vec::new();
    let mut rest = js;
    while let Some(at) = rest.find(&open) {
        let declared = rest[..at].ends_with("function ");
        rest = &rest[at + open.len()..];
        if declared {
            continue;
        }
        let mut args = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(r) = rest.strip_prefix(')') {
                rest = r;
                break;
            }
            let (v, r) = literal(rest);
            args.push(v);
            let r = r.trim_start();
            rest = r.strip_prefix(',').unwrap_or(r);
        }
        out.push(args);
    }
    assert!(!out.is_empty(), "no call of {name}");
    out
}

fn functions(r: &mut Results) {
    let file = "variable-cycles.html";
    let js = strip_comments(&scripts(&load(file)));
    let p = page("<div id=made></div>");
    for c in calls(&js, "test_cycles") {
        let mut d: Vec<&str> = c[0].array().iter().map(Js::str).collect();
        d.push("--sanity:valid");
        let all = compute(&[], &p.tree, &[(select(&p.tree, "#made")[0], d.join(";"))]);
        let el = &all[select(&p.tree, "#made")[0]];
        let what = c[3].str();
        for n in c[1].array() {
            let v = el.get(n.str()).unwrap();
            r.check(file, &format!("{what} {}", n.str()), &v, "");
        }
        for n in c[2].array() {
            let v = el.get(n.str()).unwrap();
            let valid = if v.is_empty() { "invalid" } else { "valid" };
            r.check(file, &format!("{what} {}", n.str()), valid, "valid");
        }
        r.check(
            file,
            &format!("{what} --sanity"),
            &el.get("--sanity").unwrap(),
            "valid",
        );
    }

    let file = "variable-empty-name-reserved.html";
    assert!(load(file).contains("CSS.supports(\"--\", \"initial\")"));
    let valid = StyleAttribute::parse(Wtf8::from_str("--: initial"))
        .decls
        .len();
    r.check(file, "--: initial", &valid.to_string(), "0");

    let file = "test_variable_legal_values.html";
    let js = strip_comments(&scripts(&load(file)));
    for (name, first, want) in [
        ("assert_allowed_variable_value", "red", "rgba(0, 0, 0, 0)"),
        ("assert_disallowed_balanced_variable_value", "green", GREEN),
    ] {
        for c in calls(&js, name) {
            let v = c[0].str();
            let css = format!(
                "#made {{ \n  --test: {first};\n  --test: {v};\n  background-color: red;\n  background-color: var(--test);\n}}"
            );
            let p = page(&format!("<style>{css}</style><div id=made></div>"));
            let all = compute(&[(&css, Origin::Author)], &p.tree, &[]);
            let got = all[select(&p.tree, "#made")[0]].get("background-color");
            r.check(file, v, &got.unwrap(), want);
        }
    }

    let file = "variable-reference-name-substitution.html";
    let html = load(file);
    let p = page(&html);
    let js = strip_comments(&scripts(&html));
    let mut rest = &*js;
    let open = "assert_equals(computed(";
    while let Some(at) = rest.find(open) {
        let (style, r1) = js_string(&rest[at + open.len()..]).expect("a literal");
        let mut r1 = r1.trim_start();
        let mut property = "width".to_string();
        if let Some(r) = r1.strip_prefix(',') {
            (property, r1) = js_string(r).expect("a literal");
        }
        let r1 = r1.trim_start().strip_prefix("),").expect("the value");
        // `initialWidth` is `computed("width: initial;")`.
        let want = js_string(r1).map_or("auto".into(), |(w, _)| w);
        r.computed(
            file,
            &p,
            "#target",
            &property,
            &want,
            Some(("#target", &style)),
        );
        rest = r1;
    }
}

fn asserts(r: &mut Results) {
    for (file, list) in ASSERTS {
        let mut html = load(file);
        if html.contains("document.body.classList.add('revert')") {
            html = html.replace("<body>", "<body class=revert>");
        }
        let p = page(&html);
        let reftest = !html.contains("<script");
        for (selector, property, want) in *list {
            // The page asserts this (unless it compares with a value it
            // computes, or is a reftest).
            let quoted = [format!("'{want}'"), format!("\"{want}\"")];
            assert!(
                reftest
                    || quoted.iter().any(|q| html.contains(q.as_str()))
                    || html.contains("body_ua_margin")
                    || html.contains("directValue"),
                "{file}: no assert of {want}"
            );
            r.computed(file, &p, selector, property, want, None);
        }
    }
}

#[test]
fn wpt_variables() {
    let mut files: Vec<String> = std::fs::read_dir(dir())
        .unwrap_or_else(|e| {
            panic!(
                "{}: {e} (run browser/scripts/fetch-test-suites.sh)",
                dir().display()
            )
        })
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|f| f.ends_with(".html") && !f.ends_with("-ref.html"))
        .collect();
    files.sort();

    let mut r = Results::default();
    green_reftests(&mut r, &files);
    tables(&mut r);
    functions(&mut r);
    asserts(&mut r);

    let not_run: BTreeSet<&str> = NOT_RUN
        .iter()
        .flat_map(|(_, l)| l.iter().copied())
        .collect();
    let unaccounted: Vec<_> = files
        .iter()
        .filter(|f| r.pages.contains(*f) == not_run.contains(&***f))
        .collect();

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/wpt-variables-expected.json");
    let expected: BTreeMap<String, String> = {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "{}".to_string());
        serde_json::from_str(&text).expect("wpt-variables-expected.json parses")
    };
    let stale: Vec<_> = expected
        .keys()
        .filter(|k| !r.failing.contains_key(*k))
        .collect();
    let new: Vec<String> = r
        .failing
        .iter()
        .filter(|(k, _)| !expected.contains_key(*k))
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    eprintln!(
        "WPT css-variables: {} cases of {} pages run, {} failing (unlisted), {} listed, {} pages not run",
        r.run,
        r.pages.len(),
        new.len(),
        expected.len(),
        not_run.len()
    );
    if let Some(out) = std::env::var_os("WPT_VARIABLES_OUT") {
        std::fs::write(
            out,
            serde_json::to_string_pretty(&r.failing).unwrap() + "\n",
        )
        .unwrap();
    }
    assert!(
        new.is_empty() && stale.is_empty() && unaccounted.is_empty(),
        "{} failing:\n{}\n{} stale expectations: {stale:#?}\npages neither run nor listed (or both): {unaccounted:#?}",
        new.len(),
        new.join("\n"),
        stale.len(),
    );
}

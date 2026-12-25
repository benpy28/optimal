//! The web-platform-tests computed value tests (WPT commit 6852422,
//! fetched into `browser/build/wpt-css` by `scripts/fetch-test-suites.sh`;
//! `WPT_CSS` overrides the path): every literal
//! `test_computed_value(property, specified, computed)` call in the same
//! directories as `tests/wpt_values.rs`.
//!
//! There is no script engine, so the harness does what
//! `computed-testcommon.js` does: the page's `<style>` elements are its
//! author sheets, its markup is the tree, and the case's declaration is
//! added to the `style` attribute of the element with id `target`; the
//! target's computed value of the property, serialized, must be one the
//! call accepts (the specified text itself when it gives none). Script
//! statements between calls (`target.style.margin = "0"`, say) are not
//! run.
//!
//! The page has no user-agent style sheet and an 800×600 viewport (the
//! WPT default); fonts have [`FontMetrics::FALLBACK`] metrics.
//!
//! Counted but not run: shorthands (shorthand serialization is a later
//! step), properties not in the table, calls with a comparison function,
//! and calls whose arguments aren't literals. Cases this engine fails on
//! purpose are listed in `conformance/wpt-computed-expected.json` with the
//! reason; the harness fails when a listed case passes.
//! `WPT_COMPUTED_OUT=path` writes the list with the current failures.

mod common;

use common::computed::compute;
use common::js::{js_string, scripts, serializations, strip_comments};
use common::page::{page, select};
use optimal_css::parse_component_values;
use optimal_style::Origin;
use optimal_style::property::{Target, classify, target};
use optimal_wtf8::Wtf8;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn root() -> PathBuf {
    std::env::var_os("WPT_CSS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/wpt-css"))
}

const DIRS: &[&str] = &[
    "css/css-values",
    "css/css-align/parsing",
    "css/css-backgrounds/parsing",
    "css/css-box/parsing",
    "css/css-break/parsing",
    "css/css-color/parsing",
    "css/css-content/parsing",
    "css/css-display/parsing",
    "css/css-flexbox/parsing",
    "css/css-fonts/parsing",
    "css/css-images/parsing",
    "css/css-inline/parsing",
    "css/css-lists/parsing",
    "css/css-overflow/parsing",
    "css/css-position/parsing",
    "css/css-sizing/parsing",
    "css/css-tables/parsing",
    "css/css-text/parsing",
    "css/css-transforms/parsing",
    "css/css-ui/parsing",
    "css/css-variables",
    "css/css-writing-modes/parsing",
];

struct Case {
    property: String,
    value: String,
    accepted: Vec<String>,
}

/// The literal calls of a page, and how many calls weren't literal.
fn calls(html: &str) -> (Vec<Case>, usize) {
    let js = strip_comments(&scripts(html));
    let name = "test_computed_value(";
    let mut out = Vec::new();
    let mut skipped = 0;
    let mut rest = js.as_str();
    while let Some(at) = rest.find(name) {
        let before = rest[..at].chars().next_back();
        rest = &rest[at + name.len()..];
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
            continue;
        }
        let end = rest.find(");").unwrap_or(rest.len());
        let parsed = js_string(rest).and_then(|(prop, r)| {
            let r = r.trim_start().strip_prefix(',')?;
            let (value, r) = js_string(r)?;
            let accepted = serializations(r)?;
            Some((prop, value, accepted))
        });
        match parsed {
            Some((property, value, accepted)) if !rest[..end].contains("comparisonFunction") => {
                let accepted = if accepted.is_empty() {
                    vec![value.clone()]
                } else {
                    accepted
                };
                out.push(Case {
                    property,
                    value,
                    accepted,
                })
            }
            _ => skipped += 1,
        }
    }
    (out, skipped)
}

/// The computed value of `property` on `#target`, serialized, with the
/// case's declaration added to its style attribute.
fn computed(styles: &[String], tree: &common::tree::Tree, case: &Case) -> Option<String> {
    let target = *select(tree, "#target").first()?;
    let styles: Vec<_> = styles.iter().map(|s| (&**s, Origin::Author)).collect();
    let declaration = format!("{}:{}", case.property, case.value);
    compute(&styles, tree, &[(target, declaration)])[target].get(&case.property)
}

/// The reason given to a case whose declaration isn't valid here.
const NOT_VALID: &str = "not valid here: a value from a spec level the tables don't follow yet, or a feature not built (the specified value tests list each in wpt-values-expected.json)";

/// Whether the case's declaration is valid (`style[property] = value`).
fn valid(c: &Case) -> bool {
    let (parsed, range) = parse_component_values(Wtf8::from_str(&c.value));
    classify(&c.property.to_ascii_lowercase(), parsed.values(range)).is_some()
}

#[test]
fn wpt_computed_values() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/wpt-computed-expected.json");
    let expected: BTreeMap<String, String> = {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "{}".to_string());
        serde_json::from_str(&text).expect("wpt-computed-expected.json parses")
    };
    let (mut run, mut shorthands, mut unknown, mut skipped) = (0, 0, 0, 0);
    let mut failing = BTreeMap::new();
    let mut stale = Vec::new();
    for dir in DIRS {
        let path = root().join(dir);
        let mut files: Vec<PathBuf> = std::fs::read_dir(&path)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: {e} (run browser/scripts/fetch-test-suites.sh)",
                    path.display()
                )
            })
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "html" || x == "htm"))
            .filter(|p| !p.to_string_lossy().contains(".tentative."))
            .collect();
        files.sort();
        for f in files {
            let html = std::fs::read_to_string(&f).expect("a test page is UTF-8");
            let (cases, s) = calls(&html);
            skipped += s;
            if cases.is_empty() {
                continue;
            }
            let rel = f.strip_prefix(root()).unwrap().display().to_string();
            let p = page(&html);
            for c in cases {
                match target(&c.property.to_ascii_lowercase()) {
                    Some(Target::Longhand(_)) => {}
                    Some(Target::Shorthand(_)) => {
                        shorthands += 1;
                        continue;
                    }
                    _ => {
                        unknown += 1;
                        continue;
                    }
                }
                run += 1;
                let got = computed(&p.styles, &p.tree, &c);
                let ok = got.as_ref().is_some_and(|g| c.accepted.contains(g));
                let k = format!("{rel} | {} | {}", c.property, c.value);
                match (ok, expected.get(&k)) {
                    (false, None) if !valid(&c) => {
                        failing.insert(k, NOT_VALID.to_string());
                    }
                    (false, None) => {
                        failing
                            .insert(k, format!("computes to {got:?}, expected {:?}", c.accepted));
                    }
                    (true, Some(_)) => stale.push(k),
                    _ => {}
                }
            }
        }
    }
    eprintln!(
        "WPT computed values: {run} cases run, {} failing (unlisted), {} listed, {shorthands} shorthand cases and {unknown} cases of properties not in the table not run, {skipped} calls not literal",
        failing.len(),
        expected.len()
    );
    if let Some(out) = std::env::var_os("WPT_COMPUTED_OUT") {
        let mut all = expected.clone();
        all.extend(failing.clone());
        for s in &stale {
            all.remove(s);
        }
        std::fs::write(out, serde_json::to_string_pretty(&all).unwrap() + "\n").unwrap();
    }
    let show: Vec<String> = failing
        .iter()
        .take(80)
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    assert!(
        failing.is_empty() && stale.is_empty(),
        "{} failing:\n{}\n{} stale expectations:\n{}",
        failing.len(),
        show.join("\n"),
        stale.len(),
        stale.join("\n")
    );
}

//! Runs web-platform-tests' `:lang()` tests (`css/selectors/i18n` and
//! `css/selectors/selectors-4/lang-*`, BSD 3-clause licence).
//!
//! Three shapes of file:
//! - `i18n/css3-selectors-lang-*.html` give `#box` and a control element a
//!   width or `display: none` through `:lang()` (or `[lang|=...]`) rules,
//!   and assert the resulting `offsetWidth`;
//! - `selectors-4/lang-0*.html` are reference tests whose text must be
//!   green;
//! - `selectors-4/lang-singleton-subtag-matching.html` asserts the length
//!   (and first result) of `querySelectorAll()` calls.
//!
//! The first two run through a cascade that is just enough for them: the
//! last matching declaration with the highest specificity, `color`
//! inherited. Corrections where a test contradicts the specifications are
//! in `browser/conformance/wpt-lang-errata.json`; a stale one fails.
//!
//! Suite location: `WPT_SELECTORS` (default
//! `browser/build/wpt-selectors/css/selectors`, filled by
//! `browser/scripts/fetch-test-suites.sh`). A missing suite fails.

mod common;

use common::tree::{El, Kind, Tree};
use optimal_html::tree_builder::{ParseOptions, parse_document};
use optimal_selectors::{MatchContext, Namespaces, Scope, matches, parse_selector, query_all};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn suite_dir() -> PathBuf {
    std::env::var_os("WPT_SELECTORS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../build/wpt-selectors/css/selectors")
        })
}

/// The text between each `start` and the next `end`.
fn between<'a>(text: &'a str, start: &str, end: &str) -> Vec<&'a str> {
    text.split(start)
        .skip(1)
        .map(|s| s.split_once(end).unwrap_or_else(|| panic!("no {end}")).0)
        .collect()
}

fn text_of(t: &Tree, n: usize) -> String {
    t.subtree(n)
        .into_iter()
        .filter_map(|x| match &t.nodes[x].kind {
            Kind::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

fn elements(t: &Tree, name: &str) -> Vec<usize> {
    t.subtree(0)
        .into_iter()
        .filter(|&n| matches!(&t.nodes[n].kind, Kind::Element { local, .. } if local == name))
        .collect()
}

/// The page's rules: selector text, then its declarations.
type Rules = Vec<(String, Vec<(String, String)>)>;

fn rules(t: &Tree) -> Rules {
    let mut css: String = elements(t, "style")
        .into_iter()
        .map(|s| text_of(t, s))
        .collect();
    while let Some(start) = css.find("/*") {
        let end = css[start..].find("*/").expect("comments close") + start + 2;
        css.replace_range(start..end, "");
    }
    let mut out = Vec::new();
    for rule in css.split_inclusive('}') {
        let Some((selector, body)) = rule.split_once('{') else {
            assert_eq!(rule.trim(), "", "leftover CSS");
            continue;
        };
        let decls = body
            .trim_end_matches('}')
            .split(';')
            .filter_map(|d| d.split_once(':'))
            .map(|(p, v)| (p.trim().to_string(), v.trim().to_string()))
            .collect();
        out.push((selector.trim().to_string(), decls));
    }
    out
}

/// The cascaded value of `property` on element `n`.
fn cascaded(t: &Tree, rules: &Rules, n: usize, property: &str) -> Option<String> {
    let mut best = None;
    for (order, (selector, decls)) in rules.iter().enumerate() {
        // An invalid selector drops the rule.
        let Ok(list) = parse_selector(selector, &Namespaces::new()) else {
            continue;
        };
        for s in list.0 {
            let one = optimal_selectors::SelectorList(vec![s]);
            if !matches(&one, &El::new(t, n), &MatchContext::new()) {
                continue;
            }
            for (_, v) in decls.iter().filter(|d| d.0 == property) {
                let rank = (one.0[0].specificity(Default::default()), order);
                if best.as_ref().is_none_or(|(r, _)| *r <= rank) {
                    best = Some((rank, v.clone()));
                }
            }
        }
    }
    best.map(|(_, v)| v)
}

/// `offsetWidth`, from a `width` in px and `display: none`.
fn offset_width(t: &Tree, rules: &Rules, id: &str) -> u32 {
    let n = t.by_id(0, id).unwrap_or_else(|| panic!("no #{id}"));
    if cascaded(t, rules, n, "display").as_deref() == Some("none") {
        return 0;
    }
    let width = cascaded(t, rules, n, "width").unwrap_or_else(|| panic!("#{id} has no width"));
    width.strip_suffix("px").unwrap().parse().unwrap()
}

#[test]
fn wpt_lang() {
    let dir = suite_dir();
    let read = |file: &str| {
        let path = dir.join(file);
        let html = std::fs::read(&path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} (run browser/scripts/fetch-test-suites.sh)",
                path.display()
            )
        });
        let html = String::from_utf8(html).unwrap();
        let doc = parse_document(&html, ParseOptions::default()).document;
        (Tree::from_dom(&doc), html)
    };
    let names = |sub: &str, prefix: &str| {
        let mut v: Vec<String> = std::fs::read_dir(dir.join(sub))
            .unwrap_or_else(|e| panic!("{sub}: {e} (run browser/scripts/fetch-test-suites.sh)"))
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|f| f.starts_with(prefix) && !f.contains("-ref."))
            .map(|f| format!("{sub}/{f}"))
            .collect();
        v.sort();
        v
    };
    // case -> (expected, actual)
    let mut results: BTreeMap<String, (String, String)> = BTreeMap::new();

    for file in names("i18n", "css3-selectors-lang-") {
        let (t, html) = read(&file);
        let rules = rules(&t);
        let asserts = between(&html, "document.getElementById('", "\n");
        assert!(!asserts.is_empty(), "{file}");
        for a in asserts {
            let (id, rest) = a.split_once("').offsetWidth, ").expect("an offsetWidth");
            let got = offset_width(&t, &rules, id);
            // assert_equals(x, 100) or assert_in_array(x, [50, 100]).
            let allowed: Vec<u32> = rest
                .trim_matches(['[', ']', ')', ';', ' ', '\r'])
                .split(", ")
                .map(|n| n.parse().unwrap())
                .collect();
            let expect = if allowed.contains(&got) {
                got
            } else {
                allowed[0]
            };
            results.insert(
                format!("{file} #{id}"),
                (expect.to_string(), got.to_string()),
            );
        }
    }

    for file in names("selectors-4", "lang-0") {
        let (t, _) = read(&file);
        let rules = rules(&t);
        // The element that holds the text; color is inherited.
        let mut n = elements(&t, "div")[0];
        while let Some(c) = t.first_element_child(n) {
            n = c;
        }
        assert_eq!(text_of(&t, n), "This should be green", "{file}");
        let mut at = Some(n);
        let color = loop {
            let Some(e) = at.filter(|&e| t.is_element(e)) else {
                break "initial".to_string();
            };
            if let Some(c) = cascaded(&t, &rules, e, "color") {
                break c;
            }
            at = t.nodes[e].parent;
        };
        results.insert(file, ("green".into(), color));
    }

    let file = "selectors-4/lang-singleton-subtag-matching.html";
    let (t, html) = read(file);
    let cx = MatchContext {
        scope: Scope::Root {
            first_child: t.first_element_child(0).map(|i| El::new(&t, i)),
        },
        ..MatchContext::new()
    };
    let all = |selector: &str| -> Vec<String> {
        query_all(&parse_selector(selector, &Namespaces::new()).unwrap(), &cx)
            .into_iter()
            .map(|e| t.attr(e.i, "", "lang").unwrap_or("-").to_string())
            .collect()
    };
    for a in between(&html, "assert_equals(document.querySelectorAll('", ");") {
        let (selector, rest) = a.split_once("')").unwrap();
        let got = all(selector);
        if let Some(n) = rest.strip_prefix(".length, ") {
            results.insert(
                format!("{file} {selector} length"),
                (n.to_string(), got.len().to_string()),
            );
        } else {
            let lang = rest
                .strip_prefix("[0].getAttribute('lang'), '")
                .unwrap_or_else(|| panic!("{a}"))
                .trim_end_matches('\'');
            results.insert(
                format!("{file} {selector} first"),
                (lang.to_string(), got.first().cloned().unwrap_or_default()),
            );
        }
    }

    let errata: BTreeMap<String, Value> =
        serde_json::from_str(include_str!("../../../conformance/wpt-lang-errata.json")).unwrap();
    let mut failures = Vec::new();
    for (case, (expect, got)) in &results {
        let erratum = errata.get(case).map(|e| {
            assert!(e["reason"].as_str().is_some_and(|r| !r.is_empty()));
            e["expect"].as_str().unwrap()
        });
        if erratum == Some(expect) {
            failures.push(format!("{case}: stale erratum"));
        }
        let want = erratum.unwrap_or(expect);
        if got != want {
            failures.push(format!("{case}: expected {want}, got {got}"));
        }
    }
    for case in errata.keys().filter(|c| !results.contains_key(*c)) {
        failures.push(format!("{case}: erratum for no case"));
    }
    println!(
        "WPT :lang() tests: {} / {} ({} with errata)",
        results.len() - failures.len().min(results.len()),
        results.len(),
        errata.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(results.len(), 104, "cases");
}

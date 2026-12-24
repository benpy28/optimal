//! Matching in shadow trees checked against the literal model
//! (`tests/common/match_reference.rs`) on random small documents with nested
//! shadow trees, named slots and exported parts. Each selector is taken as
//! belonging to the document and to each shadow tree in turn, and is matched
//! against every element of that tree, its host, and (for `::slotted()` and
//! `::part()`) every element there is, with fresh and with shared caches.

mod common;

use common::match_reference::{Model, RefScope, RefView, VIRTUAL};
use common::tree::{El, HTML, Kind, Tree};
use optimal_selectors::{
    MatchContext, MatchSession, Namespaces, Scope, SelectorList, matches, parse_selector,
};
use proptest::prelude::*;

type Spec = Vec<(usize, u8, u8, u8)>;

fn spec() -> impl Strategy<Value = Spec> {
    prop::collection::vec(
        (any::<usize>(), any::<u8>(), any::<u8>(), any::<u8>()),
        2..18,
    )
}

/// Builds the document. Each entry is a node under an earlier element or
/// shadow root; later entries go to recent places more often, for depth.
fn build(s: &Spec) -> Tree {
    let mut t = Tree::new(true);
    let root = t.element(HTML, "html", &[]);
    t.append(0, root);
    let mut places = vec![root];
    for &(p, k, a, b) in s {
        let back = p % places.len().min(5);
        let parent = places[places.len() - 1 - back];
        if k % 10 == 0 {
            let text = t.create(Kind::Text(" ".into()));
            t.append(parent, text);
            continue;
        }
        let slot = k % 10 < 4;
        let e = t.element(
            HTML,
            if slot {
                "slot"
            } else {
                ["a", "b"][k as usize % 2]
            },
            &[],
        );
        let mut set = |name: &str, values: &[&str], pick: u8| {
            if let Some(v) = values.get(pick as usize) {
                t.set_attribute(e, "", name, v);
            }
        };
        if slot {
            set("name", &["n", "", "m"], a % 10);
        }
        set("slot", &["n", "m", ""], a / 8 % 16);
        set("class", &["x", "y", "x y"], b % 6);
        set("part", &["p", "q", "p q"], b / 6 % 6);
        set(
            "exportparts",
            &[
                "p",
                "p: q",
                " q :p , p",
                "p: r, q:r",
                "p q, q",
                ":p, p: q: r",
            ],
            b / 36,
        );
        t.append(parent, e);
        places.push(e);
        if !slot && a % 2 == 0 {
            let shadow = t.attach_shadow(e);
            places.push(shadow);
            if k % 3 > 0 {
                // A wrapper with a slot in it, or a bare slot.
                let mut at = shadow;
                if k % 3 == 1 {
                    let wrapper = t.element(HTML, "b", &[("class", "x")]);
                    t.append(at, wrapper);
                    places.push(wrapper);
                    at = wrapper;
                }
                let slot = t.element(HTML, "slot", &[]);
                t.append(at, slot);
                places.push(slot);
            }
            // The host again, for children to assign.
            places.push(e);
        }
    }
    t
}

const PARTS: &[&str] = &[
    "a",
    "b",
    "*",
    "slot",
    ".x",
    ".y",
    ":host",
    ":host",
    ":host",
    ":host(.x)",
    ":host(a)",
    ":host(:has(slot))",
    ":host(:first-child)",
    ":host(:host)",
    ":host(:not(:host))",
    ":host(:is(a, :empty))",
    ":host(:scope)",
    ":host-context(.x)",
    ":host-context(b:first-child)",
    ":host-context(:host)",
    ":host-context(html)",
    ":has-slotted",
    ":scope",
    ":root",
    ":empty",
    ":first-child",
    ":nth-child(2n of .x)",
    ":not(:host)",
    ":not(.x)",
    ":not(:not(:host))",
    ":is(:host, .x)",
    ":where(a, :host(.x))",
    ":is()",
    "&",
];

const COMB: &[&str] = &[" ", " ", " > ", " > ", " + ", " ~ "];

fn compound() -> impl Strategy<Value = String> {
    let leaf = prop::collection::vec(prop::sample::select(PARTS), 1..3).prop_map(|mut v| {
        // A type or universal selector must come first.
        let is_type = |p: &str| p == "*" || p.starts_with(|c: char| c.is_ascii_alphabetic());
        v.sort_by_key(|p| !is_type(p));
        let first = v[0];
        v.retain(|p| !is_type(p));
        let first = if is_type(first) { first } else { "" };
        format!("{first}{}", v.concat())
    });
    let one = prop::sample::select(PARTS).prop_map(String::from);
    let leaf = prop_oneof![2 => one, 1 => leaf];
    leaf.prop_recursive(2, 6, 2, |inner| {
        let complex = prop_oneof![
            inner.clone(),
            (inner.clone(), prop::sample::select(COMB), inner.clone())
                .prop_map(|(a, c, b)| format!("{a}{c}{b}")),
        ];
        prop_oneof![
            8 => inner.clone(),
            1 => (inner.clone(), complex.clone()).prop_map(|(a, s)| format!("{a}:is({s})")),
            1 => (inner.clone(), complex.clone()).prop_map(|(a, s)| format!("{a}:not({s})")),
            1 => (inner.clone(), complex.clone()).prop_map(|(a, s)| format!("{a}:has({s})")),
            1 => (inner, complex).prop_map(|(a, s)| format!("{a}:has(> {s})")),
        ]
    })
}

fn complex() -> impl Strategy<Value = String> {
    (
        compound(),
        prop::option::weighted(0.5, (prop::sample::select(COMB), compound())),
    )
        .prop_map(|(a, rest)| match rest {
            Some((c, b)) => format!("{a}{c}{b}"),
            None => a,
        })
}

/// A selector that ends with `::slotted()` or `::part()`.
fn pseudo() -> impl Strategy<Value = String> {
    let pseudos = &[
        "::slotted(*)",
        "::slotted(*)",
        "::slotted(.x)",
        "::slotted(a:first-child)",
        "::slotted(:not(:host))",
        "::slotted(:has(*))",
        "::slotted(slot)",
        "::part(p)",
        "::part(p)",
        "::part(q)",
        "::part(r)",
        "::part(p q)",
    ][..];
    let after = &[
        "",
        "",
        "",
        ":has-slotted",
        ":first-child",
        ":not(:first-child)",
        ":is(:root, :empty, :has-slotted)",
        ":nth-child(n)",
        ":nth-last-of-type(n)",
        ":not(:scope, :host)",
        ":has(*)",
        ":lang(en)",
        "::before",
    ][..];
    (
        prop::option::weighted(0.4, complex()),
        prop::sample::select(pseudos),
        prop::sample::select(after),
    )
        .prop_map(|(c, p, a)| format!("{}{p}{a}", c.unwrap_or_default()))
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096),
        ..ProptestConfig::default()
    }
}

/// What a run of comparisons gave: how many answers were yes, and no.
type Counts = (usize, usize);

/// Checks `list`, as a selector of the document (`host` is `None`) or of
/// the shadow tree of `host`.
fn check(
    t: &Tree,
    host: Option<usize>,
    list: &SelectorList,
    scope: RefScope,
    nesting: &[&SelectorList],
    counts: &mut Counts,
) -> Result<(), TestCaseError> {
    let cx = MatchContext {
        scope: match scope {
            RefScope::None => Scope::None,
            RefScope::Element(e) => Scope::Element(El::new(t, e)),
            RefScope::Root(r) => Scope::Root {
                first_child: t.first_element_child(r).map(|i| El::new(t, i)),
            },
        },
        quirks: false,
        nesting,
    };
    let model = Model {
        t,
        host,
        view: RefView::Tree,
        scope,
        quirks: false,
        nesting: nesting.iter().map(|l| (*l).clone()).collect(),
    };
    let session = || match host {
        None => MatchSession::new(&cx),
        Some(h) => MatchSession::in_shadow_tree(&cx, El::new(t, h)),
    };
    let shared = session();
    let root = host.map_or(0, |h| t.shadow_roots[&h]);
    // The host last or first, to fill the caches in either order.
    let mut own: Vec<usize> = t
        .subtree(root)
        .into_iter()
        .filter(|&n| t.is_element(n))
        .collect();
    own.extend(host);
    if own[0] % 2 == 0 {
        own.reverse();
    }
    for &n in &own {
        let want = model.list(list, if host == Some(n) { VIRTUAL } else { n });
        let e = El::new(t, n);
        prop_assert_eq!(session().matches(list, &e), want, "{} of {:?}", n, t);
        prop_assert_eq!(shared.matches(list, &e), want, "{} of {:?}, shared", n, t);
        if want {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
        if host.is_none() {
            prop_assert_eq!(matches(list, &e, &cx), want);
        }
    }
    // query_all is matches() over the scope's subtree, in tree order.
    let from = match scope {
        RefScope::None => return Ok(()),
        RefScope::Element(e) => e,
        RefScope::Root(r) => r,
    };
    if host != Some(from) {
        let want: Vec<usize> = t
            .subtree(from)
            .into_iter()
            .skip(1)
            .filter(|&n| t.is_element(n) && model.list(list, n))
            .collect();
        let got: Vec<usize> = session().query_all(list).iter().map(|e| e.i).collect();
        prop_assert_eq!(got, want, "query_all on {:?}", t);
    }
    Ok(())
}

/// As [`check`], for `::slotted()` and `::part()`.
fn check_pseudo(
    t: &Tree,
    host: Option<usize>,
    list: &SelectorList,
    nesting: &[&SelectorList],
    counts: &mut Counts,
) -> Result<(), TestCaseError> {
    let cx = MatchContext {
        nesting,
        ..MatchContext::new()
    };
    let model = Model {
        t,
        host,
        view: RefView::Tree,
        scope: RefScope::None,
        quirks: false,
        nesting: nesting.iter().map(|l| (*l).clone()).collect(),
    };
    let session = match host {
        None => MatchSession::new(&cx),
        Some(h) => MatchSession::in_shadow_tree(&cx, El::new(t, h)),
    };
    for n in (0..t.nodes.len()).filter(|&n| t.is_element(n)) {
        let e = El::new(t, n);
        let want = model.slotted_or_part(list, n);
        let got = session.matches_slotted_or_part(list, nesting, &e);
        prop_assert_eq!(got, want, "{} of {:?}", n, t);
        // Never an element of its own.
        prop_assert!(!session.matches(list, &e));
        if want {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
    }
    Ok(())
}

/// The document, and the host of each shadow tree.
fn contexts(t: &Tree) -> Vec<Option<usize>> {
    let mut hosts: Vec<_> = t.shadow_roots.keys().map(|&h| Some(h)).collect();
    hosts.sort();
    hosts.insert(0, None);
    hosts
}

fn list(s: &str) -> Option<SelectorList> {
    parse_selector(s, &Namespaces::new()).ok()
}

/// `::slotted()` is only asked of the selectors of a shadow tree: a
/// document's never represent anything, which the hand-worked tests check.
fn has_slotted(host: Option<usize>, s: &str) -> bool {
    host.is_none() && s.contains("::slotted")
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn matching_agrees_with_the_model(s in spec(), sel in complex(), parent in complex(), pick in any::<usize>()) {
        let Some(sel) = list(&sel) else { return Ok(()) };
        let parent = list(&parent);
        let t = build(&s);
        let mut n = (0, 0);
        for host in contexts(&t) {
            check(&t, host, &sel, RefScope::None, &[], &mut n)?;
            let root = host.map_or(0, |h| t.shadow_roots[&h]);
            check(&t, host, &sel, RefScope::Root(root), &[], &mut n)?;
            if let Some(h) = host {
                check(&t, host, &sel, RefScope::Element(h), &[], &mut n)?;
            }
            let els: Vec<usize> = t.subtree(root).into_iter().filter(|&n| t.is_element(n)).collect();
            if !els.is_empty() {
                check(&t, host, &sel, RefScope::Element(els[pick % els.len()]), &[], &mut n)?;
            }
            if let Some(p) = &parent {
                check(&t, host, &sel, RefScope::None, &[p], &mut n)?;
            }
        }
    }

    #[test]
    fn slotted_and_part_agree_with_the_model(s in spec(), sel in pseudo(), parent in complex()) {
        let Some(l) = list(&sel) else { return Ok(()) };
        let parent = list(&parent);
        let t = build(&s);
        for host in contexts(&t) {
            if has_slotted(host, &sel) {
                continue;
            }
            check_pseudo(&t, host, &l, &[], &mut (0, 0))?;
            if let Some(p) = &parent {
                check_pseudo(&t, host, &l, &[p], &mut (0, 0))?;
            }
        }
    }
}

/// The generators reach both outcomes often: a check that the comparisons
/// above are not between two matchers that seldom say yes.
#[test]
fn share_of_matches() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let (mut some, mut some_pseudo) = (0, 0);
    let (mut hosts, mut slotted) = (0, 0);
    for _ in 0..2000 {
        let t = build(&spec().new_tree(&mut runner).unwrap().current());
        let sel = complex().new_tree(&mut runner).unwrap().current();
        let pse = pseudo().new_tree(&mut runner).unwrap().current();
        let (mut n, mut p) = ((0, 0), (0, 0));
        for host in contexts(&t) {
            if let (Some(l), Some(_)) = (list(&sel), host) {
                check(&t, host, &l, RefScope::None, &[], &mut n).unwrap();
            }
            if let Some(l) = list(&pse).filter(|_| !has_slotted(host, &pse)) {
                check_pseudo(&t, host, &l, &[], &mut p).unwrap();
            }
        }
        some += usize::from(n.0 > 0 && n.1 > 0);
        some_pseudo += usize::from(p.0 > 0 && p.1 > 0);
        hosts += t.shadow_roots.len();
        slotted += (0..t.nodes.len())
            .filter(|&n| t.is_element(n) && t.find_slot(n).is_some())
            .count();
    }
    println!(
        "of 2000: {some} plain and {some_pseudo} pseudo-element selectors matched some elements but not all; {hosts} shadow trees, {slotted} assigned elements"
    );
    assert!(some > 250, "{some}");
    assert!(some_pseudo > 100, "{some_pseudo}");
}

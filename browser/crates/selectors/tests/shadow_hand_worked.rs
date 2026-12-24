//! Hand-worked cases for selectors in shadow trees, each answer worked out
//! from the spec text cited beside it (css-shadow-1 unless it says
//! otherwise).

mod common;

use common::tree::{El, HTML, Kind, Tree};
use optimal_selectors::{MatchContext, MatchSession, Namespaces, Scope, SelectorList};

fn sel(s: &str) -> SelectorList {
    optimal_selectors::parse_selector(s, &Namespaces::new())
        .unwrap_or_else(|e| panic!("{s}: {e:?}"))
}

/// Appends an element with an ID, and more attributes, to `to`.
fn add(t: &mut Tree, to: usize, name: &str, id: &str, attrs: &[(&str, &str)]) -> usize {
    let e = t.element(HTML, name, attrs);
    t.set_attribute(e, "", "id", id);
    t.append(to, e);
    e
}

/// The document:
///
/// ```text
/// html#r.top
///   x-a#a.host[lang=fr]                 (shadow root below)
///     p#p1  p#p2[slot=s]  b#b1[slot=none]
///   x-a#a2                              (an empty shadow root)
/// ```
///
/// The shadow tree of #a:
///
/// ```text
///   div#d.in
///     slot#s0  slot#s1[name=s]
///   x-b#c[part="one two"][exportparts="x, y: z"]   (shadow root below)
///     slot#s2[name=t] > i#f             (fallback content)
///     slot#s3[name=u]
///     em#e
/// ```
///
/// The shadow tree of #c:
///
/// ```text
///   slot#in[part=x]
///   u#u1[part="x y"]  u#u2[part=y]
/// ```
struct Page {
    t: Tree,
    a: usize,
    c: usize,
}

fn page() -> Page {
    let mut t = Tree::new(true);
    let r = add(&mut t, 0, "html", "r", &[("class", "top")]);
    let a = add(&mut t, r, "x-a", "a", &[("class", "host"), ("lang", "fr")]);
    add(&mut t, a, "p", "p1", &[]);
    add(&mut t, a, "p", "p2", &[("slot", "s")]);
    add(&mut t, a, "b", "b1", &[("slot", "none")]);
    let a2 = add(&mut t, r, "x-a", "a2", &[]);
    t.attach_shadow(a2);
    let root = t.attach_shadow(a);
    let d = add(&mut t, root, "div", "d", &[("class", "in")]);
    add(&mut t, d, "slot", "s0", &[]);
    add(&mut t, d, "slot", "s1", &[("name", "s")]);
    let parts = [("part", "one two"), ("exportparts", "x, y: z")];
    let c = add(&mut t, root, "x-b", "c", &parts);
    let s2 = add(&mut t, c, "slot", "s2", &[("name", "t")]);
    add(&mut t, s2, "i", "f", &[]);
    add(&mut t, c, "slot", "s3", &[("name", "u")]);
    add(&mut t, c, "em", "e", &[]);
    let inner = t.attach_shadow(c);
    add(&mut t, inner, "slot", "in", &[("part", "x")]);
    add(&mut t, inner, "u", "u1", &[("part", "x y")]);
    add(&mut t, inner, "u", "u2", &[("part", "y")]);
    Page { t, a, c }
}

fn session<'s, 't>(
    t: &'t Tree,
    host: Option<usize>,
    cx: &'s MatchContext<'s, El<'t>>,
) -> MatchSession<'s, El<'t>> {
    match host {
        None => MatchSession::new(cx),
        Some(h) => MatchSession::in_shadow_tree(cx, El::new(t, h)),
    }
}

/// IDs of the elements of the shadow tree of `host`, and of the host, that
/// `s` matches as a selector of that tree.
fn ids(t: &Tree, host: usize, s: &str, scope: Scope<El<'_>>) -> Vec<String> {
    let list = sel(s);
    let cx = MatchContext {
        scope,
        ..MatchContext::new()
    };
    let session = session(t, Some(host), &cx);
    std::iter::once(host)
        .chain(t.subtree(t.shadow_roots[&host]))
        .filter(|&n| t.is_element(n) && session.matches(&list, &El::new(t, n)))
        .map(|n| t.attr(n, "", "id").unwrap().to_string())
        .collect()
}

/// IDs of the elements, in any tree, that the `::slotted()` or `::part()`
/// of `s` represents, as a selector of the shadow tree of `host` (`None` for
/// the document).
fn represents(t: &Tree, host: Option<usize>, s: &str) -> Vec<String> {
    let list = sel(s);
    let cx = MatchContext::new();
    let session = session(t, host, &cx);
    (0..t.nodes.len())
        .filter(|&n| t.is_element(n) && session.matches_slotted_or_part(&list, &[], &El::new(t, n)))
        .map(|n| t.attr(n, "", "id").unwrap().to_string())
        .collect()
}

#[test]
fn the_host_is_featureless_in_its_own_tree() {
    let p = page();
    let ids = |s: &str| ids(&p.t, p.a, s, Scope::None);
    // "The shadow host ... is featureless and only the :host, :host(), and
    // :host-context() pseudo-classes are allowed to match it."
    assert_eq!(ids(":host"), ["a"]);
    assert_eq!(ids("*"), ["d", "s0", "s1", "c", "s2", "f", "s3", "e"]);
    for s in ["x-a", ".host", "#a", ":not(p)", ":first-child", "[lang]"] {
        assert!(!ids(s).contains(&"a".to_string()), "{s}");
    }
    // One that isn't allowed to match spoils the whole compound selector.
    for s in ["x-a:host", "*:host", ":host.host", ":host:not(p)"] {
        assert!(ids(s).is_empty(), "{s}");
    }
    // selectors-4, "Featureless Elements": :is(), :where() and :not() are
    // allowed if any argument is, and look at those only.
    assert_eq!(ids(":is(:host, #a)"), ["a"]);
    assert!(ids(":is(#a)").is_empty());
    assert_eq!(ids(":not(:not(:host))"), ["a"]);
    assert!(!ids(":not(:host)").contains(&"a".to_string()));
    assert_eq!(ids(":host:not(:host(.other), #a)"), ["a"]);
    // :has() needs another selector that is allowed.
    assert_eq!(ids(":host:has(> .in)"), ["a"]);
    assert_eq!(ids(":has(> slot)"), ["d", "c"]);
    // It sees the shadow tree, not the host's children.
    assert!(ids(":host:has(p)").is_empty());
    // The host is the parent of the shadow tree's top elements, and has no
    // siblings or parent.
    assert_eq!(ids(":host > *"), ["d", "c"]);
    assert_eq!(ids(":host > div > slot"), ["s0", "s1"]);
    assert_eq!(ids(":host i"), ["f"]);
    assert!(ids("* > :host").is_empty());
    assert!(ids("* :host").is_empty());
    assert!(ids(":host + *").is_empty());
    assert!(ids(":host ~ *").is_empty());
    // No other host matches it.
    assert!(ids("x-b:host").is_empty());
    // The tops of a shadow tree have siblings but aren't :root.
    assert_eq!(ids("div:first-child"), ["d"]);
    assert_eq!(ids("div + x-b:last-child"), ["c"]);
    assert!(ids(":root").is_empty());
}

#[test]
fn outside_a_shadow_tree_host_matches_nothing() {
    // "Outside of the context of a shadow tree", :host, :host() and
    // :host-context() "match nothing".
    let p = page();
    let cx = MatchContext::new();
    let s = MatchSession::new(&cx);
    let lists = [":host", ":host(x-a)", ":host-context(x-a)", ":host *"].map(sel);
    for list in &lists {
        for n in 0..p.t.nodes.len() {
            if p.t.is_element(n) {
                assert!(!s.matches(list, &El::new(&p.t, n)), "{list} {n}");
            }
        }
    }
    // The elements of the shadow tree have no parent for a document's
    // selectors.
    let d = El::new(&p.t, p.t.by_id(p.t.shadow_roots[&p.a], "d").unwrap());
    for s in ["html div", "x-a > div", ":scope div"] {
        assert!(!optimal_selectors::matches(&sel(s), &d, &cx), "{s}");
    }
}

#[test]
fn host_functions_see_the_host_in_its_own_tree() {
    let p = page();
    let ids = |s: &str| ids(&p.t, p.a, s, Scope::None);
    // ":host(<compound>) ... represents the shadow host, if it matches the
    // argument": there it is an element like any other.
    assert_eq!(ids(":host(x-a.host#a:first-child)"), ["a"]);
    assert_eq!(ids(":host(:nth-last-child(2 of x-a))"), ["a"]);
    assert_eq!(ids(":host(:has(> p + p))"), ["a"]);
    assert_eq!(ids(":host(:lang(fr))"), ["a"]);
    assert!(ids(":host(x-b)").is_empty());
    assert!(ids(":host(:root)").is_empty());
    assert!(ids(":host(:has(div))").is_empty());
    // In the argument, no shadow host is featureless, so :host doesn't
    // match.
    assert!(ids(":host(:host)").is_empty());
    assert_eq!(ids(":host(:not(:host))"), ["a"]);
    assert!(ids(":host-context(:host)").is_empty());
    assert_eq!(ids(":host(.host) > div"), ["d"]);
    // ":host-context() ... if the shadow host or one of its
    // shadow-including ancestors matches".
    assert_eq!(ids(":host-context(.top)"), ["a"]);
    assert_eq!(ids(":host-context(x-a:first-child)"), ["a"]);
    assert!(ids(":host-context(p)").is_empty());
    assert!(ids(":host-context(#a2)").is_empty());
    let inner = |s: &str| self::ids(&p.t, p.c, s, Scope::None);
    assert_eq!(inner(":host-context(.top) u"), ["u1", "u2"]);
    assert_eq!(inner(":host-context(.host)"), ["c"]);
    // Shadow-including ancestors: not the siblings on the way.
    assert!(inner(":host-context(.in)").is_empty());
    // Each session has one host.
    assert_eq!(inner(":host"), ["c"]);
    assert!(inner(":host(x-a)").is_empty());
}

/// The default namespace doesn't keep the host from matching (selectors-4,
/// "Featureless Elements"), but applies to the argument of `:host()`, where
/// the host is an element in a namespace: also inside `:is()`, whose
/// exception is for its own subject only (4.2).
#[test]
fn default_namespace_and_the_host() {
    let p = page();
    let mut ns = Namespaces::new();
    ns.set_default("urn:x");
    let cx = MatchContext::new();
    for (s, want) in [
        (":host", true),
        (":is(:host)", true),
        ("*|*:host", false),
        (":host(.host)", false),
        (":host(*|*.host)", true),
        (":host(:is(.host))", false),
        (":host(*|*:is(.host))", true),
        (":is(:host(.host))", false),
        (":is(:host(*|*.host))", true),
    ] {
        let list = optimal_selectors::parse_selector(s, &ns).unwrap();
        let session = MatchSession::in_shadow_tree(&cx, El::new(&p.t, p.a));
        assert_eq!(session.matches(&list, &El::new(&p.t, p.a)), want, "{s}");
    }
}

#[test]
fn scope_in_a_shadow_tree() {
    let p = page();
    let host = El::new(&p.t, p.a);
    let root = Scope::Root {
        first_child: p
            .t
            .first_element_child(p.t.shadow_roots[&p.a])
            .map(|n| El::new(&p.t, n)),
    };
    let ids = |s: &str, scope: Scope<El<'_>>| {
        let list = sel(s);
        let cx = MatchContext {
            scope,
            ..MatchContext::new()
        };
        let session = session(&p.t, Some(p.a), &cx);
        std::iter::once(p.a)
            .chain(p.t.subtree(p.t.shadow_roots[&p.a]))
            .filter(|&n| p.t.is_element(n) && session.matches(&list, &El::new(&p.t, n)))
            .map(|n| p.t.attr(n, "", "id").unwrap().to_string())
            .collect::<Vec<_>>()
    };
    // With no scoping root, only the :host family matches the host.
    assert!(ids(":scope", Scope::None).is_empty());
    assert!(ids(":scope > *", Scope::None).is_empty());
    assert!(ids("& > *", Scope::None).is_empty());
    // The shadow root as the scoping root (querySelector() on it), and the
    // host itself as one (@scope (:host)), are where the host stands.
    for scope in [root, Scope::Element(host)] {
        assert_eq!(ids(":scope > *", scope.clone()), ["d", "c"]);
        assert_eq!(ids("& > *", scope.clone()), ["d", "c"]);
        assert_eq!(ids(":scope:host", scope), ["a"]);
    }
    // An element of the shadow tree as the scoping root.
    let d = El::new(&p.t, p.t.by_id(p.t.shadow_roots[&p.a], "d").unwrap());
    assert_eq!(ids(":scope > *", Scope::Element(d)), ["s0", "s1"]);
    assert_eq!(ids(":host > :scope", Scope::Element(d)), ["d"]);
    // querySelectorAll() on it sees the host above it.
    let cx = MatchContext {
        scope: Scope::Element(d),
        ..MatchContext::new()
    };
    let list = sel(":host slot");
    let found = MatchSession::in_shadow_tree(&cx, host).query_all(&list);
    assert_eq!(found.len(), 2);
}

#[test]
fn nesting_reaches_the_host() {
    let p = page();
    let parent = sel(":host, .in");
    let nesting = [&parent];
    let cx = MatchContext {
        nesting: &nesting,
        ..MatchContext::new()
    };
    let session = session(&p.t, Some(p.a), &cx);
    let hits = |list: &SelectorList| -> Vec<&str> {
        // A session of its own: the lists don't live as long as `session`.
        let session = MatchSession::in_shadow_tree(&cx, El::new(&p.t, p.a));
        std::iter::once(p.a)
            .chain(p.t.subtree(p.t.shadow_roots[&p.a]))
            .filter(|&n| p.t.is_element(n) && session.matches(list, &El::new(&p.t, n)))
            .map(|n| p.t.attr(n, "", "id").unwrap())
            .collect()
    };
    assert_eq!(hits(&sel("&")), ["a", "d"]);
    assert_eq!(hits(&sel("& > *")), ["d", "s0", "s1", "c"]);
    // & is :is(:host, .in): allowed to match the host, with others that are.
    assert_eq!(hits(&sel("&:host")), ["a"]);
    assert!(hits(&sel("&.host")).is_empty());
    // A parent selector that isn't allowed to match it.
    let other = sel(".host");
    let list = sel("&");
    assert!(!session.matches_nested(&list, &[&other], &El::new(&p.t, p.a)));
}

#[test]
fn has_slotted() {
    let p = page();
    let ids = |host, s: &str| ids(&p.t, host, s, Scope::None);
    // s0 has p1, s1 has p2. s2 and s3 aren't assigned anything: s2 shows its
    // own fallback content, which doesn't count.
    assert_eq!(ids(p.a, ":has-slotted"), ["s0", "s1"]);
    // #in is assigned em#e (s2 and s3 have names, which are slot elements'
    // `name`, not `slot`, so they are assigned to it too).
    assert_eq!(ids(p.c, ":has-slotted"), ["in"]);

    // A slot assigned only empty slots holds nothing "after flattening";
    // with a text node in one, it holds something.
    let mut t = Tree::new(true);
    let outer = add(&mut t, 0, "x-a", "outer", &[]);
    let root = t.attach_shadow(outer);
    let host = add(&mut t, root, "x-b", "host", &[]);
    let passed = add(&mut t, host, "slot", "passed", &[]);
    let inner = t.attach_shadow(host);
    add(&mut t, inner, "slot", "s", &[]);
    assert!(self::ids(&t, host, ":has-slotted", Scope::None).is_empty());
    let text = t.create(Kind::Text("".into()));
    t.append(passed, text);
    assert_eq!(self::ids(&t, host, ":has-slotted", Scope::None), ["s"]);

    // A slot element in a document isn't a slot of a shadow tree.
    let mut t = Tree::new(true);
    let r = add(&mut t, 0, "html", "r", &[]);
    let s = add(&mut t, r, "slot", "s", &[]);
    add(&mut t, s, "p", "p", &[]);
    let cx = MatchContext::new();
    let list = sel(":has-slotted");
    assert!(!optimal_selectors::matches(&list, &El::new(&t, s), &cx));
}

#[test]
fn slotted_represents_what_a_slot_is_assigned() {
    let p = page();
    let of = |host, s: &str| represents(&p.t, host, s);
    // "The elements assigned, after flattening, to a slot."
    assert_eq!(of(Some(p.a), "::slotted(*)"), ["p1", "p2"]);
    // What comes before it matches the slot.
    assert_eq!(of(Some(p.a), "slot[name]::slotted(*)"), ["p2"]);
    assert_eq!(of(Some(p.a), ":host > .in > #s0::slotted(*)"), ["p1"]);
    assert_eq!(of(Some(p.a), ".in ::slotted(p)"), ["p1", "p2"]);
    assert!(of(Some(p.a), ".top ::slotted(p)").is_empty());
    assert!(of(Some(p.a), ".in::slotted(p)").is_empty());
    // The argument sees the element in its own tree.
    assert_eq!(of(Some(p.a), "::slotted(:first-child)"), ["p1"]);
    assert_eq!(of(Some(p.a), "::slotted(:nth-child(2 of p))"), ["p2"]);
    assert!(of(Some(p.a), "::slotted(b)").is_empty());
    assert!(of(Some(p.a), "::slotted(:is(:host, .in, div))").is_empty());
    // Slots are replaced by what they hold: #in is assigned s2, s3 and e,
    // so it holds f (s2's fallback content) and e.
    assert_eq!(of(Some(p.c), "::slotted(*)"), ["f", "e"]);
    assert!(of(Some(p.c), "::slotted(slot)").is_empty());
    assert_eq!(of(Some(p.c), "#in::slotted(#f)"), ["f"]);
    // Not for s2 itself: fallback content isn't assigned.
    assert!(of(Some(p.a), "::slotted(i)").is_empty());
    // A document has no slots.
    assert!(of(None, "::slotted(*)").is_empty());

    // Passed on through two shadow trees: a slot of each represents it.
    let mut t = Tree::new(true);
    let outer = add(&mut t, 0, "x-a", "outer", &[]);
    add(&mut t, outer, "p", "p", &[]);
    let root = t.attach_shadow(outer);
    let host = add(&mut t, root, "x-b", "host", &[]);
    add(&mut t, host, "slot", "passed", &[]);
    let inner = t.attach_shadow(host);
    add(&mut t, inner, "slot", "last", &[]);
    assert_eq!(represents(&t, Some(outer), "#passed::slotted(p)"), ["p"]);
    assert_eq!(represents(&t, Some(host), "#last::slotted(p)"), ["p"]);
    assert!(represents(&t, Some(host), "#passed::slotted(p)").is_empty());
}

#[test]
fn part_represents_the_parts_of_a_host() {
    let p = page();
    let of = |host, s: &str| represents(&p.t, host, s);
    // #c is a part of #a.
    assert_eq!(of(None, "::part(one)"), ["c"]);
    assert_eq!(of(None, "html > x-a::part(one)"), ["c"]);
    assert!(of(None, "#a2::part(one)").is_empty());
    assert!(of(None, ".in::part(one)").is_empty());
    // Several names: the parts that have them all.
    assert_eq!(of(None, "::part(two one)"), ["c"]);
    assert!(of(None, "::part(one three)").is_empty());
    // Names are case-sensitive, and not class names or IDs.
    assert!(of(None, "::part(ONE)").is_empty());
    // The parts of #c, seen from the tree #c is in, by their own names...
    assert_eq!(of(Some(p.a), "x-b::part(x)"), ["in", "u1"]);
    assert_eq!(of(Some(p.a), "::part(y)"), ["u1", "u2"]);
    assert_eq!(of(Some(p.a), "::part(x y)"), ["u1"]);
    assert!(of(Some(p.a), "::part(z)").is_empty());
    // ... and further out only as `exportparts` forwards them: x under its
    // name, y as z.
    assert_eq!(of(None, "#a::part(x)"), ["in", "u1"]);
    assert_eq!(of(None, "#a::part(z)"), ["u1", "u2"]);
    assert_eq!(of(None, "#a::part(x z)"), ["u1"]);
    assert!(of(None, "::part(y)").is_empty());
    // Not from the tree they are in, but for :host::part().
    assert!(of(Some(p.c), "::part(x)").is_empty());
    assert_eq!(of(Some(p.c), ":host::part(x)"), ["in", "u1"]);
    assert_eq!(of(Some(p.a), ":host::part(one)"), ["c"]);
    assert_eq!(of(Some(p.a), ":host(.host)::part(z)"), ["u1", "u2"]);
    assert!(of(Some(p.a), "x-a::part(one)").is_empty());
}

#[test]
fn part_mappings_with_errors() {
    // "Rules for parsing a list of part mappings": each is `inner` or
    // `inner : outer`, with spaces allowed around both; others are skipped.
    let mut t = Tree::new(true);
    let list = " a , b:c,\td : e ,, f g, :h, i:, j:k:l, m: n o, b:q";
    let outer = add(&mut t, 0, "x-a", "outer", &[]);
    let root = t.attach_shadow(outer);
    let host = add(&mut t, root, "x-b", "host", &[("exportparts", list)]);
    let inner = t.attach_shadow(host);
    let all = "a b c d e f g h i j k l m n o q";
    for name in all.split(' ') {
        add(&mut t, inner, "p", name, &[("part", name)]);
    }
    // outer name <- inner name
    for name in all.split(' ') {
        let want: &[&str] = match name {
            "a" => &["a"],
            "c" | "q" => &["b"],
            "e" => &["d"],
            _ => &[],
        };
        let got = represents(&t, None, &format!("::part({name})"));
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn pseudo_classes_after_slotted_and_part() {
    let p = page();
    let of = |host, s: &str| represents(&p.t, host, s);
    // Those that look at the element itself still work.
    assert_eq!(of(Some(p.a), "x-b::part(x):has-slotted"), ["in"]);
    assert_eq!(of(None, "::part(one):lang(fr)"), ["c"]);
    assert!(of(None, "::part(one):lang(en)").is_empty());
    assert_eq!(of(None, "::part(one):not(:hover)"), ["c"]);
    // css-pseudo-4 section 5: the tree-structural ones, :has(), :scope and
    // :host never match.
    for s in [
        "root",
        "empty",
        "first-child",
        "last-child",
        "only-child",
        "first-of-type",
        "last-of-type",
        "only-of-type",
        "nth-child(n)",
        "nth-last-child(n)",
        "nth-of-type(n)",
        "nth-last-of-type(n)",
        "has(*)",
        "scope",
        "host",
        "host(*)",
        "host-context(*)",
    ] {
        for (host, before) in [(None, "::part(one)"), (Some(p.a), "::slotted(p)")] {
            let src = format!("{before}:is(:{s}, :first-line)");
            let list = optimal_selectors::parse_selector(&src, &Namespaces::new());
            assert!(list.is_ok(), "{src}");
            assert!(of(host, &src).is_empty(), "{src}");
        }
    }
    // A pseudo-element of the pseudo-element is no element.
    assert!(of(None, "::part(one)::before").is_empty());
    assert!(of(Some(p.a), "::slotted(p)::after").is_empty());
    assert!(of(None, "x-a::before").is_empty());
    assert!(of(None, "x-a").is_empty());
}

#[test]
fn element_matches_never_sees_slotted_or_part() {
    let p = page();
    for (host, s) in [
        (Some(p.a), "::slotted(*)"),
        (Some(p.a), "::part(x)"),
        (None, "::part(one)"),
        (Some(p.a), ":is(::slotted(*))"),
    ] {
        let list = sel(s);
        let cx = MatchContext::new();
        let session = session(&p.t, host, &cx);
        for n in 0..p.t.nodes.len() {
            if p.t.is_element(n) {
                assert!(!session.matches(&list, &El::new(&p.t, n)), "{s} {n}");
            }
        }
    }
}

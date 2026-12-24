//! A literal model of selector matching, for the differential tests: the
//! recursive definitions of selectors-4 section 17 and the pseudo-class
//! sections, read as directly as possible, on [`Tree`] node indices. Slow
//! (it tries every candidate and every element of the tree for `:has()`),
//! and only for small trees.
//!
//! It shares the parsed form with the crate (parsing is checked against its
//! own model), and `:lang()` range matching (checked by hand-worked tests),
//! and nothing else.

use super::tree::{HTML, Kind, Tree};
use optimal_selectors::{
    AttrCase, AttrMatcher, Combinator, Forgiving, ForgivingItem, Namespace, PseudoClass,
    PseudoClassKeyword as K, PseudoElement, RelativeSelector, Selector, SelectorList, Simple, Unit,
    lang_matches,
};
use std::collections::{HashMap, HashSet};

/// The scoping root: none, an element, or the tree's root node (virtual).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RefScope {
    None,
    Element(usize),
    Root(usize),
}

/// How the elements are seen (see `View` in the crate).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RefView {
    /// In the tree of the selectors.
    Tree,
    /// From inside `:host()`, `:host-context()` or `::slotted()`: an element
    /// like any other, which isn't a shadow host.
    Light,
    /// By the pseudo-classes after `::slotted()` or `::part()`.
    Pseudo,
}

pub struct Model<'t> {
    pub t: &'t Tree,
    /// The host of the shadow tree the selectors are in.
    pub host: Option<usize>,
    pub view: RefView,
    pub scope: RefScope,
    pub quirks: bool,
    pub nesting: Vec<SelectorList>,
}

/// The featureless root of the tree: a virtual scoping root, or the shadow
/// host seen from its shadow tree.
pub const VIRTUAL: usize = usize::MAX;

impl Model<'_> {
    /// The shadow host, where the selectors can see it as one.
    fn host(&self) -> Option<usize> {
        self.host.filter(|_| self.view == RefView::Tree)
    }

    /// The parent for matching: the parent element, or the virtual root
    /// when the parent is the scoping root or the shadow root, and not an
    /// element.
    fn parent(&self, n: usize) -> Option<usize> {
        if n == VIRTUAL {
            return None;
        }
        let p = self.t.nodes[n].parent?;
        if self.t.is_element(p) {
            return Some(p);
        }
        let shadow_root = self.host().map(|h| self.t.shadow_roots[&h]);
        (self.scope == RefScope::Root(p) || shadow_root == Some(p)).then_some(VIRTUAL)
    }

    fn element_siblings(&self, n: usize) -> Vec<usize> {
        match self.t.nodes[n].parent {
            Some(p) => self.t.nodes[p]
                .children
                .iter()
                .copied()
                .filter(|&c| self.t.is_element(c))
                .collect(),
            None => vec![n],
        }
    }

    /// Elements before `n` among its siblings, nearest first.
    fn preceding(&self, n: usize) -> Vec<usize> {
        if n == VIRTUAL {
            return vec![];
        }
        let s = self.element_siblings(n);
        let i = s.iter().position(|&x| x == n).unwrap();
        s[..i].iter().rev().copied().collect()
    }

    fn following(&self, n: usize) -> Vec<usize> {
        if n == VIRTUAL {
            return vec![];
        }
        let s = self.element_siblings(n);
        let i = s.iter().position(|&x| x == n).unwrap();
        s[i + 1..].to_vec()
    }

    fn ancestors(&self, n: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut c = self.parent(n);
        while let Some(p) = c {
            out.push(p);
            c = self.parent(p);
        }
        out
    }

    /// The elements `x` with `a c x`.
    fn related(&self, a: usize, c: Combinator, x: usize) -> bool {
        match c {
            Combinator::Descendant => self.ancestors(x).contains(&a),
            Combinator::Child => self.parent(x) == Some(a),
            Combinator::NextSibling => self.preceding(x).first() == Some(&a),
            Combinator::SubsequentSibling => self.preceding(x).contains(&a),
        }
    }

    pub fn list(&self, l: &SelectorList, n: usize) -> bool {
        l.0.iter().any(|s| self.complex(s, n, None))
    }

    /// The units of `s` up to and including `upto`, with their
    /// combinators: matched recursively, the rightmost first.
    fn complex(&self, s: &Selector, n: usize, anchor: Option<(usize, Combinator)>) -> bool {
        self.upto(s, s.rest.len(), n, anchor)
    }

    fn upto(&self, s: &Selector, i: usize, n: usize, anchor: Option<(usize, Combinator)>) -> bool {
        let unit = if i == 0 { &s.first } else { &s.rest[i - 1].1 };
        if !self.unit(unit, n) {
            return false;
        }
        if i == 0 {
            return anchor.is_none_or(|(a, c)| self.related(a, c, n));
        }
        let c = s.rest[i - 1].0;
        let candidates: Vec<usize> = match c {
            Combinator::Descendant => self.ancestors(n),
            Combinator::Child => self.parent(n).into_iter().collect(),
            Combinator::NextSibling => self.preceding(n).into_iter().take(1).collect(),
            Combinator::SubsequentSibling => self.preceding(n),
        };
        candidates
            .into_iter()
            .any(|x| self.upto(s, i - 1, x, anchor))
    }

    fn unit(&self, u: &Unit, n: usize) -> bool {
        if !u.pseudos.is_empty() {
            return false;
        }
        if n == VIRTUAL {
            return self.allowed(&u.compound) && u.compound.iter().all(|s| self.on_virtual(s));
        }
        u.compound.iter().all(|s| self.simple(s, n))
    }

    /// Whether a compound selector is allowed to match the featureless root:
    /// every simple selector must be, and one of them must not be `:has()`.
    fn allowed(&self, compound: &[Simple]) -> bool {
        compound.iter().all(|s| self.simple_allowed(s))
            && compound.iter().any(|s| {
                !matches!(
                    s,
                    Simple::PseudoClass(PseudoClass::Has(_)) | Simple::DefaultNamespace(_)
                )
            })
    }

    /// A complex selector is allowed to match what its last compound
    /// selector is allowed to.
    fn complex_allowed(&self, s: &Selector) -> bool {
        let subject = s.rest.last().map_or(&s.first, |(_, u)| u);
        subject.pseudos.is_empty() && self.allowed(&subject.compound)
    }

    fn simple_allowed(&self, s: &Simple) -> bool {
        match s {
            Simple::DefaultNamespace(_) => true,
            Simple::PseudoClass(pc) => match pc {
                PseudoClass::Keyword(K::Scope) => self.virtual_is_scope(),
                PseudoClass::Keyword(K::Host)
                | PseudoClass::Host(_)
                | PseudoClass::HostContext(_) => self.host().is_some(),
                PseudoClass::Has(_) => true,
                PseudoClass::Is(f) | PseudoClass::Where(f) => {
                    f.0.iter()
                        .any(|i| matches!(i, ForgivingItem::Valid(s) if self.complex_allowed(s)))
                }
                PseudoClass::Not(l) => l.0.iter().any(|s| self.complex_allowed(s)),
                _ => false,
            },
            Simple::Nesting => match self.nesting.split_last() {
                None => self.virtual_is_scope(),
                Some((last, outer)) => {
                    let outer = self.outer(outer);
                    last.0.iter().any(|s| outer.complex_allowed(s))
                }
            },
            _ => false,
        }
    }

    fn virtual_is_scope(&self) -> bool {
        match self.scope {
            RefScope::None => false,
            RefScope::Element(e) => self.host() == Some(e),
            RefScope::Root(_) => true,
        }
    }

    /// Whether `s`, which is allowed to, matches the featureless root. A
    /// selector in an argument that isn't allowed to match doesn't.
    fn on_virtual(&self, s: &Simple) -> bool {
        match s {
            Simple::DefaultNamespace(_) => true,
            Simple::Nesting => match self.nesting.split_last() {
                None => true,
                Some((last, outer)) => self.outer(outer).list(last, VIRTUAL),
            },
            Simple::PseudoClass(pc) => match pc {
                PseudoClass::Keyword(K::Scope | K::Host) => true,
                PseudoClass::Host(arg) => self.light(arg, self.host().unwrap()),
                PseudoClass::HostContext(arg) => {
                    let mut at = self.host();
                    while let Some(n) = at {
                        if self.light(arg, n) {
                            return true;
                        }
                        // The shadow-including parent that is an element.
                        at = self.t.nodes[n].parent.and_then(|p| {
                            match self.t.shadow_hosts.get(&p) {
                                Some(&h) => Some(h),
                                None => self.t.is_element(p).then_some(p),
                            }
                        });
                    }
                    false
                }
                PseudoClass::Is(f) | PseudoClass::Where(f) => self.forgiving(f, VIRTUAL),
                PseudoClass::Not(l) => !self.list(l, VIRTUAL),
                PseudoClass::Has(r) => self.has(r, VIRTUAL),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        }
    }

    fn with(&self, view: RefView, nesting: &[SelectorList]) -> Model<'_> {
        Model {
            view,
            nesting: nesting.to_vec(),
            ..*self
        }
    }

    fn light(&self, compound: &[Simple], n: usize) -> bool {
        let light = self.with(RefView::Light, &self.nesting);
        compound.iter().all(|s| light.simple(s, n))
    }

    fn outer(&self, outer: &[SelectorList]) -> Model<'_> {
        self.with(self.view, outer)
    }

    /// Whether `n` is represented by a `::slotted()` or `::part()` that a
    /// selector of `l` ends with.
    pub fn slotted_or_part(&self, l: &SelectorList, n: usize) -> bool {
        l.0.iter().any(|sel| {
            let mut originating = sel.clone();
            let subject = originating
                .rest
                .last_mut()
                .map_or(&mut originating.first, |(_, u)| u);
            if subject.pseudos.len() != 1 {
                return false;
            }
            let pseudo = subject.pseudos.pop().unwrap();
            let represents = match &pseudo.element {
                // The elements assigned, after flattening, to a slot that
                // the selector before the pseudo-element matches.
                PseudoElement::Slotted(arg) => {
                    let root = self.t.shadow_roots[&self.host().unwrap()];
                    self.t.subtree(root).into_iter().any(|slot| {
                        self.t.is_shadow_slot(slot)
                            && !self.t.slottables(slot).is_empty()
                            && self.t.flattened_slottables(slot).contains(&n)
                            && self.light(arg, n)
                            && self.complex(&originating, slot, None)
                    })
                }
                PseudoElement::Part(names) => {
                    let root = self.host().map_or(0, |h| self.t.shadow_roots[&h]);
                    self.t.shadow_roots.keys().any(|&h| {
                        let at = if self.host() == Some(h) {
                            VIRTUAL
                        } else if self.t.root_of(h) == root {
                            h
                        } else {
                            return false;
                        };
                        let map = self.part_element_map(h);
                        names
                            .iter()
                            .all(|name| map.get(&**name).is_some_and(|s| s.contains(&n)))
                            && self.complex(&originating, at, None)
                    })
                }
                _ => false,
            };
            let after = self.with(RefView::Pseudo, &self.nesting);
            represents && pseudo.classes.iter().all(|pc| after.pc(pc, n))
        })
    }

    /// "Calculate the part element map" of a shadow root, from its host.
    fn part_element_map(&self, host: usize) -> HashMap<String, HashSet<usize>> {
        let mut map: HashMap<String, HashSet<usize>> = HashMap::new();
        for el in self.t.subtree(self.t.shadow_roots[&host]) {
            for name in self
                .t
                .attr(el, "", "part")
                .unwrap_or("")
                .split_ascii_whitespace()
            {
                map.entry(name.into()).or_default().insert(el);
            }
            if self.t.shadow_roots.contains_key(&el) {
                let inner = self.part_element_map(el);
                for (from, to) in part_name_map(self.t.attr(el, "", "exportparts").unwrap_or("")) {
                    for &x in inner.get(&from).into_iter().flatten() {
                        map.entry(to.clone()).or_default().insert(x);
                    }
                }
            }
        }
        map
    }

    fn forgiving(&self, f: &Forgiving, n: usize) -> bool {
        f.0.iter()
            .any(|i| matches!(i, ForgivingItem::Valid(s) if self.complex(s, n, None)))
    }

    fn data(&self, n: usize) -> (&str, &str, &[super::tree::Attr]) {
        match &self.t.nodes[n].kind {
            Kind::Element { ns, local, attrs } => (ns, local, attrs),
            _ => unreachable!(),
        }
    }

    fn html(&self, n: usize) -> bool {
        self.t.html && self.data(n).0 == HTML
    }

    fn ns_ok(ns: &Namespace, url: &str) -> bool {
        match ns {
            Namespace::Any => true,
            Namespace::None => url.is_empty(),
            Namespace::Url(u) => &**u == url,
        }
    }

    fn simple(&self, s: &Simple, n: usize) -> bool {
        let (ns, local, attrs) = self.data(n);
        let same = |a: &str, b: &str| {
            if self.quirks {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        match s {
            Simple::Type {
                ns: want,
                local: name,
                ..
            } => {
                let name = if self.html(n) {
                    name.to_ascii_lowercase()
                } else {
                    name.to_string()
                };
                Self::ns_ok(want, ns) && name == local
            }
            Simple::Universal { ns: want, .. } => Self::ns_ok(want, ns),
            Simple::DefaultNamespace(want) => &**want == ns,
            Simple::Id(id) => self.t.attr(n, "", "id").is_some_and(|v| same(v, id)),
            Simple::Class(c) => self
                .t
                .attr(n, "", "class")
                .is_some_and(|v| v.split_ascii_whitespace().any(|w| same(w, c))),
            Simple::Attribute(a) => {
                let name = if self.html(n) {
                    a.local.to_ascii_lowercase()
                } else {
                    a.local.to_string()
                };
                attrs.iter().any(|at| {
                    Self::ns_ok(&a.ns, &at.ns)
                        && at.local == name
                        && match &a.test {
                            None => true,
                            Some((m, v)) => {
                                let listed = self.html(n)
                                    && at.ns.is_empty()
                                    && [
                                        "accept",
                                        "accept-charset",
                                        "align",
                                        "alink",
                                        "axis",
                                        "bgcolor",
                                        "charset",
                                        "checked",
                                        "clear",
                                        "codetype",
                                        "color",
                                        "compact",
                                        "declare",
                                        "defer",
                                        "dir",
                                        "direction",
                                        "disabled",
                                        "enctype",
                                        "face",
                                        "frame",
                                        "hreflang",
                                        "http-equiv",
                                        "lang",
                                        "language",
                                        "link",
                                        "media",
                                        "method",
                                        "multiple",
                                        "nohref",
                                        "noresize",
                                        "noshade",
                                        "nowrap",
                                        "readonly",
                                        "rel",
                                        "rev",
                                        "rules",
                                        "scope",
                                        "scrolling",
                                        "selected",
                                        "shape",
                                        "target",
                                        "text",
                                        "type",
                                        "valign",
                                        "valuetype",
                                        "vlink",
                                    ]
                                    .contains(&at.local.as_str());
                                let ci = match a.case {
                                    Some(AttrCase::Insensitive) => true,
                                    Some(AttrCase::Sensitive) => false,
                                    None => listed,
                                };
                                let (value, v) = if ci {
                                    (at.value.to_ascii_lowercase(), v.to_ascii_lowercase())
                                } else {
                                    (at.value.clone(), v.to_string())
                                };
                                match m {
                                    AttrMatcher::Equals => value == v,
                                    AttrMatcher::Includes => {
                                        value.split_ascii_whitespace().any(|w| w == v)
                                            && !v.is_empty()
                                            && !v.contains(|c: char| c.is_ascii_whitespace())
                                    }
                                    AttrMatcher::DashMatch => {
                                        value == v || value.starts_with(&format!("{v}-"))
                                    }
                                    AttrMatcher::Prefix => !v.is_empty() && value.starts_with(&v),
                                    AttrMatcher::Suffix => !v.is_empty() && value.ends_with(&v),
                                    AttrMatcher::Substring => !v.is_empty() && value.contains(&v),
                                }
                            }
                        }
                })
            }
            Simple::Nesting => match self.nesting.split_last() {
                None => self.scope_matches(n),
                Some((last, outer)) => self.outer(outer).list(last, n),
            },
            Simple::PseudoClass(pc) => self.pc(pc, n),
        }
    }

    fn scope_matches(&self, n: usize) -> bool {
        match self.scope {
            RefScope::None => self.is_root(n),
            RefScope::Element(e) => e == n,
            RefScope::Root(_) => false,
        }
    }

    fn is_root(&self, n: usize) -> bool {
        self.t.nodes[n]
            .parent
            .is_some_and(|p| matches!(self.t.nodes[p].kind, Kind::Document))
    }

    fn same_type(&self, a: usize, b: usize) -> bool {
        let (an, al, _) = self.data(a);
        let (bn, bl, _) = self.data(b);
        an == bn && al == bl
    }

    fn pc(&self, pc: &PseudoClass, n: usize) -> bool {
        // css-pseudo-4 section 5: what never matches an element-backed
        // pseudo-element.
        if self.view == RefView::Pseudo {
            let name = SelectorList(vec![Selector {
                first: Unit {
                    compound: vec![Simple::PseudoClass(pc.clone())],
                    pseudos: vec![],
                },
                rest: vec![],
            }])
            .to_string();
            let name = name.split('(').next().unwrap();
            if [
                ":root",
                ":empty",
                ":first-child",
                ":last-child",
                ":only-child",
                ":first-of-type",
                ":last-of-type",
                ":only-of-type",
                ":nth-child",
                ":nth-last-child",
                ":nth-of-type",
                ":nth-last-of-type",
                ":has",
                ":scope",
                ":host",
                ":host-context",
            ]
            .contains(&name)
            {
                return false;
            }
        }
        match pc {
            PseudoClass::Keyword(k) => match k {
                K::Root => self.is_root(n),
                K::Scope => self.scope_matches(n),
                K::Empty => self.t.nodes[n]
                    .children
                    .iter()
                    .all(|&c| match &self.t.nodes[c].kind {
                        Kind::Comment => true,
                        Kind::Text(s) => s.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r')),
                        _ => false,
                    }),
                K::FirstChild => self.preceding(n).is_empty(),
                K::LastChild => self.following(n).is_empty(),
                K::OnlyChild => self.preceding(n).is_empty() && self.following(n).is_empty(),
                K::FirstOfType => !self.preceding(n).iter().any(|&x| self.same_type(x, n)),
                K::LastOfType => !self.following(n).iter().any(|&x| self.same_type(x, n)),
                K::OnlyOfType => !self
                    .preceding(n)
                    .iter()
                    .chain(&self.following(n))
                    .any(|&x| self.same_type(x, n)),
                K::Host => false,
                K::HasSlotted => {
                    !self.t.slottables(n).is_empty() && !self.t.flattened_slottables(n).is_empty()
                }
                // The tree's own states.
                other => {
                    optimal_selectors::Element::state(&super::tree::El::new(self.t, n), *other)
                }
            },
            PseudoClass::Is(f) | PseudoClass::Where(f) => self.forgiving(f, n),
            PseudoClass::Not(l) => !self.list(l, n),
            PseudoClass::Has(r) => self.has(r, n),
            PseudoClass::NthChild(anb, of) => {
                let ok = |x: usize| of.as_ref().is_none_or(|l| self.list(l, x));
                ok(n)
                    && anb.matches(
                        1 + self.preceding(n).into_iter().filter(|&x| ok(x)).count() as u32,
                    )
            }
            PseudoClass::NthLastChild(anb, of) => {
                let ok = |x: usize| of.as_ref().is_none_or(|l| self.list(l, x));
                ok(n)
                    && anb.matches(
                        1 + self.following(n).into_iter().filter(|&x| ok(x)).count() as u32,
                    )
            }
            PseudoClass::NthOfType(anb) => anb.matches(
                1 + self
                    .preceding(n)
                    .into_iter()
                    .filter(|&x| self.same_type(x, n))
                    .count() as u32,
            ),
            PseudoClass::NthLastOfType(anb) => anb.matches(
                1 + self
                    .following(n)
                    .into_iter()
                    .filter(|&x| self.same_type(x, n))
                    .count() as u32,
            ),
            PseudoClass::Lang(ranges) => {
                optimal_selectors::Element::with_language(&super::tree::El::new(self.t, n), |tag| {
                    ranges.iter().any(|r| lang_matches(tag, r.as_bytes()))
                })
            }
            PseudoClass::Dir(d) => {
                let dir =
                    optimal_selectors::Element::directionality(&super::tree::El::new(self.t, n));
                (d.eq_ignore_ascii_case("ltr") && dir == optimal_selectors::Direction::Ltr)
                    || (d.eq_ignore_ascii_case("rtl") && dir == optimal_selectors::Direction::Rtl)
            }
            PseudoClass::State(_) | PseudoClass::Host(_) | PseudoClass::HostContext(_) => false,
        }
    }

    /// :has(): some element of the whole tree matches a relative selector
    /// absolutized with this element as its anchor.
    fn has(&self, rel: &[RelativeSelector], anchor: usize) -> bool {
        let all: Vec<usize> = (0..self.t.nodes.len())
            .filter(|&x| self.t.is_element(x))
            .collect();
        rel.iter().any(|r| {
            all.iter()
                .any(|&x| self.complex(&r.selector, x, Some((anchor, r.combinator))))
        })
    }
}

/// "Rules for parsing a list of part mappings": (inner, outer) names.
fn part_name_map(list: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for mapping in list.split(',') {
        let parts: Vec<Vec<&str>> = mapping
            .split(':')
            .map(|p| p.split_ascii_whitespace().collect())
            .collect();
        match &parts[..] {
            [a] if a.len() == 1 => out.push((a[0].into(), a[0].into())),
            [a, b] if a.len() == 1 && b.len() == 1 => out.push((a[0].into(), b[0].into())),
            _ => {}
        }
    }
    out
}

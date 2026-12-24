//! Matching selectors against elements (selectors-4 section 17, "Matching
//! Selectors"), with the case-sensitivity rules of WHATWG HTML 4.16.2
//! ("Case-sensitivity of selectors").
//!
//! The tree is reached through the [`Element`] trait, so this crate does not
//! depend on a particular DOM. What the host language defines (whether a
//! link is visited, whether a control is disabled, an element's content
//! language and directionality) comes from the same trait; everything that
//! Selectors defines (structure, attributes, `:is()`, `:has()`, `:nth-*()`,
//! `:scope`, `:lang()` range matching) is done here.
//!
//! Complex selectors are matched right to left without recursion on the
//! number of compound selectors (a selector can hold any number of them), and
//! a failure says how far back the search must restart, so that a run of
//! descendant combinators costs about the depth of the tree for each one,
//! not the depth to the power of their number: when a compound selector
//! can't be found among an element's ancestors, it can't be found among the
//! ancestors of that element's descendants either.
//!
//! Within one call to [`matches()`] or [`query_all`], or one
//! [`MatchSession`], results that don't
//! depend on the subject are cached, so that matching every element of a
//! tree costs about its size, not the size times the depth or the length
//! of the sibling runs:
//! - the outcome of searching an element's ancestors (descendant
//!   combinator) or earlier siblings (subsequent-sibling combinator) for
//!   the rest of a selector, for each part of each selector;
//! - each element's index among its siblings, overall and among those of
//!   its type, and the length of both runs (`:nth-*()`, `:*-of-type`);
//! - for each `of S` argument, each sibling's index among the siblings
//!   that match `S`;
//! - for each part of each relative selector in `:has()`, whether the rest
//!   of it can be found from an element;
//! - the canonical form of each `:lang()` range and content language;
//! - whether `:host-context()` matches, the slot each assigned element ends
//!   up in, and what each shadow host's `exportparts` forwards.
//!
//! A shadow tree's own selectors are matched by a [`MatchSession`] made with
//! [`MatchSession::in_shadow_tree`] (css-shadow-1). There the shadow host
//! stands in for the shadow root, as the featureless parent of the tree's
//! top elements: only `:host`, `:host()`, `:host-context()`, and `:has()`
//! and the logical combinations with them, match it. (selectors-4 8.4 also
//! makes `:scope` with no scoping root equivalent to `:host`; css-shadow-1's
//! list leaves it out, and so do web-platform-tests, which are followed.)
//!
//! A selector whose subject is a pseudo-element never matches an element
//! ("match a selector against an element"). `::slotted()` and `::part()`
//! represent real elements of other trees, which
//! [`MatchSession::matches_slotted_or_part`] asks about. Matching other
//! pseudo-elements (also after these two, and those that `exportparts`
//! forwards) comes with the cascade.

use crate::ast::*;
use crate::lang::{Range, Tag};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// An element of the tree being matched: a cheap handle (an index, or a
/// reference), compared with `==` and hashed for identity. The tree must
/// not change during a call to [`matches()`] or [`query_all`], or a
/// [`MatchSession`].
///
/// Names and values are bytes (UTF-8, or WTF-8 for a DOM that can hold lone
/// surrogates): every comparison Selectors makes is on code points, and
/// these encodings keep code point boundaries, so comparing bytes gives the
/// same answers.
pub trait Element: Clone + Eq + Hash {
    /// The parent, if it is an element.
    fn parent_element(&self) -> Option<Self>;
    /// Whether the parent is a document (for `:root`).
    fn is_root(&self) -> bool;
    /// The previous sibling that is an element.
    fn prev_sibling_element(&self) -> Option<Self>;
    /// The next sibling that is an element.
    fn next_sibling_element(&self) -> Option<Self>;
    /// The first child that is an element.
    fn first_element_child(&self) -> Option<Self>;
    /// Whether both have a parent node, and it is the same node.
    fn same_parent(&self, other: &Self) -> bool;
    /// Calls `f` with each child that is not an element and could affect
    /// `:empty`: `Some(data)` for a text node (or another content node, such
    /// as an entity reference), `None` for any other node except comments
    /// and processing instructions, which are left out. Stops when `f`
    /// returns `true`, and returns whether it did.
    fn any_non_element_child(&self, f: impl FnMut(Option<&[u8]>) -> bool) -> bool;

    /// Whether this is an HTML element in an HTML document (the HTML
    /// case-sensitivity rules apply to it).
    fn is_html_element_in_html_document(&self) -> bool;
    /// The local name.
    fn local_name(&self) -> &[u8];
    /// The namespace URL, empty for none.
    fn namespace(&self) -> &[u8];
    /// The value of the attribute in namespace `ns` (empty for none) with
    /// local name `local`, compared exactly.
    fn attribute(&self, ns: &[u8], local: &[u8]) -> Option<&[u8]>;
    /// Calls `f` with each attribute's namespace (empty for none), local
    /// name and value, until it returns `true`; returns whether it did.
    fn any_attribute(&self, f: impl FnMut(&[u8], &[u8], &[u8]) -> bool) -> bool;
    /// The element's ID (DOM: the `id` attribute in no namespace).
    fn id(&self) -> Option<&[u8]> {
        self.attribute(b"", b"id")
    }
    /// The element's class attribute (DOM: `class` in no namespace).
    fn class_attribute(&self) -> Option<&[u8]> {
        self.attribute(b"", b"class")
    }

    /// Whether the element matches a pseudo-class that the host language
    /// defines: the dynamic, link, target, input, media, display state and
    /// `:defined` pseudo-classes. Not asked for the ones Selectors defines
    /// (`:root`, `:empty`, `:scope`, the child-indexed and typed
    /// child-indexed ones) or the shadow tree ones.
    fn state(&self, pc: PseudoClassKeyword) -> bool;
    /// The shadow host of the shadow tree this element is in, or `None` in
    /// a document or any other tree. Defaults to `None`, for a DOM without
    /// shadow trees.
    fn containing_shadow_host(&self) -> Option<Self> {
        None
    }
    /// The first element child of the element's shadow root, if it has one.
    fn first_shadow_child(&self) -> Option<Self> {
        None
    }
    /// The slot the element is assigned to (DOM: its assigned slot, whether
    /// the shadow root is open or closed).
    fn assigned_slot(&self) -> Option<Self> {
        None
    }
    /// What a slot in a shadow tree holds; `None` for any other element.
    fn slot_contents(&self) -> Option<SlotContents> {
        None
    }
    /// Whether the element's custom state set holds `name` (`:state()`).
    fn custom_state(&self, name: &str) -> bool;
    /// Calls `f` with the element's content language as a BCP 47 tag, empty
    /// when it isn't tagged (HTML: unknown).
    fn with_language<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R;
    /// The element's directionality.
    fn directionality(&self) -> Direction;
}

/// An element's directionality (`:dir()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Left to right.
    Ltr,
    /// Right to left.
    Rtl,
}

/// What a slot in a shadow tree holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotContents {
    /// No node is assigned to it, so it shows its own children.
    Fallback,
    /// Nodes are assigned to it, but they flatten to nothing: all are slots
    /// that hold nothing and have no children to fall back to.
    Empty,
    /// Nodes, text included, once its assigned nodes are flattened (DOM:
    /// "find flattened slottables").
    Slotted,
}

/// What `:scope` represents (8.4).
#[derive(Clone, Debug, PartialEq)]
pub enum Scope<E> {
    /// No scoping root: `:scope` is `:root`.
    None,
    /// This element is the scoping root.
    Element(E),
    /// A virtual scoping root: the document or document fragment at the
    /// root of a tree, which acts as the parent of its element children
    /// (those that share `first_child`'s parent). It is featureless: only `:scope`
    /// (and selectors made of it) matches it, and it can't be the subject.
    /// `first_child` is its first element child.
    Root {
        /// The first element child of the document or fragment.
        first_child: Option<E>,
    },
}

/// The inputs to matching besides the selector and the element.
#[derive(Clone, Debug)]
pub struct MatchContext<'c, E> {
    /// The scoping root.
    pub scope: Scope<E>,
    /// Whether the document is in quirks mode (IDs and classes then match
    /// ASCII case-insensitively).
    pub quirks: bool,
    /// For a nested style rule: the selectors of the rules it is nested in,
    /// outermost first, which `&` stands for. Empty outside nesting, where
    /// `&` is `:scope` (css-nesting-1).
    pub nesting: &'c [&'c SelectorList],
}

impl<E> MatchContext<'_, E> {
    /// A context with no scoping root, in no-quirks mode, outside nesting.
    pub fn new() -> Self {
        MatchContext {
            scope: Scope::None,
            quirks: false,
            nesting: &[],
        }
    }
}

impl<E> Default for MatchContext<'_, E> {
    fn default() -> Self {
        Self::new()
    }
}

/// "Match a selector against an element" (17.2): whether any selector in
/// `list` matches `element`. To match many elements, a [`MatchSession`]
/// shares the work between them.
pub fn matches<E: Element>(list: &SelectorList, element: &E, cx: &MatchContext<'_, E>) -> bool {
    MatchSession::new(cx).matches(list, element)
}

/// "Match a selector against a tree" (17.4) for a scoped selector, as the
/// DOM's `querySelectorAll()` does: the elements that are descendants of the
/// scoping root and match `list`, in tree order. The scope must be an element
/// or a virtual root.
pub fn query_all<E: Element>(list: &SelectorList, cx: &MatchContext<'_, E>) -> Vec<E> {
    MatchSession::new(cx).query_all(list)
}

/// Matching many elements in one context, with the caches described in
/// the module documentation shared between them, so that matching a whole
/// tree costs about its size. The selector lists are borrowed for the
/// session's life (the caches know them by address), and the tree must not
/// change during it.
pub struct MatchSession<'s, E> {
    cx: &'s MatchContext<'s, E>,
    /// The host of the shadow tree whose selectors are matched.
    host: Option<E>,
    caches: Caches<E>,
}

impl<'s, E: Element> MatchSession<'s, E> {
    /// A session with empty caches, for selectors that belong to a document
    /// (or any tree that isn't a shadow tree).
    pub fn new(cx: &'s MatchContext<'s, E>) -> Self {
        MatchSession {
            cx,
            host: None,
            caches: Caches::default(),
        }
    }

    /// A session with empty caches, for selectors "in the context of a
    /// shadow tree" (css-shadow-1): those of a style sheet in the shadow
    /// tree of `host`, or passed to `querySelector()` on its shadow root or
    /// an element in it (with that as the scoping root). It matches them
    /// against the elements of the shadow tree, and against `host` itself.
    pub fn in_shadow_tree(cx: &'s MatchContext<'s, E>, host: E) -> Self {
        MatchSession {
            cx,
            host: Some(host),
            caches: Caches::default(),
        }
    }

    fn matcher<'a>(&'a self, nesting: &'a [&'a SelectorList]) -> Matcher<'a, E> {
        Matcher {
            cx: self.cx,
            host: self.host.as_ref(),
            view: View::Tree,
            nesting,
            caches: &self.caches,
        }
    }

    /// Whether any selector in `list` matches `element`, as [`matches()`].
    pub fn matches(&self, list: &'s SelectorList, element: &E) -> bool {
        self.matches_nested(list, self.cx.nesting, element)
    }

    /// Whether any selector in `list` matches `element`, with `nesting` as
    /// the rules `&` stands for (outermost first) instead of the context's.
    /// This lets one session match the rules of a whole style sheet, each
    /// nested at its own place. The caches know a list by its address and
    /// the length of its nesting, so each list must be matched with the
    /// same nesting every time in a session (as each rule of a style sheet
    /// is); the lists in `nesting` must outlive the session too.
    pub fn matches_nested(
        &self,
        list: &'s SelectorList,
        nesting: &[&'s SelectorList],
        element: &E,
    ) -> bool {
        let node = if self.host.as_ref() == Some(element) {
            Node::Root
        } else {
            Node::El(element.clone())
        };
        self.matcher(nesting).list(list, &node)
    }

    /// Whether `element` is represented by a `::slotted()` or `::part()`
    /// pseudo-element that any selector in `list` ends with, with `nesting`
    /// as for [`Self::matches_nested`]. `element` is then usually in another
    /// tree than the selectors: in the tree of the shadow host or further
    /// out for `::slotted()`, in a shadow tree further in for `::part()`.
    /// Pseudo-classes after the pseudo-element (`::part(x):hover`) must match
    /// it too. A selector that goes on to another pseudo-element
    /// (`::part(x)::before`) represents no element, so it doesn't match.
    pub fn matches_slotted_or_part(
        &self,
        list: &'s SelectorList,
        nesting: &[&'s SelectorList],
        element: &E,
    ) -> bool {
        self.matcher(nesting).slotted_or_part(list, element)
    }

    /// "Match a selector against a tree", as [`query_all`].
    pub fn query_all(&self, list: &'s SelectorList) -> Vec<E> {
        let (first, stop) = match &self.cx.scope {
            Scope::Element(e) => (e.first_element_child(), Some(e)),
            Scope::Root { first_child } => (first_child.clone(), None),
            Scope::None => panic!("query_all needs a scoping root"),
        };
        let mut out = Vec::new();
        let mut next = first;
        while let Some(e) = next {
            if self.matches(list, &e) {
                out.push(e.clone());
            }
            next = following_in_subtree(&e, stop);
        }
        out
    }
}

/// The element after `e` in tree order, staying inside `root`'s subtree
/// (`None` for the whole tree).
fn following_in_subtree<E: Element>(e: &E, root: Option<&E>) -> Option<E> {
    if let Some(c) = e.first_element_child() {
        return Some(c);
    }
    let mut cur = e.clone();
    loop {
        if root == Some(&cur) {
            return None;
        }
        if let Some(s) = cur.next_sibling_element() {
            return Some(s);
        }
        cur = cur.parent_element()?;
        if root == Some(&cur) {
            return None;
        }
    }
}

/// An element, or the featureless root above the tree's top elements: the
/// virtual scoping root, the shadow host seen from its shadow tree, or both
/// at once (the shadow root as the scoping root).
#[derive(Clone, Debug, PartialEq)]
enum Node<E> {
    El(E),
    Root,
}

/// How a selector sees the elements it is matched against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum View {
    /// As elements of the session's tree, with its shadow host as the root.
    Tree,
    /// As elements of the tree they are in, from inside `:host()`,
    /// `:host-context()` or `::slotted()`: nothing is a shadow host.
    Light,
    /// As the pseudo-element that represents them, from the pseudo-classes
    /// after `::slotted()` or `::part()`: tree structure, `:has()`,
    /// `:scope` and the `:host` family never match (css-pseudo-4 section
    /// 5), and there are no parents or siblings.
    Pseudo,
}

/// The outcome of matching part of a complex selector. A failure says
/// where the search may continue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Res {
    Matched,
    /// The compound selector failed at this element only: an earlier
    /// sibling or further ancestor may still do.
    Local,
    /// No later sibling candidate can match either; only trying another
    /// element for the nearest descendant combinator to the right can help.
    RestartDescendant,
    /// Nothing can match for this subject.
    Global,
}

struct Matcher<'c, E> {
    cx: &'c MatchContext<'c, E>,
    host: Option<&'c E>,
    view: View,
    /// The rules `&` stands for at this point (a suffix of cx.nesting is
    /// dropped as `&` is followed outwards).
    nesting: &'c [&'c SelectorList],
    caches: &'c Caches<E>,
}

/// Where a selector sits during one call: its address (the selectors are
/// borrowed for the whole call, so no two share one), how many nesting
/// rules `&` can still stand for, and the view (`&` can reach one selector
/// in several), which is all its matching depends on besides the element.
type SelKey = (usize, usize, View);

/// An element's 1-based index among the siblings that match an `of S`
/// argument, and how many match; `None` if it doesn't match.
type OfIndex = Option<(u32, u32)>;

/// An element's place among its siblings: 1-based indices from the start,
/// and the run lengths, overall and among the siblings of its type.
#[derive(Clone, Copy, Debug)]
struct Position {
    index: u32,
    count: u32,
    type_index: u32,
    type_count: u32,
}

/// A search of `:has()`: the relative selector, the unit it looks for, and
/// the element it starts from (`None` for the virtual root).
type HasKey<E> = (SelKey, usize, Option<E>);

/// Inner part names -> the outer names they are forwarded under.
type PartNames = HashMap<Vec<u8>, Vec<Vec<u8>>>;

/// The caches of one call (see the module documentation). Each holds
/// results that depend only on the tree and the selector, never on the
/// subject being matched.
struct Caches<E> {
    /// (selector, unit i, element) -> the result of the search that starts
    /// at the element where unit i matched and looks through its ancestors
    /// or earlier siblings (the combinator left of unit i) for the rest.
    search: RefCell<HashMap<(SelKey, usize, E), Res>>,
    position: RefCell<HashMap<E, Position>>,
    /// (`of S` list, element) -> its index from the start and the count
    /// among the siblings matching `S`, or `None` if it doesn't match.
    of: RefCell<HashMap<(SelKey, E), OfIndex>>,
    /// Whether a search of `:has()` succeeds (see `Matcher::leads_to`).
    has: RefCell<HashMap<HasKey<E>, bool>>,
    /// `:host-context()` argument -> whether it matches for the session's
    /// host.
    host_context: RefCell<HashMap<SelKey, bool>>,
    /// An element, or a slot that is passed on the way out from it -> the
    /// slot of the session's shadow tree it ends up in (see
    /// `Matcher::slot_for`).
    slot: RefCell<HashMap<E, Option<E>>>,
    /// Shadow host -> the outer names it gives each part name (its
    /// `exportparts`).
    forwards: RefCell<HashMap<E, PartNames>>,
    /// `:lang()` argument (by address) -> its ranges, canonicalized.
    ranges: RefCell<HashMap<usize, Vec<Range>>>,
    /// Content language -> its canonical form.
    tags: RefCell<HashMap<Box<[u8]>, Tag>>,
}

impl<E> Default for Caches<E> {
    fn default() -> Self {
        Caches {
            search: RefCell::default(),
            position: RefCell::default(),
            of: RefCell::default(),
            has: RefCell::default(),
            host_context: RefCell::default(),
            slot: RefCell::default(),
            forwards: RefCell::default(),
            ranges: RefCell::default(),
            tags: RefCell::default(),
        }
    }
}

/// The elements in `e`'s run of siblings, in tree order.
fn sibling_run<E: Element>(e: &E) -> Vec<E> {
    let mut first = e.clone();
    while let Some(p) = first.prev_sibling_element() {
        first = p;
    }
    let mut run = vec![first];
    while let Some(n) = run.last().and_then(E::next_sibling_element) {
        run.push(n);
    }
    run
}

/// Selectors white space (selectors-4 section 3, "Characters and case
/// sensitivity"): also the DOM's ASCII whitespace.
fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// Attributes whose values HTML compares ASCII case-insensitively on HTML
/// elements in HTML documents (HTML 4.16.2). Applied to attributes in no
/// namespace: the list names HTML's own attributes, which have none.
const CASE_INSENSITIVE_VALUES: &[&str] = &[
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
];

/// `sel`, ASCII-lowercased, is identical to `name`.
fn eq_lowered(sel: &[u8], name: &[u8]) -> bool {
    sel.len() == name.len()
        && sel
            .iter()
            .zip(name)
            .all(|(s, n)| s.to_ascii_lowercase() == *n)
}

fn eq(a: &[u8], b: &[u8], ascii_ci: bool) -> bool {
    if ascii_ci {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// What a selector list gives when some of its selectors aren't allowed to
/// match, which are `None` (selectors-4, "Featureless Elements"): `None` if
/// none is, otherwise whether any matches.
fn any_allowed(results: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut out = None;
    for r in results {
        if r == Some(true) {
            return r;
        }
        out = out.or(r);
    }
    out
}

impl<'c, E: Element> Matcher<'c, E> {
    fn key<T>(&self, selector: &T) -> SelKey {
        (
            std::ptr::from_ref(selector) as usize,
            self.nesting.len(),
            self.view,
        )
    }

    fn with_view(&self, view: View) -> Self {
        Matcher { view, ..*self }
    }

    /// The matcher for the rule that `&` stands for, and its selectors;
    /// `None` outside nesting.
    fn nesting_parent(&self) -> Option<(Self, &'c SelectorList)> {
        let (last, outer) = self.nesting.split_last()?;
        let outer = Matcher {
            nesting: outer,
            ..*self
        };
        Some((outer, last))
    }

    /// The shadow host that stands in for the root of the tree.
    fn shadow_host(&self) -> Option<&'c E> {
        self.host.filter(|_| self.view == View::Tree)
    }

    fn list(&self, list: &SelectorList, node: &Node<E>) -> bool {
        list.0.iter().any(|s| self.complex(s, node) == Res::Matched)
    }

    fn parent(&self, n: &Node<E>) -> Option<Node<E>> {
        let Node::El(e) = n else { return None };
        if self.view == View::Pseudo {
            return None;
        }
        if let Some(p) = e.parent_element() {
            return Some(Node::El(p));
        }
        // A child of the virtual root or of the shadow root, if that is
        // what the selector sees as its root.
        let under_scope = matches!(
            &self.cx.scope,
            Scope::Root { first_child: Some(f) } if f.same_parent(e)
        );
        let under_host = self.shadow_host().is_some()
            && e.containing_shadow_host().as_ref() == self.shadow_host();
        (under_scope || under_host).then_some(Node::Root)
    }

    fn prev_sibling(&self, n: &Node<E>) -> Option<Node<E>> {
        match n {
            Node::El(e) if self.view != View::Pseudo => e.prev_sibling_element().map(Node::El),
            _ => None,
        }
    }

    /// Match the complex selector `sel` with its subject at `node` ("match
    /// a complex selector against an element", 17.2), right to left.
    fn complex(&self, sel: &Selector, node: &Node<E>) -> Res {
        if !self.unit(sel.rest.last().map_or(&sel.first, |(_, u)| u), node) {
            Res::Local
        } else if sel.rest.is_empty() {
            Res::Matched
        } else {
            self.leftwards(sel, node)
        }
    }

    /// The rest of `sel`, to the left of its subject, which matched at
    /// `node`; there must be a rest.
    fn leftwards(&self, sel: &Selector, node: &Node<E>) -> Res {
        let comb = |i: usize| sel.rest[i - 1].0;
        let unit = |i: usize| match i {
            0 => &sel.first,
            _ => &sel.rest[i - 1].1,
        };
        // Matching unit i at n: `None` if it matches and there is more to
        // match to its left.
        let at = |i: usize, n: &Node<E>| -> Option<bool> {
            if !self.unit(unit(i), n) {
                return Some(false);
            }
            (i == 0).then_some(true)
        };
        let top = sel.rest.len();
        // Searches that walk (descendant and subsequent-sibling
        // combinators) are cached by the element they start from.
        let key = self.key(sel);
        let cached = |i: usize| {
            matches!(
                comb(i),
                Combinator::Descendant | Combinator::SubsequentSibling
            )
        };
        let lookup = |i: usize, n: &Node<E>| match n {
            Node::El(e) if cached(i) => self
                .caches
                .search
                .borrow()
                .get(&(key, i, e.clone()))
                .copied(),
            _ => None,
        };
        if let Some(r) = lookup(top, node) {
            return r;
        }
        // stack[k] = (index of a unit that matched, the element it is now
        // searching from for the unit to its left, the elements it has
        // searched from, all of which share its result).
        let mut stack: Vec<(usize, Node<E>, Vec<E>)> = vec![(top, node.clone(), Vec::new())];
        // The result handed back to the frame on top of the stack.
        let mut back: Option<Res> = None;
        while let Some((i, cur, from)) = stack.last_mut() {
            let i = *i;
            let c = comb(i);
            if let Some(r) = back.take() {
                let out = match (r, c) {
                    (Res::Matched | Res::Global, _) | (_, Combinator::NextSibling) => Some(r),
                    (_, Combinator::Child) => Some(Res::RestartDescendant),
                    (Res::RestartDescendant, Combinator::SubsequentSibling) => Some(r),
                    // The search goes on from `cur`, as a search started
                    // there would.
                    _ => lookup(i, cur),
                };
                if let Some(out) = out {
                    self.finish(key, i, from, cached(i), out);
                    stack.pop();
                    back = Some(out);
                    continue;
                }
            }
            if cached(i)
                && let Node::El(e) = &*cur
            {
                from.push(e.clone());
            }
            let next = match c {
                Combinator::Descendant | Combinator::Child => self.parent(cur),
                Combinator::NextSibling | Combinator::SubsequentSibling => self.prev_sibling(cur),
            };
            let Some(next) = next else {
                let out = match c {
                    Combinator::Descendant | Combinator::Child => Res::Global,
                    _ => Res::RestartDescendant,
                };
                self.finish(key, i, from, cached(i), out);
                back = Some(out);
                stack.pop();
                continue;
            };
            *cur = next.clone();
            let j = i - 1;
            match at(j, &next) {
                Some(true) => back = Some(Res::Matched),
                Some(false) => back = Some(Res::Local),
                None => match lookup(j, &next) {
                    Some(r) => back = Some(r),
                    None => stack.push((j, next, Vec::new())),
                },
            }
        }
        back.expect("the stack empties only with a result")
    }

    /// Record a finished search's result for every element it searched
    /// from.
    fn finish(&self, key: SelKey, i: usize, from: &mut Vec<E>, cached: bool, r: Res) {
        if cached {
            let mut search = self.caches.search.borrow_mut();
            for e in from.drain(..) {
                search.insert((key, i, e), r);
            }
        }
    }

    /// A `<complex-selector-unit>`: the compound selector, and no
    /// pseudo-elements (an element is never a pseudo-element).
    fn unit(&self, unit: &Unit, node: &Node<E>) -> bool {
        if !unit.pseudos.is_empty() {
            return false;
        }
        match node {
            Node::El(e) => self.compound(&unit.compound, e),
            Node::Root => self.compound_on_root(&unit.compound) == Some(true),
        }
    }

    /// A compound selector against the featureless root (selectors-4,
    /// "Featureless Elements"): `None` if it isn't allowed to match, which
    /// takes every simple selector being allowed to, and one that isn't
    /// `:has()`.
    fn compound_on_root(&self, compound: &[Simple]) -> Option<bool> {
        let mut out = true;
        let mut only_has = true;
        for s in compound {
            if let Simple::DefaultNamespace(_) = s {
                // "The default namespace does not prevent the match."
                continue;
            }
            out &= self.simple_on_root(s)?;
            only_has &= matches!(s, Simple::PseudoClass(PseudoClass::Has(_)));
        }
        (!only_has).then_some(out)
    }

    /// A complex selector with the featureless root as its subject: allowed
    /// to match if its last compound selector is. Nothing is above or
    /// beside the root, so only a lone compound selector matches.
    fn complex_on_root(&self, sel: &Selector) -> Option<bool> {
        let subject = sel.rest.last().map_or(&sel.first, |(_, u)| u);
        if !subject.pseudos.is_empty() {
            return None;
        }
        Some(self.compound_on_root(&subject.compound)? && sel.rest.is_empty())
    }

    fn list_on_root(&self, list: &SelectorList) -> Option<bool> {
        any_allowed(list.0.iter().map(|s| self.complex_on_root(s)))
    }

    /// A simple selector against the featureless root: `None` if it isn't
    /// allowed to match it.
    fn simple_on_root(&self, s: &Simple) -> Option<bool> {
        let pc = match s {
            Simple::Nesting => {
                return match self.nesting_parent() {
                    Some((outer, list)) => outer.list_on_root(list),
                    None => self.root_is_scope().then_some(true),
                };
            }
            Simple::PseudoClass(pc) => pc,
            _ => return None,
        };
        match pc {
            PseudoClass::Keyword(PseudoClassKeyword::Scope) => self.root_is_scope().then_some(true),
            PseudoClass::Keyword(PseudoClassKeyword::Host) => self.shadow_host().map(|_| true),
            PseudoClass::Host(arg) => self
                .shadow_host()
                .map(|h| self.with_view(View::Light).compound(arg, h)),
            PseudoClass::HostContext(arg) => self.shadow_host().map(|h| self.host_context(arg, h)),
            PseudoClass::Is(f) | PseudoClass::Where(f) => {
                any_allowed(f.0.iter().map(|item| match item {
                    ForgivingItem::Valid(s) => self.complex_on_root(s),
                    ForgivingItem::Invalid(_) => None,
                }))
            }
            PseudoClass::Not(list) => self.list_on_root(list).map(|m| !m),
            PseudoClass::Has(rel) => Some(self.has(rel, &Node::Root)),
            _ => None,
        }
    }

    /// Whether the featureless root is the scoping root.
    fn root_is_scope(&self) -> bool {
        match &self.cx.scope {
            Scope::Root { .. } => true,
            Scope::Element(e) => self.shadow_host() == Some(e),
            Scope::None => false,
        }
    }

    /// `:host-context()`: whether the shadow host or one of its
    /// shadow-including ancestors matches `arg`.
    fn host_context(&self, arg: &Vec<Simple>, host: &E) -> bool {
        let key = self.key(arg);
        if let Some(known) = self.caches.host_context.borrow().get(&key) {
            return *known;
        }
        let light = self.with_view(View::Light);
        let mut next = Some(host.clone());
        let mut found = false;
        while let Some(e) = next {
            found = light.compound(arg, &e);
            if found {
                break;
            }
            next = e.parent_element().or_else(|| e.containing_shadow_host());
        }
        self.caches.host_context.borrow_mut().insert(key, found);
        found
    }

    /// See [`MatchSession::matches_slotted_or_part`].
    fn slotted_or_part(&self, list: &SelectorList, e: &E) -> bool {
        list.0.iter().any(|sel| {
            let subject = sel.rest.last().map_or(&sel.first, |(_, u)| u);
            let [pseudo] = &subject.pseudos[..] else {
                return false;
            };
            // Whether the pseudo-element's originating element matches.
            let origin = |n: &Node<E>| {
                let compound = match n {
                    Node::El(o) => self.compound(&subject.compound, o),
                    Node::Root => self.compound_on_root(&subject.compound) == Some(true),
                };
                compound && (sel.rest.is_empty() || self.leftwards(sel, n) == Res::Matched)
            };
            let represents = match &pseudo.element {
                PseudoElement::Slotted(arg) => self.slot_for(e).is_some_and(|slot| {
                    self.with_view(View::Light).compound(arg, e) && origin(&Node::El(slot))
                }),
                PseudoElement::Part(names) => self.part_hosts(e, names, origin),
                _ => false,
            };
            represents && {
                let view = self.with_view(View::Pseudo);
                pseudo.classes.iter().all(|pc| view.pseudo_class(pc, e))
            }
        })
    }

    /// The slot of the session's shadow tree that `e` is assigned to, after
    /// flattening. A slot's own fallback children aren't assigned to it, but
    /// are to the slots it is assigned to itself in turn.
    fn slot_for(&self, e: &E) -> Option<E> {
        let host = self.shadow_host()?;
        // Slots are replaced with what they hold.
        if e.slot_contents().is_some() {
            return None;
        }
        // The elements passed on the way up share the answer.
        let mut path = Vec::new();
        let mut at = e.clone();
        let found = loop {
            if let Some(known) = self.caches.slot.borrow().get(&at) {
                break known.clone();
            }
            path.push(at.clone());
            let Some(parent) = at.parent_element() else {
                break None;
            };
            at = match at.assigned_slot() {
                // The parent of an assigned node is the slot's shadow host.
                Some(slot) if parent == *host => break Some(slot),
                Some(slot) => slot,
                None if parent.slot_contents() == Some(SlotContents::Fallback) => parent,
                None => break None,
            };
        };
        let mut slots = self.caches.slot.borrow_mut();
        for e in path {
            slots.insert(e, found.clone());
        }
        found
    }

    /// Whether `e` is a part under all of `names` of some shadow host in the
    /// session's tree (or of the session's own host) that `origin` accepts:
    /// `e` is in the host's shadow tree, or in one further in whose hosts
    /// forward it (css-shadow-1, "calculate the part element map").
    fn part_hosts(&self, e: &E, names: &[Box<str>], origin: impl Fn(&Node<E>) -> bool) -> bool {
        let Some(part) = e.attribute(b"", b"part") else {
            return false;
        };
        let mut exposed: HashSet<Vec<u8>> = part
            .split(|&b| is_ws(b))
            .filter(|w| !w.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        let mut next = e.containing_shadow_host();
        while let Some(h) = next {
            let outer = h.containing_shadow_host();
            let node = if self.shadow_host() == Some(&h) {
                Some(Node::Root)
            } else if outer.as_ref() == self.shadow_host() {
                Some(Node::El(h.clone()))
            } else {
                None
            };
            if let Some(node) = node
                && names.iter().all(|n| exposed.contains(n.as_bytes()))
                && origin(&node)
            {
                return true;
            }
            let mut forwards = self.caches.forwards.borrow_mut();
            let forwards = forwards.entry(h).or_insert_with_key(|h| {
                let mut map: HashMap<_, Vec<_>> = HashMap::new();
                for (inner, outer) in
                    part_mappings(h.attribute(b"", b"exportparts").unwrap_or_default())
                {
                    map.entry(inner.to_vec()).or_default().push(outer.to_vec());
                }
                map
            });
            exposed = exposed
                .iter()
                .filter_map(|name| forwards.get(name))
                .flatten()
                .cloned()
                .collect();
            if exposed.is_empty() {
                return false;
            }
            next = outer;
        }
        false
    }

    fn compound(&self, compound: &[Simple], e: &E) -> bool {
        compound.iter().all(|s| self.simple(s, e))
    }

    fn simple(&self, s: &Simple, e: &E) -> bool {
        match s {
            Simple::Type { ns, local, .. } => {
                Self::namespace(ns, e.namespace())
                    && if e.is_html_element_in_html_document() {
                        eq_lowered(local.as_bytes(), e.local_name())
                    } else {
                        local.as_bytes() == e.local_name()
                    }
            }
            Simple::Universal { ns, .. } => Self::namespace(ns, e.namespace()),
            Simple::DefaultNamespace(url) => url.as_bytes() == e.namespace(),
            Simple::Id(id) => e.id().is_some_and(|v| eq(v, id.as_bytes(), self.cx.quirks)),
            Simple::Class(c) => e.class_attribute().is_some_and(|v| {
                v.split(|&b| is_ws(b))
                    .any(|w| eq(w, c.as_bytes(), self.cx.quirks))
            }),
            Simple::Attribute(a) => Self::attribute(a, e),
            Simple::PseudoClass(pc) => self.pseudo_class(pc, e),
            Simple::Nesting => match self.nesting_parent() {
                None => self.scope(e),
                Some((outer, list)) => outer.list(list, &Node::El(e.clone())),
            },
        }
    }

    fn namespace(ns: &Namespace, url: &[u8]) -> bool {
        match ns {
            Namespace::Any => true,
            Namespace::None => url.is_empty(),
            Namespace::Url(u) => u.as_bytes() == url,
        }
    }

    /// An attribute selector (section 6), with HTML's case rules.
    fn attribute(a: &Attribute, e: &E) -> bool {
        let html = e.is_html_element_in_html_document();
        let sel = a.local.as_bytes();
        e.any_attribute(|ns, local, value| {
            if !Self::namespace(&a.ns, ns) {
                return false;
            }
            let named = if html {
                eq_lowered(sel, local)
            } else {
                sel == local
            };
            if !named {
                return false;
            }
            let Some((m, v)) = &a.test else {
                return true;
            };
            let ci = match a.case {
                Some(AttrCase::Insensitive) => true,
                Some(AttrCase::Sensitive) => false,
                None => {
                    html && ns.is_empty()
                        && CASE_INSENSITIVE_VALUES
                            .iter()
                            .any(|n| n.as_bytes() == local)
                }
            };
            Self::value(*m, value, v.as_bytes(), ci)
        })
    }

    fn value(m: AttrMatcher, value: &[u8], v: &[u8], ci: bool) -> bool {
        let starts = |s: &[u8]| s.len() >= v.len() && eq(&s[..v.len()], v, ci);
        match m {
            AttrMatcher::Equals => eq(value, v, ci),
            AttrMatcher::Includes => {
                !v.is_empty()
                    && !v.iter().any(|&b| is_ws(b))
                    && value.split(|&b| is_ws(b)).any(|w| eq(w, v, ci))
            }
            AttrMatcher::DashMatch => {
                eq(value, v, ci) || (starts(value) && value.get(v.len()) == Some(&b'-'))
            }
            AttrMatcher::Prefix => !v.is_empty() && starts(value),
            AttrMatcher::Suffix => {
                !v.is_empty()
                    && value.len() >= v.len()
                    && eq(&value[value.len() - v.len()..], v, ci)
            }
            AttrMatcher::Substring => !v.is_empty() && value.windows(v.len()).any(|w| eq(w, v, ci)),
        }
    }

    fn scope(&self, e: &E) -> bool {
        match &self.cx.scope {
            Scope::None => e.is_root(),
            Scope::Element(s) => s == e,
            Scope::Root { .. } => false,
        }
    }

    fn pseudo_class(&self, pc: &PseudoClass, e: &E) -> bool {
        use PseudoClassKeyword as K;
        if self.view == View::Pseudo && needs_tree(pc) {
            return false;
        }
        match pc {
            PseudoClass::Keyword(k) => match k {
                K::Root => e.is_root(),
                K::Scope => self.scope(e),
                K::Empty => {
                    e.first_element_child().is_none()
                        && !e.any_non_element_child(|t| match t {
                            Some(data) => !data
                                .iter()
                                .all(|&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r')),
                            None => true,
                        })
                }
                K::FirstChild => e.prev_sibling_element().is_none(),
                K::LastChild => e.next_sibling_element().is_none(),
                K::OnlyChild => {
                    e.prev_sibling_element().is_none() && e.next_sibling_element().is_none()
                }
                K::FirstOfType => self.position(e).type_index == 1,
                K::LastOfType => {
                    let p = self.position(e);
                    p.type_index == p.type_count
                }
                K::OnlyOfType => self.position(e).type_count == 1,
                K::HasSlotted => e.slot_contents() == Some(SlotContents::Slotted),
                // Only the featureless shadow host.
                K::Host => false,
                _ => e.state(*k),
            },
            PseudoClass::Is(f) | PseudoClass::Where(f) => f.0.iter().any(|item| match item {
                ForgivingItem::Valid(s) => self.complex(s, &Node::El(e.clone())) == Res::Matched,
                ForgivingItem::Invalid(_) => false,
            }),
            PseudoClass::Not(list) => !self.list(list, &Node::El(e.clone())),
            PseudoClass::Has(rel) => self.has(rel, &Node::El(e.clone())),
            PseudoClass::NthChild(anb, of) => self
                .nth(of.as_ref(), e)
                .is_some_and(|(index, _)| anb.matches(index)),
            PseudoClass::NthLastChild(anb, of) => self
                .nth(of.as_ref(), e)
                .is_some_and(|(index, count)| anb.matches(count - index + 1)),
            PseudoClass::NthOfType(anb) => anb.matches(self.position(e).type_index),
            PseudoClass::NthLastOfType(anb) => {
                let p = self.position(e);
                anb.matches(p.type_count - p.type_index + 1)
            }
            PseudoClass::Lang(ranges) => e.with_language(|tag| self.lang(ranges, tag)),
            PseudoClass::Dir(d) => {
                let want = if d.eq_ignore_ascii_case("ltr") {
                    Direction::Ltr
                } else if d.eq_ignore_ascii_case("rtl") {
                    Direction::Rtl
                } else {
                    // Other values are valid but match nothing (7.1).
                    return false;
                };
                e.directionality() == want
            }
            PseudoClass::State(name) => e.custom_state(name),
            PseudoClass::Host(_) | PseudoClass::HostContext(_) => false,
        }
    }

    /// `:lang()` (7.2): whether any range matches the content language
    /// `tag`. Each range and each distinct tag is canonicalized once.
    fn lang(&self, ranges: &[Box<str>], tag: &[u8]) -> bool {
        let mut tags = self.caches.tags.borrow_mut();
        if !tags.contains_key(tag) {
            tags.insert(tag.into(), Tag::new(tag));
        }
        let tag = &tags[tag];
        let key = ranges.as_ptr() as usize;
        let mut prepared = self.caches.ranges.borrow_mut();
        prepared
            .entry(key)
            .or_insert_with(|| ranges.iter().map(|r| Range::new(r.as_bytes())).collect())
            .iter()
            .any(|r| r.matches(tag))
    }

    /// `e`'s place among its siblings. The first query in a run of
    /// siblings fills in the whole run.
    fn position(&self, e: &E) -> Position {
        if let Some(p) = self.caches.position.borrow().get(e) {
            return *p;
        }
        let run = sibling_run(e);
        let count = u32::try_from(run.len()).unwrap_or(u32::MAX);
        let mut types: HashMap<(&[u8], &[u8]), u32> = HashMap::new();
        let mut type_index = Vec::with_capacity(run.len());
        for s in &run {
            let n = types.entry((s.namespace(), s.local_name())).or_insert(0);
            *n = n.saturating_add(1);
            type_index.push(*n);
        }
        let mut position = self.caches.position.borrow_mut();
        for (k, (s, &t)) in run.iter().zip(&type_index).enumerate() {
            let p = Position {
                index: u32::try_from(k + 1).unwrap_or(u32::MAX),
                count,
                type_index: t,
                type_count: types[&(s.namespace(), s.local_name())],
            };
            position.insert(s.clone(), p);
        }
        position[e]
    }

    /// For `:nth-child()` and `:nth-last-child()` (13.3.1, 13.3.2): `e`'s
    /// 1-based index from the start among its siblings that match `of`
    /// (all of them without `of`), and how many those are; `None` if `e`
    /// doesn't match `of`.
    fn nth(&self, of: Option<&SelectorList>, e: &E) -> OfIndex {
        let Some(of) = of else {
            let p = self.position(e);
            return Some((p.index, p.count));
        };
        let key = self.key(of);
        if let Some(r) = self.caches.of.borrow().get(&(key, e.clone())) {
            return *r;
        }
        let run = sibling_run(e);
        // Matching may fill other caches, so no borrow is held across it.
        let hits: Vec<bool> = run
            .iter()
            .map(|s| self.list(of, &Node::El(s.clone())))
            .collect();
        let count = u32::try_from(hits.iter().filter(|&&h| h).count()).unwrap_or(u32::MAX);
        let mut cache = self.caches.of.borrow_mut();
        let mut index = 0u32;
        for (s, h) in run.into_iter().zip(hits) {
            let r = h.then(|| {
                index = index.saturating_add(1);
                (index, count)
            });
            cache.insert((key, s), r);
        }
        cache[&(key, e.clone())]
    }

    /// `:has()` (4.5): whether any relative selector, anchored at `anchor`,
    /// matches some element.
    fn has(&self, rel: &[RelativeSelector], anchor: &Node<E>) -> bool {
        let anchor = match anchor {
            Node::El(e) => Some(e.clone()),
            Node::Root => None,
        };
        rel.iter().any(|r| self.leads_to(r, anchor.clone()))
    }

    /// Whether the relative selector `r` matches some element from `anchor`
    /// (`None` for the virtual root), left to right.
    ///
    /// Search i, from an element e, asks for an element y joined to e by
    /// the combinator left of unit i, such that unit i matches y and, if
    /// there is a unit i + 1, search i + 1 succeeds from y. The answer to
    /// `r` is search 0 from the anchor. No search depends on the anchor
    /// otherwise, so each is cached by the element it starts from, and
    /// unit i is tried at most once on each element for all anchors
    /// together: every combinator lets y be reached first from one element
    /// only (its parent or its previous sibling), and a longer walk stops
    /// where an answer is known.
    fn leads_to(&self, r: &RelativeSelector, anchor: Option<E>) -> bool {
        let sel = &r.selector;
        let key = self.key(sel);
        // The combinator left of unit i, and unit i.
        let part = |i: usize| match i.checked_sub(1) {
            None => (r.combinator, &sel.first),
            Some(k) => (sel.rest[k].0, &sel.rest[k].1),
        };
        // Search i from `e`: the answer, or where to start looking.
        let search = |i: usize, e: Option<E>| -> Result<bool, HasSearch<E>> {
            if let Some(known) = self.known(key, i, &e) {
                return Ok(known);
            }
            let first = match (part(i).0, &e) {
                (Combinator::Child | Combinator::Descendant, Some(e)) => e.first_element_child(),
                (Combinator::Child | Combinator::Descendant, None) => {
                    match (self.shadow_host(), &self.cx.scope) {
                        (Some(host), _) => host.first_shadow_child(),
                        (None, Scope::Root { first_child }) => first_child.clone(),
                        (None, _) => None,
                    }
                }
                (_, Some(e)) => e.next_sibling_element(),
                (_, None) => None,
            };
            match first {
                Some(at) => Err(HasSearch { i, from: e, at }),
                None => Ok(false),
            }
        };
        let mut stack = match search(0, anchor) {
            Ok(known) => return known,
            Err(s) => vec![s],
        };
        // The result of the search above the top of the stack, which asked
        // about the top's `at`.
        let mut back = None;
        loop {
            let s = stack.last_mut().expect("returns when it empties");
            let (c, unit) = part(s.i);
            let hit = match back.take() {
                Some(result) => result,
                None if !self.unit(unit, &Node::El(s.at.clone())) => false,
                None if s.i == sel.rest.len() => true,
                None => match search(s.i + 1, Some(s.at.clone())) {
                    Ok(known) => known,
                    Err(next) => {
                        stack.push(next);
                        continue;
                    }
                },
            };
            let done = if hit {
                Some(true)
            } else {
                self.advance(key, c, s)
            };
            if let Some(result) = done {
                self.settle(key, c, s, result);
                stack.pop();
                if stack.is_empty() {
                    return result;
                }
                back = Some(result);
            }
        }
    }

    fn known(&self, key: SelKey, i: usize, e: &Option<E>) -> Option<bool> {
        self.caches.has.borrow().get(&(key, i, e.clone())).copied()
    }

    /// Move search `s` on from `s.at`, which is no answer, to the next
    /// element that could be; or give the search's result.
    fn advance(&self, key: SelKey, c: Combinator, s: &mut HasSearch<E>) -> Option<bool> {
        match c {
            Combinator::NextSibling => return Some(false),
            Combinator::Child => {}
            Combinator::SubsequentSibling => {
                if let Some(known) = self.known(key, s.i, &Some(s.at.clone())) {
                    return Some(known);
                }
            }
            Combinator::Descendant => {
                match self.known(key, s.i, &Some(s.at.clone())) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => {
                        if let Some(child) = s.at.first_element_child() {
                            s.at = child;
                            return None;
                        }
                    }
                }
                // Past the end of a run of siblings, nothing was found
                // below their parent.
                while s.at.next_sibling_element().is_none() {
                    let parent = s.at.parent_element();
                    if parent == s.from {
                        return Some(false);
                    }
                    self.learn(key, s.i, parent.clone(), false);
                    s.at = parent.expect("the walk stays below `from`");
                }
            }
        }
        match s.at.next_sibling_element() {
            Some(next) => {
                s.at = next;
                None
            }
            None => Some(false),
        }
    }

    /// Record the result of search `s`, which ended at `s.at`, for the
    /// element it started from and those on the way that share it.
    fn settle(&self, key: SelKey, c: Combinator, s: &HasSearch<E>, result: bool) {
        self.learn(key, s.i, s.from.clone(), result);
        // The elements between `from` and `at`: the ancestors of `at`, if
        // it was found (otherwise the walk ended back at `from`), or its
        // earlier siblings.
        let step = |e: &E| match c {
            Combinator::Descendant if result => e.parent_element(),
            Combinator::SubsequentSibling => e.prev_sibling_element(),
            _ => s.from.clone(),
        };
        let mut e = step(&s.at);
        while e != s.from {
            let between = e.expect("the walk stays after `from`");
            e = step(&between);
            self.learn(key, s.i, Some(between), result);
        }
    }

    fn learn(&self, key: SelKey, i: usize, e: Option<E>, result: bool) {
        self.caches.has.borrow_mut().insert((key, i, e), result);
    }
}

/// The pseudo-classes that never match an element-backed pseudo-element
/// (css-pseudo-4 section 5): the tree-structural ones (selectors-4 section
/// 13), `:has()`, `:scope` and the `:host` family.
fn needs_tree(pc: &PseudoClass) -> bool {
    use PseudoClassKeyword as K;
    match pc {
        PseudoClass::Keyword(k) => matches!(
            k,
            K::Root
                | K::Empty
                | K::FirstChild
                | K::LastChild
                | K::OnlyChild
                | K::FirstOfType
                | K::LastOfType
                | K::OnlyOfType
                | K::Scope
                | K::Host
        ),
        PseudoClass::NthChild(..)
        | PseudoClass::NthLastChild(..)
        | PseudoClass::NthOfType(_)
        | PseudoClass::NthLastOfType(_)
        | PseudoClass::Has(_)
        | PseudoClass::Host(_)
        | PseudoClass::HostContext(_) => true,
        _ => false,
    }
}

/// "Rules for parsing a list of part mappings" (css-shadow-1): the valid
/// mappings in an `exportparts` attribute, inner name first.
fn part_mappings(list: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    list.split(|&b| b == b',').filter_map(|mapping| {
        let mut names = mapping.split(|&b| b == b':').map(|part| {
            let mut words = part.split(|&b| is_ws(b)).filter(|w| !w.is_empty());
            // One token, and nothing after it.
            words.next().filter(|_| words.next().is_none())
        });
        let inner = names.next()??;
        let outer = names.next().unwrap_or(Some(inner))?;
        names.next().is_none().then_some((inner, outer))
    })
}

/// A search in progress for `:has()` (see `Matcher::leads_to`).
struct HasSearch<E> {
    /// The unit that is looked for.
    i: usize,
    /// The element the search started from, or `None` for the virtual root.
    from: Option<E>,
    /// The element being tried.
    at: E,
}

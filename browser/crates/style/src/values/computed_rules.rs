//! Computed-value rules of particular productions and properties, where
//! the computed value is more than the specified one with its leaves
//! computed ([`super::computed`]).
//!
//! A rule is a function from a value whose leaves are already computed to
//! its computed value, attached to the top node of a production or a
//! property's grammar; [`super::computed::compute`] runs it there. Rules
//! that need more than the value (the parent's style, say) are in
//! [`super::computed::compute_style`]. Each rule cites its source.

use std::collections::{BTreeMap, HashMap};

use super::Compiled;
use super::calc::{self, Calc, CalcUnit, MathValue};
use super::math::Context;
use super::shortest::leaves;
use super::specified::{SpecKind, Specified};
use super::syntax::{Node, NodeId};
use super::types::{Base, unit_of};

/// A computed-value rule.
pub type Rule = fn(Specified, &Compiled) -> Specified;

/// The rules, by production name or `'property'` name.
pub(super) const RULES: &[(&str, Rule)] = &[
    ("position", position),
    ("bg-position", position),
    ("'transform-origin'", transform_origin),
    ("radial-gradient-syntax", gradient_defaults),
    ("conic-gradient-syntax", gradient_defaults),
    ("'counter-increment'", |s, g| pair_counters(s, g, 1.0)),
    ("'counter-reset'", |s, g| pair_counters(s, g, 0.0)),
    ("'counter-set'", |s, g| pair_counters(s, g, 0.0)),
    ("'font-feature-settings'", sort_tags),
    ("'font-variation-settings'", sort_tags),
    ("'letter-spacing'", normal_is_zero),
    ("'word-spacing'", normal_is_zero),
];

/// The rules of a compiled grammar, by the top node they apply to.
pub fn rules(
    productions: &HashMap<&'static str, NodeId>,
    property: impl Fn(&str) -> Option<NodeId>,
) -> HashMap<NodeId, Rule> {
    super::shortest::by_top_node(RULES, productions, property)
}

/// A leaf's keyword.
fn word(s: &Specified) -> Option<&'static str> {
    match s.kind {
        SpecKind::Keyword(k) => Some(k),
        _ => None,
    }
}

/// What a value is, through references and alternatives.
fn only(s: &mut Specified) -> &mut Specified {
    match s.kind {
        SpecKind::Inner(_) | SpecKind::Alternative(..) => match &mut s.kind {
            SpecKind::Inner(i) | SpecKind::Alternative(_, i) => only(i),
            _ => unreachable!("checked"),
        },
        _ => s,
    }
}

/// `100% - offset`, for an offset from the right or bottom edge: a
/// percentage for a percentage, else a `calc()`.
fn from_far_edge(offset: &SpecKind) -> SpecKind {
    let offset = match offset {
        SpecKind::Percentage(p) => return SpecKind::Percentage(100.0 - p),
        SpecKind::Dimension(v, u) => Calc::Value(*v, CalcUnit::Dim(*u)),
        SpecKind::Math(m) => m.root.clone(),
        _ => unreachable!("an offset is a <length-percentage>"),
    };
    let sum = Calc::Sum(vec![
        Calc::Value(100.0, CalcUnit::Percent),
        Calc::Negate(Box::new(offset)),
    ]);
    SpecKind::Math(MathValue {
        root: calc::simplify(sum, Context::Against(Base::Length)),
    })
}

/// The horizontal and vertical offsets the components of a `<position>`
/// or `<bg-position>` stand for (css-backgrounds-3 #background-position):
/// `left` and `top` are 0%, `center` 50%, `right` and `bottom` 100%; an
/// offset after an edge keyword is from that edge; a missing component is
/// `center`; and the vertical one comes first only where a keyword says
/// so.
fn offsets(components: &[&Specified]) -> Box<[SpecKind; 2]> {
    // One entry per axis: its edge or center keyword, and its offset.
    let mut axes: Vec<(Option<&'static str>, Option<&SpecKind>)> = Vec::new();
    for c in components {
        match (word(c), axes.last_mut()) {
            (Some(k), _) => axes.push((Some(k), None)),
            // With three or four components an offset belongs to the
            // keyword before it; with two, to its own axis.
            (None, Some(last)) if components.len() > 2 => last.1 = Some(&c.kind),
            (None, _) => axes.push((None, Some(&c.kind))),
        }
    }
    if axes.len() == 1 {
        axes.push((Some("center"), None));
    }
    let vertical = |k| matches!(k, Some("top" | "bottom"));
    let horizontal = |k| matches!(k, Some("left" | "right"));
    if vertical(axes[0].0) || horizontal(axes[1].0) {
        axes.swap(0, 1);
    }
    let offset = |(edge, offset): (Option<&str>, Option<&SpecKind>)| match (edge, offset) {
        (Some("right" | "bottom"), Some(o)) => from_far_edge(o),
        (Some("right" | "bottom"), None) => SpecKind::Percentage(100.0),
        (_, Some(o)) => o.clone(),
        (Some("center"), None) => SpecKind::Percentage(50.0),
        (_, None) => SpecKind::Percentage(0.0),
    };
    Box::new([offset(axes[0]), offset(axes[1])])
}

/// css-backgrounds-3 #background-position: "a pair of offsets (horizontal
/// and vertical) from the top left origin each given as a computed
/// `<length-percentage>` value"; css-values-4 #position: a `<position>`
/// "is computed and interpreted as specified for 'background-position'".
fn position(s: Specified, _: &Compiled) -> Specified {
    let mut l = Vec::new();
    leaves(&s, &mut l);
    Specified {
        node: s.node,
        kind: SpecKind::Position(offsets(&l)),
    }
}

/// css-transforms-1 #transform-origin-property: "see
/// 'background-position'", then the `<length>` along z as specified (a
/// third component is always that length here).
fn transform_origin(s: Specified, _: &Compiled) -> Specified {
    let mut l = Vec::new();
    leaves(&s, &mut l);
    let (plane, z) = l.split_at(l.len().min(2));
    let pair = Specified {
        node: s.node,
        kind: SpecKind::Position(offsets(plane)),
    };
    let mut items = vec![(0, pair)];
    items.extend(z.iter().map(|&z| (1, z.clone())));
    Specified {
        node: s.node,
        kind: SpecKind::List(items),
    }
}

/// css-images-3 #radial-gradient-syntax and css-images-4
/// #conic-gradient-syntax: an omitted position "defaults to center" and
/// an omitted angle to `0deg`; #serialization omits "components when
/// possible without changing the meaning". Once computed, every way to
/// write the center is `50% 50%`, so it is left out here.
fn gradient_defaults(mut s: Specified, _: &Compiled) -> Specified {
    prune(&mut s, &|l| match l {
        [at, p] if word(at) == Some("at") => {
            let center = SpecKind::Percentage(50.0);
            matches!(&p.kind, SpecKind::Position(o) if o.iter().all(|o| *o == center))
        }
        [from, a] if word(from) == Some("from") => {
            matches!(a.kind, SpecKind::Dimension(0.0, _))
        }
        _ => false,
    });
    s
}

/// Removes, from every list in `s`, the children whose leaves `drop`
/// accepts.
fn prune(s: &mut Specified, drop: &dyn Fn(&[&Specified]) -> bool) {
    match &mut s.kind {
        SpecKind::Inner(i) | SpecKind::Alternative(_, i) => prune(i, drop),
        SpecKind::List(items) => {
            items.retain(|(_, c)| {
                let mut l = Vec::new();
                leaves(c, &mut l);
                !drop(&l)
            });
            items.iter_mut().for_each(|(_, c)| prune(c, drop));
        }
        _ => {}
    }
}

/// css-lists-3 #propdef-counter-reset and the two others: "a list, each
/// item an identifier or a reversed() function paired with an integer",
/// so an omitted integer is written: 0 for `counter-reset` and
/// `counter-set`, 1 for `counter-increment`. A `reversed()` counter's
/// omitted integer depends on the counter's elements
/// (#instantiating-counters), so it stays omitted.
fn pair_counters(mut s: Specified, g: &Compiled, default: f64) -> Specified {
    fn walk(s: &mut Specified, g: &Compiled, default: f64) {
        let mut l = Vec::new();
        leaves(s, &mut l);
        let bare = matches!(l.as_slice(), [one] if matches!(one.kind, SpecKind::Ident(_)));
        match &mut s.kind {
            SpecKind::Inner(i) | SpecKind::Alternative(_, i) => walk(i, g, default),
            // A name and its optional integer are the grammar's only
            // juxtapositions.
            SpecKind::List(items) if matches!(g.nodes[s.node as usize], Node::Seq(_)) => {
                if bare {
                    let integer = Specified {
                        node: s.node,
                        kind: SpecKind::Number(default),
                    };
                    items.truncate(1);
                    items.push((1, integer));
                }
            }
            SpecKind::List(items) => items.iter_mut().for_each(|(_, c)| walk(c, g, default)),
            _ => {}
        }
    }
    walk(&mut s, g, default);
    s
}

/// css-fonts-4 #ffs-sorted and #fvs-sorted: "The computed value contains
/// the de-duplicated feature tags, sorted in ascending order by code
/// unit"; of duplicates, "the value associated with the last appearance
/// supersedes any previous value". A tag is printable ASCII, so byte
/// order is code unit order.
fn sort_tags(mut s: Specified, _: &Compiled) -> Specified {
    if let SpecKind::List(items) = &mut only(&mut s).kind {
        let mut by_tag = BTreeMap::new();
        for (n, item) in items.drain(..) {
            let mut l = Vec::new();
            leaves(&item, &mut l);
            let SpecKind::String(tag) = &l[0].kind else {
                unreachable!("an <opentype-tag> is a string")
            };
            by_tag.insert(tag.clone(), (n, item));
        }
        items.extend(by_tag.into_values());
    }
    s
}

/// css-text-4 #word-spacing-property and #letter-spacing-property:
/// `normal` "computes to zero".
fn normal_is_zero(mut s: Specified, _: &Compiled) -> Specified {
    let leaf = only(&mut s);
    if matches!(leaf.kind, SpecKind::Keyword("normal")) {
        leaf.kind = SpecKind::Dimension(0.0, unit_of("px").expect("px is a unit"));
    }
    s
}

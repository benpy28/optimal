//! Defaulting (css-cascade-5 #defaulting): from the cascade's sorted
//! declarations to each property's specified value.
//!
//! For each longhand in the table and each custom property:
//!
//! - if the cascade gives no value, an inherited property takes its
//!   parent's value (the root, its initial value) and any other property
//!   its initial value (#initial-values, #inheriting);
//! - `initial` gives the initial value; `inherit` the parent's value;
//!   `unset` acts as `inherit` for inherited properties and `initial` for
//!   the rest (#defaulting-keywords);
//! - `revert`, `revert-layer` and `revert-rule` roll the cascaded value
//!   back, and the declaration rolled back to is read in turn, so a chain
//!   of them works.
//!
//! Rolling back works on the list [`crate::Cascaded`] gives for the
//! property, from the winner down, as if some declarations were not
//! there:
//!
//! - `revert` in the author origin: as if no author declarations were
//!   there (it rolls back to the user origin); in the user origin, as if no
//!   author or user declarations were there; in the user-agent origin it
//!   is `unset` (#default);
//! - `revert-layer` in a normal declaration: as if its layer's normal
//!   declarations of its origin were not there (for a style attribute, the
//!   element-attached normal declarations); in an important one, as if
//!   nothing between its layer's normal and important levels were there
//!   (#revert-layer);
//! - `revert-layer` in an important element-attached declaration: as if
//!   no element-attached declarations were there, and no further (the
//!   spec's exception: "it only reverts the element-attached styles ...
//!   and not any of the intervening author-origin important rules");
//! - `revert-rule`: as if its style rule (or nested declarations rule)
//!   were not there; a style attribute is one rule (#revert-rule-keyword).
//!
//! Design choices (chosen, why, rejected):
//!
//! - **What is rolled back stays rolled back.** Each roll-back adds to the
//!   declarations treated as absent; none comes back. So the walk only
//!   moves down the list: origins and layers are contiguous runs of it
//!   (cut off below a floor [`Priority`]), and rules are a set of block
//!   ids. That gives the WPT results ("a chain of revert-rule works") and
//!   always ends. Rejected: rolling back each step from the full list,
//!   which loops between `revert-rule` and `revert-layer` (WPT's
//!   `revert-rule-cycle.tentative.html` asks for `unset` there; the spec
//!   text doesn't say so, see conformance/README.md).
//! - **Inheritance copies the parent's specified values** ([`Value`],
//!   naming the element a declaration is on, by a key the caller gives):
//!   [`crate::values::computed`] inherits computed values. A custom
//!   property's value here is its computed value.
//! - **Custom properties are shared with the parent** ([`Rc`]) while an
//!   element declares none, so a tree that inherits many of them costs
//!   one pointer per element. An element that declares some copies its
//!   parent's list once, merged with its own (linear in both; a value is a
//!   slice of the sheet or a shared text, so its text isn't copied).
//!   Rejected for now: a persistent map, which would also make that copy
//!   logarithmic.
//! - **Rolled-back rules are a hash set**, so a chain of `revert-rule`
//!   across many rules stays linear.
//! - **Substitution happens during the walk.** A value that holds an
//!   arbitrary substitution function has it replaced
//!   ([`crate::substitution`]) when the walk comes to it, and if that gives
//!   a CSS-wide keyword, the walk goes on as if the keyword had been
//!   written (css-values-5 #resolve-property). A value that is invalid once
//!   replaced is the guaranteed-invalid value for a custom property and
//!   `unset` for any other (#invalid-substitution): nothing below it in the
//!   cascade is looked at.

use optimal_selectors::Element;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::cascade::{Entry, Level, Priority, Session, Source};
use crate::collect::StyleAttribute;
use crate::property::{Keyword, LONGHANDS, longhand, matches_grammar};
use crate::substitution::{CustomValue, Declared, Resolver, Substituted};
use optimal_selectors::Specificity;

/// Where a longhand's specified value comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// The property's initial value.
    Initial,
    /// A declaration's value (never a CSS-wide keyword).
    Declared {
        /// The declaration.
        source: Source,
        /// The key of the element it applies to (see [`Session::style`]):
        /// the element itself, or the ancestor it is inherited from. A
        /// [`Source::Attribute`] is in that element's style attribute.
        element: u32,
    },
    /// A declaration's value after substitution (never a CSS-wide keyword).
    Substituted {
        /// The value.
        value: Rc<Substituted>,
        /// The key of the element it applies to, as above.
        element: u32,
    },
}

/// An element's specified values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Style<'n> {
    /// Each longhand's, by [`crate::property::LonghandId`].
    pub longhands: Box<[Value]>,
    /// The computed values of the custom properties that have one (that
    /// isn't the guaranteed-invalid value), sorted by name.
    pub custom: Rc<[(&'n str, CustomValue<'n>)]>,
}

impl<'n> Style<'n> {
    /// The root element's parent's style, as far as inheritance sees it:
    /// initial values, no custom properties.
    pub fn initial() -> Style<'n> {
        Style {
            longhands: vec![Value::Initial; LONGHANDS.len()].into(),
            custom: Rc::new([]),
        }
    }

    /// A longhand's value by name, `None` if it isn't in the table.
    pub fn get(&self, name: &str) -> Option<&Value> {
        longhand(name).map(|l| &self.longhands[l as usize])
    }

    /// A custom property's computed value, `None` if it is the
    /// guaranteed-invalid value.
    pub fn custom(&self, name: &str) -> Option<&CustomValue<'n>> {
        self.custom
            .binary_search_by(|(n, _)| (*n).cmp(name))
            .ok()
            .map(|i| &self.custom[i].1)
    }
}

/// What a property's list of declarations resolves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A declaration's value.
    Declared(Entry),
    /// The initial value.
    Initial,
    /// The inherited value.
    Inherit,
    /// Inherited or initial as the property is: `unset`, or no declaration
    /// left after rolling back.
    Unset,
}

/// The lowest priority of a level: every declaration of that level is at
/// least this.
fn lowest(level: Level, layer: u32) -> Priority {
    Priority {
        level,
        attached: false,
        layer,
        specificity: Specificity::ZERO,
        order: 0,
    }
}

/// The normal level of an important level's origin.
fn normal(level: Level) -> Level {
    match level {
        Level::ImportantAuthor => Level::Author,
        Level::ImportantUser => Level::User,
        Level::ImportantUserAgent => Level::UserAgent,
        l => l,
    }
}

/// The walk down a property's declarations, from the winner, with what has
/// been rolled back so far.
#[derive(Clone, Debug, Default)]
pub(crate) struct Walk {
    /// The next entry to look at.
    at: usize,
    /// Only declarations below the floor are still there.
    floor: Option<Priority>,
    /// The rules rolled back by revert-rule.
    gone: HashSet<u32>,
}

impl Walk {
    /// The next declaration that is still there.
    pub(crate) fn next(&mut self, entries: &[Entry]) -> Option<Entry> {
        while let Some(e) = entries.get(self.at) {
            self.at += 1;
            if !(self.floor.is_some_and(|f| e.priority >= f) || self.gone.contains(&e.block)) {
                return Some(*e);
            }
        }
        None
    }

    /// What the keyword `k` as the value of `e` comes to, or `None` if it
    /// rolls back: then the walk goes on.
    pub(crate) fn keyword(&mut self, e: &Entry, k: Keyword) -> Option<Outcome> {
        let p = e.priority;
        match k {
            Keyword::Initial => return Some(Outcome::Initial),
            Keyword::Inherit => return Some(Outcome::Inherit),
            Keyword::Unset => return Some(Outcome::Unset),
            Keyword::Revert => match normal(p.level) {
                Level::UserAgent => return Some(Outcome::Unset),
                l => self.floor = Some(lowest(l, 0)),
            },
            // Element-attached declarations are one layer, and for an
            // important one only they are rolled back: what is left of
            // them is the normal ones, below every important rule.
            Keyword::RevertLayer if p.attached => {
                self.gone.insert(e.block);
            }
            Keyword::RevertLayer => {
                self.floor = Some(if p.level == normal(p.level) {
                    lowest(p.level, p.layer)
                } else {
                    // The important layer key counts down from the end.
                    lowest(normal(p.level), u32::MAX - p.layer)
                });
            }
            Keyword::RevertRule => {
                self.gone.insert(e.block);
            }
        }
        None
    }
}

/// Resolves a property's declarations, from the winner down (as
/// [`crate::Cascaded::get`] gives them), to what its value comes from, as
/// they are written: substitution can change it.
pub fn resolve(entries: &[Entry]) -> Outcome {
    let mut walk = Walk::default();
    while let Some(e) = walk.next(entries) {
        let Some(k) = e.keyword else {
            return Outcome::Declared(e);
        };
        if let Some(o) = walk.keyword(&e, k) {
            return o;
        }
    }
    Outcome::Unset
}

/// What a declaration's value is after substitution.
#[derive(Clone, Debug)]
enum Replaced {
    /// Invalid at computed-value time.
    Invalid,
    Keyword(Keyword),
    Value(Rc<Substituted>),
}

/// Replaces what is to be substituted in a declaration of a property that
/// isn't custom.
fn replace<'n>(resolver: &mut Resolver<'_, 'n>, source: Source, d: &Declared<'n>) -> Replaced {
    let Some(text) = resolver.value(d) else {
        return Replaced::Invalid;
    };
    if let Some(k) = Resolver::keyword(&text) {
        return Replaced::Keyword(k);
    }
    let value = Substituted::new(source, text);
    let (p, range) = value.parse();
    if matches_grammar(d.classified.target, p.values(range)) {
        Replaced::Value(Rc::new(value))
    } else {
        Replaced::Invalid
    }
}

impl<'c, 's: 'c, 'a, E: Element> Session<'c, 's, 'a, E> {
    /// The specified values of `element`, given its `style` attribute and
    /// its parent's style ([`Style::initial`] for the root element). `key`
    /// names the element in the [`Value`]s it declares (a node index, say);
    /// the session doesn't read it.
    pub fn style<'n>(
        &mut self,
        element: &E,
        key: u32,
        style: Option<&'n StyleAttribute<'_>>,
        parent: &Style<'n>,
    ) -> Style<'n>
    where
        'c: 'n,
    {
        let set = self.cascade.set;
        let declaration = |source: Source| -> Declared<'n> {
            match source {
                Source::Rule(d) => {
                    let d = &set.decls()[d as usize];
                    Declared {
                        parsed: &set.sheets()[d.sheet as usize].parsed,
                        value: d.decl.value.clone(),
                        classified: d.classified,
                    }
                }
                Source::Attribute(i) => {
                    let style = style.expect("an attribute's declaration came from one");
                    let (_, d, classified) = &style.decls[i as usize];
                    Declared {
                        parsed: &style.parsed,
                        value: d.value.clone(),
                        classified: *classified,
                    }
                }
            }
        };
        let cascaded = self.cascade(element, style);
        let mut longhands: Box<[Value]> = LONGHANDS
            .iter()
            .zip(parent.longhands.iter())
            .map(|(l, v)| {
                if l.inherited {
                    v.clone()
                } else {
                    Value::Initial
                }
            })
            .collect();
        // Custom property names start with "--", which sorts before every
        // longhand name.
        let split = cascaded
            .properties
            .partition_point(|(n, _)| n.starts_with("--"));
        let (own, rest) = cascaded.properties.split_at(split);
        let mut resolver = Resolver::new(own, &parent.custom, key, &declaration);
        let custom = if own.is_empty() {
            parent.custom.clone()
        } else {
            let mut out: Vec<(&'n str, CustomValue<'n>)> = Vec::new();
            let mut inherited = parent.custom.iter().peekable();
            for (&(name, _), value) in own.iter().zip(resolver.custom_properties()) {
                while let Some(v) = inherited.next_if(|(n, _)| *n < name) {
                    out.push(v.clone());
                }
                inherited.next_if(|(n, _)| *n == name);
                if let Some(v) = value {
                    out.push((name, v));
                }
            }
            out.extend(inherited.cloned());
            out.into()
        };
        // A shorthand's value is replaced once for all its longhands.
        let mut replaced_values: HashMap<Source, Replaced> = HashMap::new();
        for &(name, ref entries) in rest {
            let id = longhand(name).expect("the cascade lists longhands by name") as usize;
            let mut walk = Walk::default();
            let mut outcome = Outcome::Unset;
            let mut value = None;
            while let Some(e) = walk.next(entries) {
                let keyword = if e.references {
                    let r = replaced_values.entry(e.source).or_insert_with(|| {
                        replace(&mut resolver, e.source, &declaration(e.source))
                    });
                    match r {
                        Replaced::Invalid => break,
                        Replaced::Keyword(k) => Some(*k),
                        Replaced::Value(v) => {
                            value = Some(v.clone());
                            None
                        }
                    }
                } else {
                    e.keyword
                };
                let Some(k) = keyword else {
                    outcome = Outcome::Declared(e);
                    break;
                };
                if let Some(o) = walk.keyword(&e, k) {
                    outcome = o;
                    break;
                }
            }
            longhands[id] = match (outcome, value) {
                (Outcome::Declared(_), Some(value)) => Value::Substituted {
                    value,
                    element: key,
                },
                (Outcome::Declared(e), None) => Value::Declared {
                    source: e.source,
                    element: key,
                },
                (Outcome::Initial, _) => Value::Initial,
                (Outcome::Unset, _) if !LONGHANDS[id].inherited => Value::Initial,
                (Outcome::Inherit | Outcome::Unset, _) => parent.longhands[id].clone(),
            };
        }
        Style { longhands, custom }
    }
}

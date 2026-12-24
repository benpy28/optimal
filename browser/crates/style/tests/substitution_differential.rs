//! Substitution checked against the literal model
//! (`tests/common/substitution_model.rs`, `tests/common/reference.rs`) on
//! random values: a chain of two elements whose custom properties refer to
//! each other through names, fallbacks, names made by substitution, early
//! (`...`) invocation, `{}`-wrapped arguments and variable units, in cycles
//! or not, with CSS-wide keywords and layers to roll back to. Results are
//! compared token by token, so text that reads back differently shows.

mod common;

use common::reference::{self, Id, MValue, Model};
use common::substitution_model as model;
use common::tree::{HTML, Tree};
use optimal_css::parse_component_values;
use optimal_style::{Origin, Source, Style, StyleAttribute, StyleSet, Value};
use optimal_wtf8::Wtf8;
use proptest::prelude::*;

/// A small deterministic generator (xorshift), so a failing case is
/// replayed from its seed.
struct Gen(u64);

impl Gen {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
    fn pick<'p>(&mut self, pool: &[&'p str]) -> &'p str {
        pool[self.below(pool.len())]
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

const NAMES: &[&str] = &["--a", "--b", "--c", "--d", "--e"];

/// Pieces of text whose ends join in every way css-syntax-3's table lists,
/// and some it doesn't.
const PIECES: &[&str] = &[
    "a", "--", "--a", "-", "1", "1.5", "+2", "-3", "1e3", "2px", "3e", "4%", "%", "#", "#h", "#1",
    "@", "@k", ".", "+", "/", "*", "<", ">", "(<!)", "(!)", "<!--", "-->", "->", "\\66", "\\66 ",
    "\\-", "#\\66", "1\\66", "f(", "(", "[", "{", "url(u)", "\"s\"", "'s'", ",", ":", " ", "  ",
    "/**/", "/* c */", "=", "|", "~", "é", "u", "e3", "E", "red", "10px", "auto",
];

const FALLBACKS: &[&str] = &[
    "initial",
    "inherit",
    "unset",
    "revert",
    "revert-layer",
    "revert-rule",
];

fn argument(g: &mut Gen, depth: usize) -> String {
    match g.below(12) {
        0 => format!("{{{}}}", g.pick(NAMES)),
        1 if depth < 3 => reference(g, depth + 1),
        2 if depth < 3 => format!("...{}", reference(g, depth + 1)),
        3 => format!(" {} ", g.pick(NAMES)),
        4 => format!("/**/{}/**/", g.pick(NAMES)),
        5 => g
            .pick(&["x", "", " ", "{}", "--", "--a --b", "--\\61", "a, b"])
            .into(),
        _ => g.pick(NAMES).into(),
    }
}

fn reference(g: &mut Gen, depth: usize) -> String {
    match g.below(20) {
        0 => {
            return format!(
                "{}{}",
                g.pick(&["2", "-1.5", "+1e2", ".5", "3e"]),
                g.pick(NAMES)
            );
        }
        1 => return g.pick(&["env(x)", "--f(1)", "attr(y, var(--a))"]).into(),
        _ => {}
    }
    let f = g.pick(&["var", "var", "var", "VAR", "v\\61r"]);
    let name = argument(g, depth);
    let close = if g.chance(2) { "" } else { ")" };
    match g.below(4) {
        0 | 1 => format!("{f}({name}{close}"),
        2 => format!("{f}({name},{}{close}", g.pick(FALLBACKS)),
        _ => {
            let v = value(g, depth + 1);
            if g.chance(20) {
                format!("{f}({name}, {{{v}}}{close}")
            } else {
                format!("{f}({name},{v}{close}")
            }
        }
    }
}

fn value(g: &mut Gen, depth: usize) -> String {
    // Often a value some property takes, so substitution gives valid ones.
    if g.chance(30) {
        return g.pick(&["10px", "auto", "red", " 0 ", "/**/1px"]).into();
    }
    if g.chance(15) && depth < 4 {
        return reference(g, depth);
    }
    let mut out = String::new();
    let mut closers = Vec::new();
    for _ in 0..g.below(5) {
        if g.chance(45) && depth < 4 {
            out += &reference(g, depth);
        } else {
            let p = g.pick(PIECES);
            closers.extend(match p {
                "f(" | "(" => Some(')'),
                "[" => Some(']'),
                "{" => Some('}'),
                _ => None,
            });
            out += p;
        }
    }
    if !g.chance(3) {
        out.extend(closers.iter().rev());
    }
    out
}

fn declaration(g: &mut Gen) -> String {
    let name = if g.chance(80) {
        g.pick(NAMES)
    } else {
        g.pick(&["width", "color", "margin", "all"])
    };
    let v = if g.chance(12) {
        g.pick(FALLBACKS).into()
    } else {
        value(g, 0)
    };
    let important = if g.chance(5) { " !important" } else { "" };
    format!("{name}:{v}{important}")
}

fn declarations(g: &mut Gen) -> String {
    let n = 1 + g.below(6);
    (0..n).map(|_| declaration(g)).collect::<Vec<_>>().join(";")
}

fn id(set: &StyleSet<'_>, s: Source) -> Id {
    match s {
        Source::Rule(d) => {
            let d = &set.decls()[d as usize];
            Id::Sheet(d.sheet as usize, d.decl.name)
        }
        Source::Attribute(i) => Id::Attribute(i as usize),
    }
}

fn tokens(text: Wtf8<'_>) -> String {
    let (p, range) = parse_component_values(text);
    model::tokens(model::trim(&model::nodes(&p, range)))
}

/// What came out of a run, to check that the cases reach what they should.
#[derive(Default)]
struct Seen {
    custom: usize,
    substituted: usize,
}

fn run(seed: u64, seen: &mut Seen) {
    let mut g = Gen(seed | 1);
    let css = format!(
        "@layer {{ div {{ {} }} }} div {{ {} }} #i {{ {} }}",
        declarations(&mut g),
        declarations(&mut g),
        declarations(&mut g)
    );
    let attribute = declarations(&mut g);
    let mut t = Tree::new(false, "div");
    t.add(0, HTML, "div", &[("id", "i"), ("style", &attribute)]);

    let mut set = StyleSet::new();
    set.add_sheet(Wtf8::from_str(&css), Origin::Author);
    let mut m = Model::new();
    let (parsed, top) = reference::sheet(&css);
    m.add_sheet(&parsed, &top, 0, reference::Origin::Author);
    let styles = [
        None,
        Some(StyleAttribute::parse(Wtf8::from_str(&attribute))),
    ];
    let elements = [(t.el(0), None), (t.el(1), Some(0))];
    let attrs = [None, Some(reference::style_attribute(&attribute))];
    let want = m.styles(&elements, false, &attrs);
    set.prepare().with_session(false, |s| {
        let mut parent = Style::initial();
        for (i, want) in want.iter().enumerate() {
            let got = s.style(&t.el(i), i as u32, styles[i].as_ref(), &parent);
            for (name, w) in want {
                let g = if name.starts_with("--") {
                    let v = got.custom(name).unwrap_or_else(|| {
                        panic!("{name} has no value on element {i}, want {w:?}: seed {seed}\n{css}\nstyle: {attribute}")
                    });
                    seen.custom += 1;
                    MValue::Computed(id(&set, v.source), v.element, tokens(v.text()))
                } else {
                    match got.get(name).expect("a longhand") {
                        Value::Initial => MValue::Initial,
                        Value::Declared { source, element } => {
                            MValue::Declared(id(&set, *source), *element)
                        }
                        Value::Substituted { value, element } => {
                            seen.substituted += 1;
                            MValue::Computed(id(&set, value.source), *element, tokens(value.text()))
                        }
                    }
                };
                assert_eq!(
                    &g, w,
                    "{name} on element {i}: seed {seed}\n{css}\nstyle: {attribute}"
                );
            }
            let extra: Vec<_> = got
                .custom
                .iter()
                .filter(|(n, _)| want.iter().all(|(m, _)| m != n))
                .collect();
            assert!(
                extra.is_empty(),
                "{extra:?} on element {i}: seed {seed}\n{css}\nstyle: {attribute}"
            );
            parent = got;
        }
    });
}

#[test]
fn the_cases_reach_substitution() {
    let mut seen = Seen::default();
    for seed in 0..300u64 {
        run(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15), &mut seen);
    }
    assert!(
        seen.custom > 500 && seen.substituted > 30,
        "{} {}",
        seen.custom,
        seen.substituted
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("PROPTEST_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(4000)
    ))]
    #[test]
    fn substitution_matches_the_literal_model(seed in any::<u64>()) {
        run(seed, &mut Seen::default());
    }
}

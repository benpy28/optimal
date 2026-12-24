//! Computed values (css-cascade-5 #computed, css-values-4 #lengths and
//! #calc-computed-value, css-color-4 #resolving-color-values).
//!
//! A computed value has the same shape as a specified value
//! ([`Specified`]), with its leaves computed:
//!
//! - lengths become absolute, in `px`: absolute units by their ratio,
//!   font-relative units from the element's font, viewport units from the
//!   initial containing block ([`Context`]);
//! - other dimensions convert to their canonical unit (`deg`, `s`, `Hz`,
//!   `dppx`), as the tests expect (`oblique 10grad` computes to
//!   `oblique 9deg`); the specs give these "as specified", and a value in
//!   the canonical unit is the same value;
//! - math functions are simplified with every unit known
//!   (#calc-computed-value); one that resolves to a single value becomes
//!   that value, clamped to its slot's range and rounded in an
//!   `<integer>` slot (#calc-range); a percentage that resolves against
//!   another type is kept, so `calc(10% + 1em)` stays a math function;
//! - colors are computed colors: named colors and `transparent` resolve to
//!   sRGB, `xyz` is `xyz-d65`, and `currentcolor` stays a keyword.
//!
//! Each longhand then follows the rule of its definition table's
//! "Computed value" line ([`crate::property::Longhand::computed`]) where
//! that rule is more than the above; [`compute_style`] computes all of an
//! element's longhands in the order those rules need (`font-size` first,
//! then `line-height`, the border and outline styles before their widths).
//!
//! Readings (chosen, why, rejected):
//!
//! - **Font metrics come from the caller** ([`FontMetrics`]). There is no
//!   font engine yet, so [`FontMetrics::FALLBACK`] gives the values the
//!   specs give when a metric can't be determined (css-values-4: `ex`
//!   0.5em, `ch` 0.5em, `ic` 1em; `cap` "the font's ascent", taken as 1em;
//!   css-inline-3 `normal` line height, taken as 1.2). Rejected: refusing
//!   font-relative units until fonts exist, which would leave `ex` and
//!   `lh` without any computed value.
//! - **The small, large and dynamic viewports are one size**: there is no
//!   retractable browser UI.
//! - **A math function that resolves to NaN computes as 0, and to an
//!   infinity as the end of its range** (#calc-ieee, #calc-range); a
//!   length whose range is unbounded keeps the infinity, which
//!   serializes as `calc(infinity * 1px)`.

use super::Compiled;
use super::calc::{self, Calc, CalcUnit, MathValue};
use super::color::{Color, ColorFunction};
use super::math::Context as CalcContext;
use super::specified::{SpecKind, Specified};
use super::syntax::Node;
use super::types::NAMED_COLORS;
use super::types::{Base, Bounds, Builtin, Unit, unit_of};

/// Font metrics, in `em` of the font they describe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    /// The x-height (`ex`).
    pub ex: f64,
    /// The cap height (`cap`).
    pub cap: f64,
    /// The advance of "0" (`ch`).
    pub ch: f64,
    /// The advance of "水" (`ic`).
    pub ic: f64,
    /// The used value of `line-height: normal`, as a multiple of the font
    /// size.
    pub normal_line_height: f64,
}

impl FontMetrics {
    /// The metrics the specs give when a font's can't be determined (see
    /// the module's readings).
    pub const FALLBACK: FontMetrics = FontMetrics {
        ex: 0.5,
        cap: 1.0,
        ch: 0.5,
        ic: 1.0,
        normal_line_height: 1.2,
    };
}

/// What lengths resolve against, for one element.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Context {
    /// The font size `em` is relative to, in px: the element's own, or its
    /// parent's while computing `font-size`.
    pub font_size: f64,
    /// The metrics of that font.
    pub metrics: FontMetrics,
    /// The line height `lh` is relative to, in px.
    pub line_height: f64,
    /// The root element's font size, line height and metrics (`rem`,
    /// `rlh` and the rest); its parent's, for the root element.
    pub root_font_size: f64,
    /// See [`Context::root_font_size`].
    pub root_line_height: f64,
    /// See [`Context::root_font_size`].
    pub root_metrics: FontMetrics,
    /// The initial containing block's width and height, in px.
    pub viewport: (f64, f64),
    /// Whether the root element's writing mode is vertical (`vi` is then
    /// the height).
    pub vertical: bool,
}

/// The size of one `unit`, a relative length unit, in px.
fn relative(unit: &str, c: &Context) -> f64 {
    let (w, h) = c.viewport;
    let (i, b) = if c.vertical { (h, w) } else { (w, h) };
    // The viewport units have s, l and d variants of one size.
    let viewport = unit
        .strip_prefix(['s', 'l', 'd'])
        .filter(|u| u.starts_with('v'))
        .unwrap_or(unit);
    match viewport {
        "em" => c.font_size,
        "rem" => c.root_font_size,
        "ex" => c.metrics.ex * c.font_size,
        "rex" => c.root_metrics.ex * c.root_font_size,
        "cap" => c.metrics.cap * c.font_size,
        "rcap" => c.root_metrics.cap * c.root_font_size,
        "ch" => c.metrics.ch * c.font_size,
        "rch" => c.root_metrics.ch * c.root_font_size,
        "ic" => c.metrics.ic * c.font_size,
        "ric" => c.root_metrics.ic * c.root_font_size,
        "lh" => c.line_height,
        "rlh" => c.root_line_height,
        "vw" => w / 100.0,
        "vh" => h / 100.0,
        "vi" => i / 100.0,
        "vb" => b / 100.0,
        "vmin" => w.min(h) / 100.0,
        "vmax" => w.max(h) / 100.0,
        _ => unreachable!("{unit} is a relative length unit"),
    }
}

/// The canonical unit of a base type with one.
fn canonical(base: Base) -> Option<Unit> {
    let name = match base {
        Base::Length => "px",
        Base::Angle => "deg",
        Base::Time => "s",
        Base::Frequency => "Hz",
        Base::Resolution => "dppx",
        Base::Flex | Base::Percent => return None,
    };
    unit_of(name)
}

/// A dimension in its canonical unit.
fn dimension(v: f64, u: Unit, c: &Context) -> (f64, Unit) {
    let v = match u.factor {
        Some(f) => v * f,
        None => v * relative(u.name, c),
    };
    (v, canonical(u.base).unwrap_or(u))
}

/// A calculation tree with every dimension in its canonical unit.
fn absolute(t: Calc, c: &Context) -> Calc {
    match t {
        Calc::Value(v, CalcUnit::Dim(u)) => {
            let (v, u) = dimension(v, u, c);
            Calc::Value(v, CalcUnit::Dim(u))
        }
        Calc::Value(..) | Calc::None => t,
        Calc::Sum(v) => Calc::Sum(v.into_iter().map(|t| absolute(t, c)).collect()),
        Calc::Product(v) => Calc::Product(v.into_iter().map(|t| absolute(t, c)).collect()),
        Calc::Negate(t) => Calc::Negate(Box::new(absolute(*t, c))),
        Calc::Invert(t) => Calc::Invert(Box::new(absolute(*t, c))),
        Calc::Fn(f, v) => Calc::Fn(f, v.into_iter().map(|t| absolute(t, c)).collect()),
    }
}

/// A numeric leaf's value made to fit its slot: NaN is 0, the value is
/// clamped to the slot's range, and rounded in an `<integer>` slot
/// (half towards positive infinity, css-values-4 #integers).
fn fit(v: f64, b: Builtin, bounds: Bounds) -> f64 {
    let v = if v.is_nan() { 0.0 } else { v };
    let v = v.clamp(bounds.min, bounds.max);
    if b == Builtin::Integer && v.is_finite() {
        (v + 0.5).floor()
    } else {
        v
    }
}

/// The computed value of a specified value, given what percentages of
/// numeric slots resolve against when that is known at computed-value
/// time (`font-size`'s parent font size, say; `None` keeps them): its
/// leaves computed, then the production's or property's own rule
/// ([`super::computed_rules`]), innermost first.
pub fn compute(g: &Compiled, s: &Specified, c: &Context, percent: Option<f64>) -> Specified {
    let kind = match &s.kind {
        SpecKind::Dimension(v, u) => {
            let (v, u) = dimension(*v, *u, c);
            SpecKind::Dimension(v, u)
        }
        // Only `font-size` and `line-height` pass a basis, and their only
        // percentages are `<length-percentage>`s.
        SpecKind::Percentage(p) if percent.is_some() => {
            let px = unit_of("px").expect("px is a unit");
            SpecKind::Dimension(p / 100.0 * percent.expect("checked"), px)
        }
        SpecKind::Math(m) => math(g, s, m, c, percent),
        SpecKind::Color(col) => SpecKind::Color(color(col)),
        SpecKind::Nested(n, inner) => SpecKind::Nested(*n, Box::new(compute(g, inner, c, percent))),
        SpecKind::Inner(inner) => SpecKind::Inner(Box::new(compute(g, inner, c, percent))),
        SpecKind::Alternative(i, inner) => {
            SpecKind::Alternative(*i, Box::new(compute(g, inner, c, percent)))
        }
        SpecKind::List(items) => SpecKind::List(
            items
                .iter()
                .map(|(i, s)| (*i, compute(g, s, c, percent)))
                .collect(),
        ),
        k => k.clone(),
    };
    let v = Specified { node: s.node, kind };
    match g.computed_rules.get(&s.node) {
        Some(rule) => rule(v, g),
        None => v,
    }
}

/// A math function's computed value (#calc-computed-value).
fn math(g: &Compiled, s: &Specified, m: &MathValue, c: &Context, percent: Option<f64>) -> SpecKind {
    let (b, bounds) = match g.nodes[s.node as usize] {
        Node::Type(b, bounds) => (b, bounds),
        _ => unreachable!("a math function fills a basic type slot"),
    };
    let mut root = absolute(m.root.clone(), c);
    let mut ctx = g.ctx[s.node as usize];
    if let (Some(basis), CalcContext::Against(Base::Length)) = (percent, ctx) {
        root = resolve_percent(root, basis);
        ctx = CalcContext::NoPercent;
    }
    let root = calc::simplify(root, ctx);
    match root {
        Calc::Value(v, CalcUnit::Number) => SpecKind::Number(fit(v, b, bounds)),
        Calc::Value(v, CalcUnit::Percent) => SpecKind::Percentage(fit(v, b, bounds)),
        Calc::Value(v, CalcUnit::Dim(u)) => {
            let v = fit(v, b, bounds);
            if v.is_finite() {
                SpecKind::Dimension(v, u)
            } else {
                SpecKind::Math(MathValue {
                    root: Calc::Value(v, CalcUnit::Dim(u)),
                })
            }
        }
        root => SpecKind::Math(MathValue { root }),
    }
}

/// A calculation tree with its percentages resolved against `basis` px.
fn resolve_percent(t: Calc, basis: f64) -> Calc {
    let px = || CalcUnit::Dim(unit_of("px").expect("px is a unit"));
    match t {
        Calc::Value(v, CalcUnit::Percent) => Calc::Value(v / 100.0 * basis, px()),
        Calc::Value(..) | Calc::None => t,
        Calc::Sum(v) => Calc::Sum(v.into_iter().map(|t| resolve_percent(t, basis)).collect()),
        Calc::Product(v) => {
            Calc::Product(v.into_iter().map(|t| resolve_percent(t, basis)).collect())
        }
        Calc::Negate(t) => Calc::Negate(Box::new(resolve_percent(*t, basis))),
        Calc::Invert(t) => Calc::Invert(Box::new(resolve_percent(*t, basis))),
        Calc::Fn(f, v) => Calc::Fn(
            f,
            v.into_iter().map(|t| resolve_percent(t, basis)).collect(),
        ),
    }
}

/// A computed color (css-color-4 #resolving-color-values).
pub fn color(c: &Color) -> Color {
    match c {
        Color::Keyword(k) if k == "transparent" => {
            Color::Rgb([0, 0, 0], super::color::Alpha::Value(0.0))
        }
        Color::Keyword(k) => match NAMED_COLORS.iter().find(|(n, _)| n == k) {
            Some(&(_, rgb)) => Color::Rgb(rgb, super::color::Alpha::Value(1.0)),
            // currentcolor computes to itself; system colors are left as
            // keywords until the engine chooses its system palette.
            None => c.clone(),
        },
        Color::Function(f) if f.space.as_deref() == Some("xyz") => {
            Color::Function(Box::new(ColorFunction {
                space: Some("xyz-d65".to_string()),
                ..(**f).clone()
            }))
        }
        c => c.clone(),
    }
}

/// Where a longhand's value comes from, for [`compute_style`].
#[derive(Clone, Copy, Debug)]
pub enum Input<'a> {
    /// Its initial value.
    Initial,
    /// Its parent's computed value (the initial value at the root).
    Inherit,
    /// A specified value.
    Value(&'a Specified),
}

/// An element's computed values.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    /// Each longhand's, by [`crate::property::LonghandId`].
    pub values: Box<[Specified]>,
    /// The computed `font-size`, in px.
    pub font_size: f64,
    /// The used line height `lh` refers to, in px.
    pub line_height: f64,
    /// The used value of `color`, which `currentcolor` resolves to.
    pub color: Color,
}

/// What lengths need besides the element tree: the initial containing
/// block and font metrics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    /// The initial containing block's width and height, in px.
    pub viewport: (f64, f64),
    /// The metrics of every font (see [`FontMetrics`]).
    pub metrics: FontMetrics,
}

/// The font size of `medium`, in px (css-fonts-4 #absolute-size-mapping
/// leaves it to the user agent).
pub const MEDIUM: f64 = 16.0;

/// The ratio of `larger` and `smaller` (css-fonts-4 `<relative-size>`:
/// "unspecified, but should be around 1.2–1.5").
pub const RELATIVE_SIZE_RATIO: f64 = 1.2;

/// The absolute-size keywords and their scaling factors
/// (css-fonts-4 #absolute-size-mapping).
const ABSOLUTE_SIZES: [(&str, f64); 8] = [
    ("xx-small", 3.0 / 5.0),
    ("x-small", 3.0 / 4.0),
    ("small", 8.0 / 9.0),
    ("medium", 1.0),
    ("large", 6.0 / 5.0),
    ("x-large", 3.0 / 2.0),
    ("xx-large", 2.0),
    ("xxx-large", 3.0),
];

/// The initial values, typed, by longhand.
fn initial_values() -> &'static [Specified] {
    static INITIAL: std::sync::OnceLock<Vec<Specified>> = std::sync::OnceLock::new();
    INITIAL.get_or_init(|| {
        crate::property::LONGHANDS
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let (p, r) =
                    optimal_css::parse_component_values(optimal_wtf8::Wtf8::from_str(l.initial));
                super::specified_value(
                    crate::property::Target::Longhand(i as crate::property::LonghandId),
                    p.values(r),
                )
                .unwrap_or_else(|| panic!("{}: the initial value matches the grammar", l.name))
            })
            .collect()
    })
}

/// The only keyword a value is, if it is one (through references and
/// alternatives).
fn keyword(s: &Specified) -> Option<&'static str> {
    match &s.kind {
        SpecKind::Keyword(k) => Some(k),
        SpecKind::Inner(i) | SpecKind::Alternative(_, i) => keyword(i),
        _ => None,
    }
}

/// Whether a value has the keyword `k` (outside functions).
fn has_keyword(s: &Specified, k: &str) -> bool {
    let mut l = Vec::new();
    super::shortest::leaves(s, &mut l);
    l.iter()
        .any(|l| matches!(l.kind, SpecKind::Keyword(w) if w == k))
}

/// The only leaf a value is (through references and alternatives).
fn only_leaf(s: &Specified) -> Option<&SpecKind> {
    match &s.kind {
        SpecKind::Inner(i) | SpecKind::Alternative(_, i) => only_leaf(i),
        SpecKind::Nested(..) | SpecKind::List(_) => None,
        k => Some(k),
    }
}

/// The only color a value is, if it is one.
fn only_color(s: &Specified) -> Option<&Color> {
    match only_leaf(s) {
        Some(SpecKind::Color(c)) => Some(c),
        _ => None,
    }
}

/// The only number a value is, if it is one.
fn only_number(s: &Specified) -> Option<f64> {
    match &s.kind {
        SpecKind::Number(v) => Some(*v),
        SpecKind::Inner(i) | SpecKind::Alternative(_, i) => only_number(i),
        _ => None,
    }
}

/// The only length a computed value is, if it is one, in px (a computed
/// length's unit is always px).
fn only_px(s: &Specified) -> Option<f64> {
    match &s.kind {
        SpecKind::Dimension(v, _) => Some(*v),
        SpecKind::Inner(i) | SpecKind::Alternative(_, i) => only_px(i),
        _ => None,
    }
}

/// `s` with its only leaf replaced by `kind` (a keyword computing to a
/// number or a length).
fn replace_leaf(s: &Specified, kind: SpecKind) -> Specified {
    let kind = match &s.kind {
        SpecKind::Inner(i) => SpecKind::Inner(Box::new(replace_leaf(i, kind))),
        SpecKind::Alternative(n, i) => SpecKind::Alternative(*n, Box::new(replace_leaf(i, kind))),
        _ => kind,
    };
    Specified { node: s.node, kind }
}

/// A length snapped as a border width (css-values-4 "snap a length as a
/// line width"), with one device pixel being one px.
pub fn snap_line_width(v: f64) -> f64 {
    // Towards zero, unless that makes a non-zero length zero.
    let t = v.trunc();
    if t == 0.0 && v != 0.0 {
        1.0f64.copysign(v)
    } else {
        t
    }
}

/// The computed `font-weight` for `bolder` or `lighter` given the
/// inherited weight (css-fonts-4 #relative-weights).
pub fn relative_weight(bolder: bool, w: f64) -> f64 {
    match (bolder, w) {
        (true, w) if w < 350.0 => 400.0,
        (true, w) if w < 550.0 => 700.0,
        (true, w) if w < 900.0 => 900.0,
        (false, w) if w < 100.0 => w,
        (false, w) if w < 550.0 => 100.0,
        (false, w) if w < 750.0 => 400.0,
        (false, _) => 700.0,
        (true, w) => w,
    }
}

/// The computed values of an element: `input` gives where each
/// longhand's value comes from, `parent` is its parent's computed values
/// (`None` for the root element) and `root` the root element's (`None`
/// for the root element itself).
pub fn compute_style<'a>(
    input: impl Fn(crate::property::LonghandId) -> Input<'a>,
    parent: Option<&ComputedStyle>,
    root: Option<&ComputedStyle>,
    env: &Environment,
) -> ComputedStyle {
    use crate::property::{LONGHANDS, longhand};
    let g = super::compiled();
    let initial = initial_values();
    let id = |name| longhand(name).expect("a longhand in the table") as usize;
    let parent_font = parent.map_or(MEDIUM, |p| p.font_size);
    let parent_lh = parent.map_or(MEDIUM * env.metrics.normal_line_height, |p| p.line_height);
    let (root_font, root_lh) =
        root.map_or((parent_font, parent_lh), |r| (r.font_size, r.line_height));
    let mut c = Context {
        font_size: parent_font,
        metrics: env.metrics,
        line_height: parent_lh,
        root_font_size: root_font,
        root_line_height: root_lh,
        root_metrics: env.metrics,
        viewport: env.viewport,
        vertical: false,
    };
    // Font-relative lengths in the font-affecting properties resolve
    // against the parent's font (css-values-4 #font-relative-lengths).
    let parent_ctx = c;
    let mut values: Vec<Option<Specified>> = vec![None; LONGHANDS.len()];
    // The value a longhand starts from, and whether it is inherited (an
    // inherited value is already computed).
    let start = |i: usize| -> (Specified, bool) {
        match input(i as crate::property::LonghandId) {
            Input::Value(s) => (s.clone(), false),
            Input::Inherit if parent.is_some() => {
                (parent.expect("checked").values[i].clone(), true)
            }
            Input::Initial | Input::Inherit => (initial[i].clone(), false),
        }
    };

    // font-size, against the parent's font (css-fonts-4 #font-size-prop).
    let fs = id("font-size");
    let (s, inherited) = start(fs);
    let size = if inherited {
        s
    } else {
        let v = keyword(&s).map(|k| match k {
            "larger" => parent_font * RELATIVE_SIZE_RATIO,
            "smaller" => parent_font / RELATIVE_SIZE_RATIO,
            "math" => parent_font,
            k => {
                MEDIUM
                    * ABSOLUTE_SIZES
                        .iter()
                        .find(|(n, _)| *n == k)
                        .expect("an absolute-size keyword")
                        .1
            }
        });
        match v {
            Some(v) => replace_leaf(&s, SpecKind::Dimension(v, unit_of("px").expect("px"))),
            None => compute(g, &s, &c, Some(parent_font)),
        }
    };
    let font_size = only_px(&size).unwrap_or(parent_font);
    values[fs] = Some(size);
    c.font_size = font_size;
    if root.is_none() {
        c.root_font_size = font_size;
    }

    // line-height: a percentage is of the element's font size; `lh` in
    // it is the parent's (css-values-4 #lh).
    let lh = id("line-height");
    let (s, inherited) = start(lh);
    let v = if inherited {
        s
    } else {
        compute(g, &s, &c, Some(font_size))
    };
    let line_height = if keyword(&v) == Some("normal") {
        env.metrics.normal_line_height * font_size
    } else if let Some(n) = only_number(&v) {
        n * font_size
    } else {
        only_px(&v).unwrap_or(parent_lh)
    };
    values[lh] = Some(v);
    c.line_height = line_height;
    if root.is_none() {
        c.root_line_height = line_height;
    }

    // font-weight: keywords are numbers (css-fonts-4 #font-weight-prop).
    let fw = id("font-weight");
    let (s, inherited) = start(fw);
    values[fw] = Some(if inherited {
        s
    } else {
        let parent_weight = parent
            .and_then(|p| only_number(&p.values[fw]))
            .unwrap_or(400.0);
        match keyword(&s) {
            Some(k) => {
                let w = match k {
                    "normal" => 400.0,
                    "bold" => 700.0,
                    "bolder" => relative_weight(true, parent_weight),
                    _ => relative_weight(false, parent_weight),
                };
                replace_leaf(&s, SpecKind::Number(w))
            }
            None => compute(g, &s, &parent_ctx, None),
        }
    });

    // color: its used value resolves `currentcolor` in it to the
    // parent's used color (css-color-4 #resolving-other-colors).
    let co = id("color");
    let (s, inherited) = start(co);
    let v = if inherited {
        s
    } else {
        compute(g, &s, &c, None)
    };
    let color = match only_color(&v) {
        Some(Color::Keyword(k)) if k == "currentcolor" => parent.map_or_else(
            || {
                only_color(&initial[co])
                    .expect("color's initial value is a color")
                    .clone()
            },
            |p| p.color.clone(),
        ),
        Some(col) => col.clone(),
        None => unreachable!("color's value is a <color>"),
    };
    values[co] = Some(v);

    for (i, l) in LONGHANDS.iter().enumerate() {
        if values[i].is_some() {
            continue;
        }
        let (s, inherited) = start(i);
        let v = if inherited {
            s
        } else if l.value == "<line-width>" {
            // css-backgrounds-3 <line-width>: thin, medium and thick are
            // 1px, 3px and 5px; the length snaps as a border width.
            let px = match keyword(&s) {
                Some("thin") => 1.0,
                Some("medium") => 3.0,
                Some("thick") => 5.0,
                _ => only_px(&compute(g, &s, &c, None)).unwrap_or(0.0),
            };
            replace_leaf(
                &s,
                SpecKind::Dimension(snap_line_width(px), unit_of("px").expect("px")),
            )
        } else if l.computed == "specified number, clamped to the range [0,1]" {
            // `<opacity-value>`: a percentage is the number it stands for
            // (css-color-4 #transparency).
            let v = compute(g, &s, &c, None);
            let n = match only_leaf(&v) {
                Some(SpecKind::Number(n)) => *n,
                Some(SpecKind::Percentage(p)) => p / 100.0,
                _ => unreachable!("<opacity-value> is a number or a percentage"),
            };
            replace_leaf(&v, SpecKind::Number(n.clamp(0.0, 1.0)))
        } else if l.name == "justify-items" && keyword(&s) == Some("legacy") {
            // css-align-3 #justify-items-property: "legacy" on its own is
            // the inherited value if that includes "legacy", else
            // "normal" (so also at the root, which inherits nothing).
            match parent.map(|p| &p.values[i]) {
                Some(p) if has_keyword(p, "legacy") => p.clone(),
                _ => replace_leaf(&s, SpecKind::Keyword("normal")),
            }
        } else if font_affecting(l) {
            compute(g, &s, &parent_ctx, None)
        } else {
            compute(g, &s, &c, None)
        };
        values[i] = Some(v);
    }
    ComputedStyle {
        values: values
            .into_iter()
            .map(|v| v.expect("every longhand"))
            .collect(),
        font_size,
        line_height,
        color,
    }
}

/// Whether a longhand is a font-affecting property (css-values-4
/// #font-relative-lengths: "Most properties defined in css-fonts-4 are
/// font-affecting properties"): here, every longhand css-fonts-4 defines.
/// Rejected: picking out the ones that change metrics, which the spec
/// doesn't list and the tests don't follow (`font-palette` resolves
/// against the parent there).
fn font_affecting(l: &crate::property::Longhand) -> bool {
    l.spec == "css-fonts-4"
}

/// The resolved value of a longhand (cssom-1 #resolved-values) as far as
/// it doesn't need layout: `line-height`'s is its used value unless it is
/// `normal`; a `letter-spacing` of zero resolves to `normal`, "for legacy
/// reasons" (css-text-4 #letter-spacing-property); and a `<color>`'s is its used value, so `currentcolor`
/// resolves to the used `color` (css-color-4 #resolving-color-values).
/// The properties whose resolved value is the used value only when the
/// element is rendered (`width`, `margin-top` and the rest) need layout,
/// and resolve to their computed value here.
pub fn resolved_value(id: crate::property::LonghandId, style: &ComputedStyle) -> Specified {
    let v = &style.values[id as usize];
    if crate::property::LONGHANDS[id as usize].name == "line-height"
        && let Some(n) = only_number(v)
    {
        return replace_leaf(
            v,
            SpecKind::Dimension(n * style.font_size, unit_of("px").expect("px")),
        );
    }
    if crate::property::LONGHANDS[id as usize].name == "letter-spacing" && only_px(v) == Some(0.0) {
        return replace_leaf(v, SpecKind::Keyword("normal"));
    }
    used_colors(v, &style.color)
}

/// A value with each `currentcolor` replaced by `color`.
fn used_colors(s: &Specified, color: &Color) -> Specified {
    let kind = match &s.kind {
        SpecKind::Color(Color::Keyword(k)) if k == "currentcolor" => SpecKind::Color(color.clone()),
        SpecKind::Nested(n, i) => SpecKind::Nested(*n, Box::new(used_colors(i, color))),
        SpecKind::Inner(i) => SpecKind::Inner(Box::new(used_colors(i, color))),
        SpecKind::Alternative(n, i) => SpecKind::Alternative(*n, Box::new(used_colors(i, color))),
        SpecKind::List(items) => SpecKind::List(
            items
                .iter()
                .map(|(n, i)| (*n, used_colors(i, color)))
                .collect(),
        ),
        k => k.clone(),
    };
    Specified { node: s.node, kind }
}

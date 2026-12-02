//! Computed values worked out by hand from the specs (the working is in
//! the comments). Each case computes a chain of elements, root first, from
//! their declarations, and checks the last element's resolved value of a
//! property, serialized.

use optimal_css::parse_component_values;
use optimal_style::property::{LonghandId, Target, longhand, target};
use optimal_style::values::computed::{
    ComputedStyle, Environment, FontMetrics, Input, compute_style, relative_weight, resolved_value,
    snap_line_width,
};
use optimal_style::values::serialize_specified;
use optimal_style::values::specified::Specified;
use optimal_wtf8::Wtf8;

const ENV: Environment = Environment {
    viewport: (800.0, 600.0),
    metrics: FontMetrics::FALLBACK,
};

/// Odd metrics, so each unit is told apart from the others.
const ODD: Environment = Environment {
    viewport: (1000.0, 400.0),
    metrics: FontMetrics {
        ex: 0.25,
        cap: 0.75,
        ch: 0.375,
        ic: 0.875,
        normal_line_height: 1.5,
    },
};

fn spec(prop: &str, value: &str) -> Specified {
    let Some(Target::Longhand(id)) = target(prop) else {
        panic!("{prop} is a longhand")
    };
    let (p, r) = parse_component_values(Wtf8::from_str(value));
    optimal_style::values::specified_value(Target::Longhand(id), p.values(r))
        .unwrap_or_else(|| panic!("{prop}: {value} is valid"))
}

/// The computed styles of a chain of elements, each given its
/// declarations ("inherit" as a value inherits).
fn chain(env: &Environment, decls: &[&[(&str, &str)]]) -> Vec<ComputedStyle> {
    let mut out: Vec<ComputedStyle> = Vec::new();
    for d in decls {
        let typed: Vec<(LonghandId, Option<Specified>)> = d
            .iter()
            .map(|(p, v)| {
                let id = longhand(p).expect("a longhand");
                (id, (*v != "inherit").then(|| spec(p, v)))
            })
            .collect();
        let input = |id: LonghandId| match typed.iter().find(|(i, _)| *i == id) {
            Some((_, Some(s))) => Input::Value(s),
            Some((_, None)) => Input::Inherit,
            None if optimal_style::property::LONGHANDS[id as usize].inherited => Input::Inherit,
            None => Input::Initial,
        };
        let c = compute_style(input, out.last(), out.first(), env);
        out.push(c);
    }
    out
}

/// The last element's resolved value of `prop`.
fn value(env: &Environment, decls: &[&[(&str, &str)]], prop: &str) -> String {
    let styles = chain(env, decls);
    serialize_specified(&resolved_value(
        longhand(prop).unwrap(),
        styles.last().unwrap(),
    ))
}

fn one(prop: &str, v: &str) -> String {
    value(&ENV, &[&[(prop, v)]], prop)
}

#[test]
fn absolute_lengths_are_px() {
    // css-values-4 #absolute-lengths: 1in = 96px = 2.54cm = 72pt = 6pc,
    // 1Q = 1/40cm.
    assert_eq!(one("margin-top", "1in"), "96px");
    assert_eq!(one("margin-top", "2.54cm"), "96px");
    assert_eq!(one("margin-top", "72pt"), "96px");
    assert_eq!(one("margin-top", "6pc"), "96px");
    assert_eq!(one("margin-top", "40Q"), "37.795276px");
    assert_eq!(one("margin-top", "0"), "0px");
    assert_eq!(one("margin-top", "-3px"), "-3px");
}

#[test]
fn relative_lengths_resolve_against_the_context() {
    // Root font-size 20px, its line-height 30px; the element's font-size
    // 10px and line-height normal (ODD: 1.5 × 10 = 15px). Viewport
    // 1000×400, horizontal: vi = vw = 10px, vb = vh = 4px.
    let root: &[(&str, &str)] = &[("font-size", "20px"), ("line-height", "30px")];
    let el: &[(&str, &str)] = &[("font-size", "10px"), ("line-height", "normal")];
    let m = |v: &str| {
        value(
            &ODD,
            &[root, &[el, &[("margin-top", v)]].concat()],
            "margin-top",
        )
    };
    assert_eq!(m("2em"), "20px");
    assert_eq!(m("2rem"), "40px");
    assert_eq!(m("4ex"), "10px"); // 4 × 0.25 × 10
    assert_eq!(m("4rex"), "20px"); // 4 × 0.25 × 20
    assert_eq!(m("4cap"), "30px"); // 4 × 0.75 × 10
    assert_eq!(m("4rcap"), "60px");
    assert_eq!(m("8ch"), "30px"); // 8 × 0.375 × 10
    assert_eq!(m("8rch"), "60px");
    assert_eq!(m("8ic"), "70px"); // 8 × 0.875 × 10
    assert_eq!(m("8ric"), "140px");
    assert_eq!(m("2lh"), "30px"); // 2 × 15
    assert_eq!(m("2rlh"), "60px"); // 2 × 30
    assert_eq!(m("3vw"), "30px");
    assert_eq!(m("3svw"), "30px");
    assert_eq!(m("3lvh"), "12px");
    assert_eq!(m("3dvi"), "30px");
    assert_eq!(m("3vb"), "12px");
    assert_eq!(m("3vmin"), "12px");
    assert_eq!(m("3vmax"), "30px");
}

#[test]
fn other_dimensions_take_their_canonical_unit() {
    // css-values-4 #angles: 1turn = 360deg, 100grad = 90deg.
    assert_eq!(one("font-style", "oblique 10grad"), "oblique 9deg");
    assert_eq!(one("font-style", "oblique 0.125turn"), "oblique 45deg");
}

#[test]
fn math_functions_compute() {
    // font-size 10px: calc(1em + 2px) = 12px, a single value without calc().
    let m = |v: &str| {
        value(
            &ENV,
            &[&[("font-size", "10px"), ("margin-top", v)]],
            "margin-top",
        )
    };
    assert_eq!(m("calc(1em + 2px)"), "12px");
    // A percentage of margin needs the containing block: kept.
    assert_eq!(m("calc(10% + 1em)"), "calc(10% + 10px)");
    // round() waits for a known em at specified-value time; now 10px.
    assert_eq!(m("round(up, 1em, 3px)"), "12px");
    // NaN censors to 0 (#calc-ieee).
    assert_eq!(m("calc(NaN * 1px)"), "0px");
    // An infinite length is clamped only by its range; margin has none.
    assert_eq!(m("calc(infinity * 1px)"), "calc(infinity * 1px)");
    // padding is [0,∞]: a negative result clamps to 0 (#calc-range).
    assert_eq!(
        value(
            &ENV,
            &[&[("padding-top", "calc(2px - 1em)")]],
            "padding-top"
        ),
        "0px"
    );
}

#[test]
fn integers_round_half_up() {
    // css-values-4 #integers: rounded to the nearest integer, halves
    // towards positive infinity.
    assert_eq!(one("orphans", "calc(2.5)"), "3");
    assert_eq!(one("orphans", "calc(3.49)"), "3");
    assert_eq!(one("z-index", "calc(-2.5)"), "-2");
    // orphans is [1,∞]: clamps before rounding.
    assert_eq!(one("orphans", "calc(-4)"), "1");
}

#[test]
fn colors_compute() {
    // css-color-4 #resolving-sRGB-values: named colors are sRGB;
    // transparent is transparent black; xyz is xyz-d65.
    assert_eq!(
        one("background-color", "rebeccapurple"),
        "rgb(102, 51, 153)"
    );
    assert_eq!(one("background-color", "transparent"), "rgba(0, 0, 0, 0)");
    assert_eq!(
        one("background-color", "color(xyz 0.1 0.2 0.3)"),
        "color(xyz-d65 0.1 0.2 0.3)"
    );
    // currentcolor resolves to the used color: the element's own...
    assert_eq!(
        value(
            &ENV,
            &[&[("color", "red"), ("background-color", "currentcolor")]],
            "background-color"
        ),
        "rgb(255, 0, 0)"
    );
    // Other keywords stay (system colors aren't resolved yet), in color
    // and elsewhere.
    assert_eq!(
        value(
            &ENV,
            &[
                &[("color", "red")],
                &[("color", "canvastext"), ("background-color", "canvas")]
            ],
            "color"
        ),
        "canvastext"
    );
    assert_eq!(
        value(
            &ENV,
            &[&[("color", "red"), ("background-color", "canvas")]],
            "background-color"
        ),
        "canvas"
    );
    // currentcolor elsewhere is the element's color, here a keyword, not
    // the parent's.
    assert_eq!(
        value(
            &ENV,
            &[
                &[("color", "red")],
                &[
                    ("color", "canvastext"),
                    ("background-color", "currentcolor")
                ]
            ],
            "background-color"
        ),
        "canvastext"
    );
    // ...and in color itself, the parent's.
    assert_eq!(
        value(
            &ENV,
            &[&[("color", "lime")], &[("color", "currentcolor")]],
            "color"
        ),
        "rgb(0, 255, 0)"
    );
}

#[test]
fn font_size() {
    let fs = |parent: &str, v: &str| {
        value(
            &ENV,
            &[&[("font-size", parent)], &[("font-size", v)]],
            "font-size",
        )
    };
    // css-fonts-4 #absolute-size-mapping: medium 16px, scaling factors.
    assert_eq!(fs("20px", "medium"), "16px");
    assert_eq!(fs("20px", "xx-small"), "9.6px"); // 3/5 × 16
    assert_eq!(fs("20px", "x-small"), "12px"); // 3/4 × 16
    assert_eq!(fs("20px", "small"), "14.222222px"); // 8/9 × 16
    assert_eq!(fs("20px", "large"), "19.2px"); // 6/5 × 16
    assert_eq!(fs("20px", "x-large"), "24px"); // 3/2 × 16
    assert_eq!(fs("20px", "xx-large"), "32px"); // 2 × 16
    assert_eq!(fs("20px", "xxx-large"), "48px"); // 3 × 16
    // <relative-size> by the ratio 1.2; math is the parent's size.
    assert_eq!(fs("12px", "larger"), "14.4px");
    assert_eq!(fs("12px", "smaller"), "10px");
    assert_eq!(fs("12px", "math"), "12px");
    // em and % are of the parent's font size.
    assert_eq!(fs("12px", "2em"), "24px");
    assert_eq!(fs("12px", "50%"), "6px");
    assert_eq!(fs("12px", "calc(50% + 1em)"), "18px");
    // rem on the root is the initial font size.
    assert_eq!(
        value(&ENV, &[&[("font-size", "2rem")]], "font-size"),
        "32px"
    );
}

#[test]
fn font_relative_units_in_font_properties_use_the_parent() {
    // css-values-4 #font-relative-lengths: em in a font-affecting property
    // is the parent's. Parent 10px, element 100px.
    let v = |prop: &str, val: &str| {
        value(
            &ENV,
            &[
                &[("font-size", "10px")],
                &[("font-size", "100px"), (prop, val)],
            ],
            prop,
        )
    };
    assert_eq!(v("font-weight", "calc(1em / 1px)"), "10");
    assert_eq!(
        v("font-style", "oblique calc(1em / 1px * 1deg)"),
        "oblique 10deg"
    );
    // Not in other properties.
    assert_eq!(v("margin-top", "1em"), "100px");
}

#[test]
fn font_weight() {
    let fw = |parent: &str, v: &str| {
        value(
            &ENV,
            &[&[("font-weight", parent)], &[("font-weight", v)]],
            "font-weight",
        )
    };
    assert_eq!(fw("100", "normal"), "400");
    assert_eq!(fw("100", "bold"), "700");
    assert_eq!(fw("bold", "bolder"), "900");
    assert_eq!(fw("bold", "lighter"), "400");
    // css-fonts-4 #relative-weights, each row's edges.
    let table: &[(f64, f64, f64)] = &[
        (1.0, 400.0, 1.0),
        (99.0, 400.0, 99.0),
        (100.0, 400.0, 100.0),
        (349.0, 400.0, 100.0),
        (350.0, 700.0, 100.0),
        (549.0, 700.0, 100.0),
        (550.0, 900.0, 400.0),
        (749.0, 900.0, 400.0),
        (750.0, 900.0, 700.0),
        (899.0, 900.0, 700.0),
        (900.0, 900.0, 700.0),
        (1000.0, 1000.0, 700.0),
    ];
    for &(w, b, l) in table {
        assert_eq!(relative_weight(true, w), b, "bolder {w}");
        assert_eq!(relative_weight(false, w), l, "lighter {w}");
    }
}

#[test]
fn line_height() {
    let lh = |v: &str| {
        value(
            &ENV,
            &[&[("font-size", "20px"), ("line-height", v)]],
            "line-height",
        )
    };
    // cssom-1 #resolved-values: normal stays; otherwise the used value.
    assert_eq!(lh("normal"), "normal");
    assert_eq!(lh("1.5"), "30px");
    assert_eq!(lh("150%"), "30px");
    assert_eq!(lh("2em"), "40px");
    // lh in line-height is the parent's line height (css-values-4):
    // parent 10px font, line-height 2 → 20px; 1.5lh = 30px.
    assert_eq!(
        value(
            &ENV,
            &[
                &[("font-size", "10px"), ("line-height", "2")],
                &[("font-size", "20px"), ("line-height", "1.5lh")]
            ],
            "line-height"
        ),
        "30px"
    );
    // lh in the root's line-height is the initial one: normal at 16px,
    // 1.2 × 16 = 19.2px; 2lh = 38.4px.
    assert_eq!(
        value(&ENV, &[&[("line-height", "2lh")]], "line-height"),
        "38.4px"
    );
    // A number inherits as a number, so the child uses its own size:
    // 3 × 7px.
    assert_eq!(
        value(
            &ENV,
            &[&[("line-height", "3")], &[("font-size", "7px")]],
            "line-height"
        ),
        "21px"
    );
}

#[test]
fn line_widths() {
    // css-backgrounds-3: thin, medium, thick are 1px, 3px, 5px.
    assert_eq!(one("border-top-width", "thin"), "1px");
    assert_eq!(one("border-top-width", "medium"), "3px");
    assert_eq!(one("outline-width", "thick"), "5px");
    // Snapped as a border width (css-values-4): above 1 towards zero,
    // between 0 and 1 up to 1.
    assert_eq!(one("border-top-width", "2.7px"), "2px");
    assert_eq!(one("border-top-width", "0.2px"), "1px");
    assert_eq!(one("border-top-width", "0px"), "0px");
    assert_eq!(snap_line_width(-0.5), -1.0);
    assert_eq!(snap_line_width(-2.5), -2.0);
    assert_eq!(snap_line_width(3.0), 3.0);
    assert_eq!(snap_line_width(f64::INFINITY), f64::INFINITY);
}

#[test]
fn opacity_clamps() {
    // "specified number, clamped to the range [0,1]"; a percentage is the
    // number it stands for.
    assert_eq!(one("opacity", "-2"), "0");
    assert_eq!(one("opacity", "2"), "1");
    assert_eq!(one("opacity", "50%"), "0.5");
    assert_eq!(one("opacity", "calc(25% * 2)"), "0.5");
}

#[test]
fn inherited_values_are_computed_values() {
    // The child inherits 2em as the parent's 20px, not as 2em of its own.
    assert_eq!(
        value(
            &ENV,
            &[
                &[("font-size", "10px"), ("letter-spacing", "2em")],
                &[("font-size", "30px")]
            ],
            "letter-spacing"
        ),
        "20px"
    );
}

//! Hand-worked serializations of specified values (cssom-1 "serialize a
//! CSS value", css-values-4 #calc-serialize, css-color-4
//! #serializing-color-values, and the rules of `values/shortest.rs`), at
//! csswg-drafts 7027ab6. Each expected string is worked out by hand from
//! the spec text, in the comment beside it, not copied from the code's
//! output.

use optimal_css::parse_component_values;
use optimal_style::property::target;
use optimal_style::values::serialize::{identifier, number, string, url};
use optimal_style::values::{serialize_specified, specified_value};
use optimal_wtf8::Wtf8;

/// The serialization of `value` as a specified value of `prop`.
fn ser(prop: &str, value: &str) -> String {
    let t = target(prop).expect("a known property");
    let (parsed, range) = parse_component_values(Wtf8::from_str(value));
    let v = specified_value(t, parsed.values(range))
        .unwrap_or_else(|| panic!("{prop}: {value} should be valid"));
    serialize_specified(&v)
}

#[track_caller]
fn is(prop: &str, value: &str, want: &str) {
    assert_eq!(ser(prop, value), want, "{prop}: {value}");
}

fn ident(s: &str) -> String {
    let mut out = String::new();
    identifier(&mut out, s);
    out
}

fn quoted(s: &str) -> String {
    let mut out = String::new();
    string(&mut out, s);
    out
}

#[test]
fn numbers() {
    assert_eq!(number(0.0), "0");
    // A value that rounds to zero is not negative.
    assert_eq!(number(-0.0), "0");
    assert_eq!(number(-0.0000004), "0");
    assert_eq!(number(1.5), "1.5");
    assert_eq!(number(-1.5), "-1.5");
    assert_eq!(number(0.1 + 0.2), "0.3");
    assert_eq!(number(123.4567894), "123.456789");
    assert_eq!(number(123.4567896), "123.45679");
    // The carry runs into the integer part.
    assert_eq!(number(0.9999996), "1");
    assert_eq!(number(-9.9999996), "-10");
    // No scientific notation, however large or small.
    assert_eq!(number(1e21), "1000000000000000000000");
    assert_eq!(number(0.000001), "0.000001");
    // 0.0000005 is not exact: the nearest double is just below it.
    assert_eq!(number(0.0000005), "0");
    // 0.0078125 is 2^-7, an exact tie at the 7th decimal: towards +∞.
    assert_eq!(number(0.0078125), "0.007813");
    assert_eq!(number(-0.0078125), "-0.007812");
    // 3 * 2^-7 = 0.0234375, also a tie.
    assert_eq!(number(0.0234375), "0.023438");
    assert_eq!(number(-0.0234375), "-0.023437");
    // Just past the tie, both signs round away from zero.
    assert_eq!(number(-0.007812500001), "-0.007813");
}

#[test]
fn identifiers_and_strings() {
    assert_eq!(ident("abc"), "abc");
    assert_eq!(ident("--x"), "--x");
    assert_eq!(ident("-_"), "-_");
    assert_eq!(ident("é"), "é");
    // A digit first, or after a leading hyphen, as a code point.
    assert_eq!(ident("1a"), "\\31 a");
    assert_eq!(ident("-1"), "-\\31 ");
    assert_eq!(ident("a1"), "a1");
    // A lone hyphen is escaped; a hyphen with more is not.
    assert_eq!(ident("-"), "\\-");
    assert_eq!(ident("-a"), "-a");
    assert_eq!(ident("\0"), "\u{FFFD}");
    assert_eq!(ident("a\u{1}"), "a\\1 ");
    assert_eq!(ident("a\u{7f}"), "a\\7f ");
    assert_eq!(ident("a b"), "a\\ b");
    assert_eq!(ident("a.b"), "a\\.b");

    assert_eq!(quoted("a"), "\"a\"");
    assert_eq!(quoted("a\"b\\c"), "\"a\\\"b\\\\c\"");
    assert_eq!(quoted("\n"), "\"\\a \"");
    assert_eq!(quoted("\0"), "\"\u{FFFD}\"");
    assert_eq!(quoted("'é"), "\"'é\"");
    let mut u = String::new();
    url(&mut u, "a b\"");
    assert_eq!(u, "url(\"a b\\\"\")");
}

#[test]
fn component_values() {
    // Keywords in lowercase.
    is("display", "BLOCK", "block");
    // A unitless zero <length> keeps a unit.
    is("width", "0", "0px");
    is("margin-top", "-0", "0px");
    // Units lowercase.
    is("width", "1PX", "1px");
    is("width", "1.50Em", "1.5em");
    is("opacity", "1e1", "10");
    is("z-index", "+3", "3");
    // A <zero> where <angle> is offered is 0deg.
    is("transform", "rotate(0)", "rotate(0deg)");
    // Functions lowercase, one space after each comma.
    is("transform", "TRANSLATE(1px,2px)", "translate(1px, 2px)");
    // || in grammar order: first || [ force-end | allow-end ] || last.
    is("hanging-punctuation", "last first", "first last");
    // A <string> in double quotes.
    is("quotes", "'a' 'b'", "\"a\" \"b\"");
}

#[test]
fn calc_trees() {
    // Same units combine; absolute lengths are px.
    is("width", "calc(1px + 2px)", "calc(3px)");
    is("width", "calc(1in + 1px)", "calc(97px)");
    is(
        "transform",
        "rotate(calc(1rad - 1rad + 0.25turn))",
        "rotate(calc(90deg))",
    );
    is("transform", "rotate(calc(1turn))", "rotate(calc(360deg))");
    // Order: percentages, then dimensions by unit; subtraction written
    // with " - ".
    is("width", "calc(1em + 10% - 2px)", "calc(10% + 1em - 2px)");
    // A number times a sum of numeric values distributes.
    is("width", "calc(2 * (1em + 1px))", "calc(2em + 2px)");
    is("width", "calc(1px * 2 / 4)", "calc(0.5px)");
    // Zero terms are kept (they can't be removed from a Sum).
    is("width", "calc(1px + 0%)", "calc(0% + 1px)");
    // Infinities and NaN, in the canonical unit.
    is("width", "calc(infinity * 1px)", "calc(infinity * 1px)");
    is("width", "calc(1px / 0)", "calc(infinity * 1px)");
    is("margin-top", "calc(-1px / 0)", "calc(-infinity * 1px)");
    is("margin-top", "calc(NaN * 1in)", "calc(NaN * 1px)");
    is("opacity", "calc(0 / 0)", "calc(NaN)");
    is("opacity", "calc(-infinity)", "calc(-infinity)");
    // e and pi are numbers.
    is("opacity", "calc(e - e)", "calc(0)");
    is("opacity", "calc(pi * 0)", "calc(0)");
}

#[test]
fn math_functions() {
    // Known arguments resolve, and a numeric root is inside calc().
    is("width", "min(1px, 2px)", "calc(1px)");
    is("width", "max(1in, 1px)", "calc(96px)");
    is("width", "clamp(1px, 5px, 3px)", "calc(3px)");
    // Relative lengths in one unit compare for min/max/clamp.
    is("width", "min(1em, 2em)", "calc(1em)");
    // Mixed: kept, the known ones combined.
    is("width", "min(1em, 1px)", "min(1em, 1px)");
    is("width", "max(1em, 1px, 2px)", "max(1em, 2px)");
    // round(): nearest rounds a tie towards +∞; the strategy is written
    // unless it is nearest.
    is("margin-top", "round(7px, 2px)", "calc(8px)");
    is("margin-top", "round(-7px, 2px)", "calc(-6px)");
    is("margin-top", "round(down, 7px, 2px)", "calc(6px)");
    is("margin-top", "round(up, 7px, 2px)", "calc(8px)");
    is("margin-top", "round(to-zero, -7px, 2px)", "calc(-6px)");
    is("margin-top", "round(nearest, 1em, 2px)", "round(1em, 2px)");
    is("margin-top", "round(up, 1em, 2px)", "round(up, 1em, 2px)");
    // mod() takes the sign of the divisor, rem() of the dividend.
    is("margin-top", "mod(-7px, 2px)", "calc(1px)");
    is("margin-top", "rem(-7px, 2px)", "calc(-1px)");
    is("margin-top", "mod(7px, -2px)", "calc(-1px)");
    // A zero divisor: NaN.
    is("margin-top", "mod(7px, 0px)", "calc(NaN * 1px)");
    // Exponential functions.
    is("opacity", "pow(2, 3)", "calc(8)");
    is("opacity", "pow(1, infinity)", "calc(NaN)");
    is("opacity", "sqrt(-1)", "calc(NaN)");
    is("width", "hypot(3px, 4px)", "calc(5px)");
    is("opacity", "log(8, 2)", "calc(3)");
    is("opacity", "exp(0)", "calc(1)");
    // Trigonometry: tan() at its asymptotes in degrees is exact.
    is("opacity", "tan(90deg)", "calc(infinity)");
    is("opacity", "tan(-90deg)", "calc(-infinity)");
    // Grads and turns convert to degrees exactly at the asymptotes.
    is("opacity", "tan(100grad)", "calc(infinity)");
    is("opacity", "tan(0.75turn)", "calc(-infinity)");
    is("opacity", "tan(calc(45deg + 45deg))", "calc(infinity)");
    is("opacity", "sin(90deg)", "calc(1)");
    is("opacity", "cos(0.5turn)", "calc(-1)");
    is("transform", "rotate(atan2(1, 1))", "rotate(calc(45deg))");
    is("transform", "rotate(acos(2))", "rotate(calc(NaN * 1deg))");
    // Negating a sum negates its terms: 1px - 1em - 2px.
    is("margin-top", "calc(1px - (1em + 2px))", "calc(-1em - 1px)");
    // Unit algebra: px * px / px is px; px * px / px / px is a number.
    is("width", "calc(6px * 2px / 4px)", "calc(3px)");
    is("opacity", "calc(2px * 3px / 1px / 1px)", "calc(6)");
    // Numbers multiply into one, wherever they stand.
    is("width", "calc(2 * 1em * 3)", "calc(6em)");
    is("width", "calc(1em * 2 / 1px * 1px)", "calc(2em)");
    // sin() in other angle units; log() base 1 is NaN, and log(0) is −∞
    // even for a base below 1.
    is("opacity", "sin(30deg)", "calc(0.5)");
    is("opacity", "sin(100grad)", "calc(1)");
    is("opacity", "log(8, 1)", "calc(NaN)");
    is("opacity", "log(0, 0.5)", "calc(-infinity)");
    // sign() of zero is that zero; a literal -0 is 0⁺.
    is("opacity", "sign(0)", "calc(0)");
    is("opacity", "sign(-0)", "calc(0)");
    // Sign-related.
    is("opacity", "abs(-2)", "calc(2)");
    is("opacity", "sign(-5)", "calc(-1)");
    is("width", "abs(-1em)", "calc(1em)");
    is(
        "margin-top",
        "calc(1px * sign(1em - 18px))",
        "calc(1px * sign(1em - 18px))",
    );
}

#[test]
fn colors() {
    // Keywords keep their keyword, lowercase.
    is("color", "RED", "red");
    is("color", "currentColor", "currentcolor");
    is("color", "Canvas", "canvas");
    is("color", "Transparent", "transparent");
    // Hex: 8-bit components; a hex alpha by the legacy byte rule (128 is
    // 0.50196, and 0.5 * 255 = 127.5 rounds back to 128).
    is("color", "#FF0000", "rgb(255, 0, 0)");
    is("color", "#f00", "rgb(255, 0, 0)");
    is("color", "#ff000080", "rgba(255, 0, 0, 0.5)");
    is("color", "#ff000033", "rgba(255, 0, 0, 0.2)");
    is("color", "#ff0000ff", "rgb(255, 0, 0)");
    // css-color-4's own examples: 237 is 93 * 2.55 rounded, so 0.93; 236
    // has no such integer, and 236 / 0.255 = 925.49 rounds to 925.
    is("color", "#ff0000ed", "rgba(255, 0, 0, 0.93)");
    is("color", "#ff0000ec", "rgba(255, 0, 0, 0.925)");
    is("color", "#ff000000", "rgba(255, 0, 0, 0)");
    is("color", "#ff000001", "rgba(255, 0, 0, 0.004)");
    // rgb(): clamped, rounded half up; percentages of 255.
    is("color", "rgb(300 -10 127.5)", "rgb(255, 0, 128)");
    is("color", "rgb(10% 20% 30%)", "rgb(26, 51, 77)");
    is("color", "rgba(1, 2, 3, 150%)", "rgb(1, 2, 3)");
    is("color", "rgb(1 2 3 / 0.25)", "rgba(1, 2, 3, 0.25)");
    is("color", "rgb(1 2 3 / -1)", "rgba(1, 2, 3, 0)");
    // hsl(): S 100%, L 25%: chroma 0.5, green 0.5, 127.5 rounds to 128.
    is("color", "hsl(120 100% 25%)", "rgb(0, 128, 0)");
    is("color", "hsl(480deg 100% 25%)", "rgb(0, 128, 0)");
    // hwb(): whiteness + blackness >= 100% is the gray w / (w + b).
    is("color", "hwb(0 0% 0%)", "rgb(255, 0, 0)");
    is("color", "hwb(0 60% 60%)", "rgb(128, 128, 128)");
    // Hue in turns: 0.5turn is 180deg, cyan.
    is("color", "hsl(0.5turn 100% 50%)", "rgb(0, 255, 255)");
    // L above 50%: a = S * min(L, 1 - L) = 0.25; green L + a = 1, red and
    // blue L - a = 0.5, 127.5 rounds to 128.
    is("color", "hsl(120 100% 75%)", "rgb(128, 255, 128)");
    // Not resolvable yet (sign() of a relative length): the modern
    // syntax. Literals become numbers clamped as when resolved (sRGB to
    // [0, 255], percentages of 255; hsl() saturation to at least 0, the
    // only hsl() clamp css-color-4 makes); a math function that resolved
    // to a value loses its calc() ("for historical reasons"); the hue is
    // normalized.
    is(
        "color",
        "rgb(calc(10) sign(1em - 1px) 300)",
        "rgb(10 sign(1em - 1px) 255)",
    );
    is(
        "color",
        "rgb(50% sign(1em - 1px) -5%)",
        "rgb(127.5 sign(1em - 1px) 0)",
    );
    is(
        "color",
        "hsl(400 calc(10% * sign(1em - 1px)) -5%)",
        "hsl(40 calc(10% * sign(1em - 1px)) -5)",
    );
    is(
        "color",
        "hsl(400 -5% calc(10% * sign(1em - 1px)))",
        "hsl(40 0 calc(10% * sign(1em - 1px)))",
    );
    is(
        "color",
        "rgb(1 sign(1em - 1px) 3 / calc(0.5))",
        "rgb(1 sign(1em - 1px) 3 / 0.5)",
    );
    is(
        "color",
        "rgb(1 sign(1em - 1px) 3 / calc(1))",
        "rgb(1 sign(1em - 1px) 3)",
    );
    is(
        "color",
        "rgb(1 sign(1em - 1px) 3 / sign(1em - 1px))",
        "rgb(1 sign(1em - 1px) 3 / sign(1em - 1px))",
    );
    // `none` with an unresolved component: still the modern syntax, the
    // none kept.
    is(
        "color",
        "rgb(none calc(10 * sign(1em - 1px)) 0)",
        "rgb(none calc(10 * sign(1em - 1px)) 0)",
    );
    // `none` with the rest resolved: hsl() saturation floored, hwb() not.
    is("color", "hsl(none -10% 50%)", "hsl(none 0% 50%)");
    is("color", "hwb(none -10% 50%)", "hwb(none -10% 50%)");
    // A missing component keeps the modern form.
    is("color", "rgb(none 0 0)", "color(srgb none 0 0)");
    // lab(): L by 100, a and b by 125; L clamped at 0.
    is("color", "lab(50% 125% -125%)", "lab(50 156.25 -156.25)");
    is("color", "lab(-10 0 0)", "lab(0 0 0)");
    // lch(): C clamped at 0, hue normalized.
    is("color", "lch(50 -5 400deg)", "lch(50 0 40)");
    // oklab(): L by 1, a and b by 0.4.
    is("color", "oklab(50% 100% 0)", "oklab(0.5 0.4 0)");
    is("color", "oklch(1 0 -90)", "oklch(1 0 270)");
    // color(): percentages as numbers; an alpha of 1 is left out.
    is(
        "color",
        "color(srgb 50% 1 0 / 0.5)",
        "color(srgb 0.5 1 0 / 0.5)",
    );
    is(
        "color",
        "color(display-p3 0 0 0 / 1)",
        "color(display-p3 0 0 0)",
    );
}

#[test]
fn shorter_forms() {
    // display: the Short 'display' column.
    is("display", "inline flow-root", "inline-block");
    is("display", "block flow list-item", "list-item");
    is("display", "inline flow", "inline");
    is("display", "ruby", "ruby");
    is("display", "run-in", "run-in");
    // first baseline is baseline.
    is("justify-self", "first baseline", "baseline");
    is("justify-self", "last baseline", "last baseline");
    // <opacity-value>: a literal percentage is the number.
    is("opacity", "50%", "0.5");
    is("opacity", "calc(50%)", "calc(50%)");
    // <position>: one component gets the implied center.
    is("background-position", "left", "left center");
    is("background-position", "top", "center top");
    is("background-position", "10px", "10px center");
    is("background-position", "top left", "left top");
    // A 3-value <bg-position> keeps its omitted offset omitted.
    is("background-position", "left 10px top", "left 10px top");
    // background-size: always two values.
    is("background-size", "1px", "1px auto");
    is("background-size", "auto 1px", "auto 1px");
    // <repeat-style>: the one-keyword forms.
    is("background-repeat", "repeat no-repeat", "repeat-x");
    is("background-repeat", "no-repeat repeat", "repeat-y");
    is("background-repeat", "space space", "space");
    is("background-repeat", "round space", "round space");
    is("background-repeat", "repeat-x", "repeat-x");
    // radial-gradient(): ellipse and farthest-corner are the defaults; a
    // single length makes the circle implied.
    is(
        "background-image",
        "radial-gradient(circle 10px, red, blue)",
        "radial-gradient(10px, red, blue)",
    );
    is(
        "background-image",
        "radial-gradient(ellipse farthest-corner, red, blue)",
        "radial-gradient(red, blue)",
    );
    is(
        "background-image",
        "radial-gradient(circle, red, blue)",
        "radial-gradient(circle, red, blue)",
    );
    // linear-gradient(): to bottom is the default, and so are 0% and 100%
    // at the ends.
    is(
        "background-image",
        "linear-gradient(to bottom, red 0%, blue 100%)",
        "linear-gradient(red, blue)",
    );
    is(
        "background-image",
        "linear-gradient(180deg, red, blue)",
        "linear-gradient(red, blue)",
    );
    // Only 180deg is the default direction.
    is(
        "background-image",
        "linear-gradient(10deg, red, blue)",
        "linear-gradient(10deg, red, blue)",
    );
    // The interpolation method stays; a corner is not `to bottom`.
    is(
        "background-image",
        "linear-gradient(to bottom in srgb, red, blue)",
        "linear-gradient(in srgb, red, blue)",
    );
    is(
        "background-image",
        "linear-gradient(to bottom left, red, blue)",
        "linear-gradient(to left bottom, red, blue)",
    );
    // Two positions stay; 0% only at the start, 100% only at the end; a
    // hint is not a stop.
    is(
        "background-image",
        "linear-gradient(red 0% 10%, blue 100%)",
        "linear-gradient(red 0% 10%, blue)",
    );
    is(
        "background-image",
        "linear-gradient(red 100%, blue 0%)",
        "linear-gradient(red 100%, blue 0%)",
    );
    is(
        "background-image",
        "linear-gradient(red 0%, 25%, blue 100%)",
        "linear-gradient(red, 25%, blue)",
    );
    is(
        "background-image",
        "linear-gradient(red 100%)",
        "linear-gradient(red 100%)",
    );
    is(
        "background-image",
        "repeating-linear-gradient(180deg, red 0%, blue 100%)",
        "repeating-linear-gradient(red, blue)",
    );
    is(
        "background-image",
        "linear-gradient(to top, red, blue)",
        "linear-gradient(to top, red, blue)",
    );
    // font-family: a string of plain identifiers is the identifiers; a
    // generic name, or one that can't be identifiers, stays a string.
    is(
        "font-family",
        "\"Times New Roman\", serif",
        "Times New Roman, serif",
    );
    is("font-family", "\"serif\"", "\"serif\"");
    is("font-family", "\"a  b\"", "\"a  b\"");
    is("font-family", "\"1abc\"", "\"1abc\"");
    // font-feature-settings: on and 1 are left out, off is 0.
    is("font-feature-settings", "\"liga\" on", "\"liga\"");
    is("font-feature-settings", "\"liga\" off", "\"liga\" 0");
    is("font-feature-settings", "\"liga\" 2", "\"liga\" 2");
    // font-language-override: trailing spaces pad anyway.
    is("font-language-override", "\"ab  \"", "\"ab\"");
    is("font-language-override", "\" ab\"", "\" ab\"");
    // symbols(): symbolic is the default system.
    is(
        "list-style-type",
        "symbols(symbolic \"*\")",
        "symbols(\"*\")",
    );
    is(
        "list-style-type",
        "symbols(cyclic \"*\")",
        "symbols(cyclic \"*\")",
    );
    // image-set(): a string is a URL.
    is(
        "background-image",
        "image-set(\"a.png\" 1x)",
        "image-set(url(\"a.png\") 1x)",
    );
}

//! Substitution worked out by hand from css-variables-2 and css-values-5
//! appendix A: the specs' own examples, argument grammar, how pieces join,
//! variable units, early invocation, input that ends in the middle of a
//! value, and the limits.

mod common;

use common::computed::compute;
use common::tree::{HTML, Tree};
use optimal_style::substitution::{MAX_TEXT, MAX_WORK};
use optimal_style::{Origin, Style, StyleAttribute, StyleSet};
use optimal_wtf8::Wtf8;

/// The computed value of `property` on a `p` with this style attribute, in
/// a `body` with `outer`.
fn on(outer: &str, style: &str, property: &str) -> String {
    let mut t = Tree::new(true, "html");
    let body = t.add(0, HTML, "body", &[("style", outer)]);
    let p = t.add(body, HTML, "p", &[("style", style)]);
    compute(&[], &t, &[])[p].get(property).expect("a longhand")
}

/// The computed value of `--r` with these declarations.
fn r(style: &str) -> String {
    on("", style, "--r")
}

/// Whether a declaration is kept by the parser.
fn valid(declaration: &str) -> bool {
    let a = StyleAttribute::parse(Wtf8::from_str(declaration));
    !a.decls.is_empty()
}

#[test]
fn the_specs_examples() {
    // css-variables-2 #using-variables.
    let vars = "--main-color: #06c; --accent: calc(var(--x)*2); --x: 1px";
    assert_eq!(r(&format!("{vars}; --r: var(--accent)")), "calc(1px*2)");
    // `var()` isn't replaced in a name.
    assert!(!valid("var(--side): 20px"));
    // The fallback allows commas.
    assert_eq!(r("--r: var(--foo, red, blue)"), "red, blue");
    // #cycles: both are invalid, and so is what only refers to them.
    let cycle = "--one: calc(var(--two) + 20px); --two: calc(var(--one) - 20px)";
    assert_eq!(on("", cycle, "--one"), "");
    assert_eq!(on("", cycle, "--two"), "");
    assert_eq!(r(&format!("{cycle}; --r: var(--one)")), "");
    assert_eq!(r(&format!("{cycle}; --r: var(--one, ok)")), "ok");
    // A cycle is only between the properties of one element.
    assert_eq!(on("--one: 1", "--r: var(--one)", "--r"), "1");
    assert_eq!(on("--r: 1", "--r: var(--r)", "--r"), "");
    // css-values-5 #substitution: a fallback in a cycle doesn't help.
    let three = "--one: var(--two); --two: var(--three, baz); --three: var(--one)";
    for p in ["--one", "--two", "--three"] {
        assert_eq!(on("", three, p), "");
    }
    // The name may be substituted.
    let named = "--other: 10px; --myvar: --other; --r: var(var(--myvar))";
    assert_eq!(r(named), "10px");
    // #resolve-property: 20 and px are two tokens.
    assert_eq!(r("--gap: 20; --r: var(--gap)px"), "20/**/px");
    let calc = "--gap: 20; margin-top: calc(var(--gap) * 1px)";
    assert_eq!(on("", calc, "margin-top"), "20px");
    // #invalid-substitution: the winner is invalid when it is computed, and
    // the declarations it beat don't come back.
    let bad = "background-color: red; --n: 20px; background-color: var(--n)";
    assert_eq!(on("", bad, "background-color"), "rgba(0, 0, 0, 0)");
    let inherits = "color: red; --n: 20px; color: var(--n)";
    assert_eq!(on("color: blue", inherits, "color"), "rgb(0, 0, 255)");
    // #long-substitution's --prop4.
    let laugh =
        "--p1: lol; --p2: var(--p1) var(--p1); --p3: var(--p2) var(--p2); --r: var(--p3) var(--p3)";
    assert_eq!(r(laugh), ["lol"; 8].join(" "));
}

#[test]
fn a_custom_property_keeps_its_text() {
    // Comments inside, number formats, case and escapes stay; whitespace
    // around the value doesn't.
    let text = r"A /* c */ 1.50E+3 #FFF url( x ) 'q' \41 b";
    assert_eq!(r(&format!("--r:  {text}  ")), text);
    assert_eq!(
        r(&format!("--a: {text}; --r: [var(--a)]")),
        format!("[{text}]")
    );
    // Whitespace that substitution puts at the ends goes too.
    assert_eq!(r("--r: var(--none,  a  )"), "a");
    assert_eq!(r("--e:; --r: var(--e) a var(--e)"), "a");
    // An empty value is a value.
    assert_eq!(r("--e:; --r: var(--e, x)"), " ");
    assert_eq!(r("--e:; --r: a var(--e, x) b"), "a  b");
}

#[test]
fn pieces_join_as_the_tokens_they_were() {
    let join = |a: &str, b: &str| r(&format!("--a:{a};--b:{b};--r:var(--a)var(--b)"));
    // css-syntax-3's serialization table, a row at a time.
    let names = ["a", "f()", "url(x)", "-->"];
    let numbers = ["1", "1%", "1px"];
    let apart = |a: &str, bs: &[&str]| {
        for b in bs {
            assert_eq!(join(a, b), format!("{a}/**/{b}"), "{a} and {b}");
        }
    };
    let together = |a: &str, bs: &[&str]| {
        for b in bs {
            assert_eq!(join(a, b), format!("{a}{b}"), "{a} and {b}");
        }
    };
    apart("a", &names);
    apart("a", &numbers);
    apart("a", &["-", "()"]);
    together("a", &["*", "%", "#h", "@k", "[]", ".", "'s'"]);
    for a in ["@k", "#h", "1px", "#", "-"] {
        apart(a, &names);
        apart(a, &numbers);
        apart(a, &["-"]);
        together(a, &["()", "*", "%", ".", "+"]);
    }
    apart("1", &names);
    apart("1", &numbers);
    apart("1", &["%"]);
    together("1", &["-", "()", "*"]);
    apart("@", &names);
    apart("@", &["-"]);
    together("@", &numbers);
    together("@", &["()", "*"]);
    for a in [".", "+"] {
        apart(a, &numbers);
        together(a, &names);
        together(a, &["-", "()", "%"]);
    }
    apart("/", &["*"]);
    together("/", &names);
    together("/", &["/", "1", "-"]);
    // Everything else joins as it is.
    for a in ["1%", "f()", "'s'", "url(x)", "[]", "-->", "*", ","] {
        together(a, &names);
        together(a, &numbers);
    }
    // What the table leaves out: `--` and `>`, `<!` and `--`.
    apart("--", &[">"]);
    together("--a", &[">"]);
    together("a", &[">"]);
    assert_eq!(r("--b:--b;--r:(<!var(--b))"), "(<!/**/--b)");
    // A hex escape at the end would take the space after it.
    assert_eq!(r(r"--a:\66;--r:var(--a) b"), r"\66/**/ b");
    assert_eq!(r("--a:f;--r:var(--a) b"), "f b");
    // A backslash is only a token in front of a newline.
    assert_eq!(r("--a:\\\n;--r:var(--a)b"), "\\\nb");
    // A comment already between them is enough, and an empty piece
    // changes nothing.
    assert_eq!(r("--a:a;--r:var(--a)/* c */var(--a)"), "a/* c */a");
    assert_eq!(r("--a:a;--e:;--r:var(--a)var(--e)var(--a)"), "a/**/a");
}

#[test]
fn argument_grammar() {
    for v in [
        "var(--a)",
        "var( --a )",
        "var(--a,)",
        "var(--a, )",
        "var(--a,,)",
        "var(--a, {})",
        "var(--a, { x, y } )",
        "var(--a, x {y})",
        "var({--a})",
        "var( {--a} , x)",
        "var({--a, --b})",
        "var(--a (;))",
        "var(--a, (!))",
        "var(x)",
        "var(...var(--a))",
        "[ { f(var(--a)) } ]",
        "VAR(--a)",
    ] {
        assert!(valid(&format!("width: {v}")), "{v}");
        assert!(valid(&format!("--x: {v}")), "{v}");
    }
    for v in [
        "var()",
        "var( )",
        "var({})",
        "var({ })",
        "var(,)",
        "var(, x)",
        "var(--a {})",
        "var({--a} --b)",
        "var({--a} {--b}, c)",
        "var(--a;)",
        "var(--a!)",
        "var({--a;})",
        "var(--a, ;)",
        "var(--a, x!)",
        "var(--a, {!})",
        "var(--a, {x} y)",
        "var(--a, {x} {y})",
        "f(var())",
        "var(--a, var())",
        "var(--a) ]",
        "var(--a) (])",
        "var(--a) url(a b)",
        "var(--a) ! x",
    ] {
        assert!(!valid(&format!("width: {v}")), "{v}");
        assert!(!valid(&format!("--x: {v}")), "{v}");
    }
    // Without anything to substitute, a custom property is still a
    // <declaration-value>.
    assert!(valid("--x: (;) [!]") && valid("--x:"));
    for v in ["a!", ")", "(])", "url(a b)", "'\n'"] {
        assert!(!valid(&format!("--x: {v}")), "{v}");
    }
    // `--` alone names nothing.
    assert!(!valid("--: x"));
    assert_eq!(r("--r: var(--, x)"), "x");
}

#[test]
fn names_and_fallbacks() {
    // Names are case-sensitive, and escapes are resolved.
    assert_eq!(r("--a: 1; --A: 2; --r: var(--A) var(--\\61)"), "2 1");
    // `{}` around an argument isn't part of it.
    assert_eq!(r("--a: 1; --r: var({--a})"), "1");
    assert_eq!(r("--r: var(--n, {x, y})z"), "x, y/**/z");
    assert_eq!(r("--r: var(--n, a {b})"), "a {b}");
    // A name that isn't one uses the fallback.
    for name in ["x", "--a --a", "'--a'", "{--a, --b}", "--a ()", "2px"] {
        assert_eq!(r(&format!("--a: 1; --b: 2; --r: var({name}, no)")), "no");
    }
    // The name's own var() may have a fallback.
    assert_eq!(r("--a: 1; --r: var(var(--n, --a))"), "1");
    assert_eq!(r("--r: var(var(--n), no)"), "no");
    // A fallback isn't looked at when it isn't needed.
    assert_eq!(r("--a: 1; --r: var(--a, var(--r))"), "1");
    // But a name is a dependency.
    assert_eq!(on("", "--a: --a; --b: var(var(--c)); --c: --b", "--b"), "");
    // Functions that aren't replaced yet have no value.
    assert_eq!(r("--r: env(x, y)"), "");
    assert_eq!(r("--r: var(--n, --f(1))"), "");
    assert_eq!(r("--r: var(env(x), y)"), "y");
}

#[test]
fn the_whole_value_is_gone_through_for_cycles() {
    // --a is invalid either way, but its second reference still puts it in
    // a cycle with --b, whose fallback then doesn't count.
    assert_eq!(
        on("", "--a: var(--n) var(--b); --b: var(--a, x)", "--b"),
        ""
    );
    // Entered from the middle: --c reaches the cycle of --a and --b and
    // is reached from it, though it finishes first.
    let d = "--a: var(--c, 1) var(--b, 1); --b: var(--c, 1); --c: var(--a, 1)";
    for p in ["--a", "--b", "--c"] {
        assert_eq!(on("", d, p), "", "{p}");
    }
    // --d is reached from the cycle and not in it.
    let d = "--a: var(--b); --b: var(--a) var(--d); --d: var(--n, 1)";
    assert_eq!(on("", d, "--d"), "1");
}

#[test]
fn early_invocation() {
    // `...` before the function: it is replaced before the arguments are
    // split, so its value may hold the comma.
    assert_eq!(r("--args: --n, x; --r: var(...var(--args))"), "x");
    assert_eq!(r("--args: --n, x; --r: var(var(--args), y)"), "y");
    assert_eq!(r("--args: --n, x; --r: var( ...var(--args) y)"), "x y");
    // Inside a block too, but not inside another function's arguments,
    // where it is that one's.
    assert_eq!(r("--b: b; --r: var(--n, (...var(--b)))"), "(b)");
    let nested = "--args: --n, x; --b: 1; --r: var(--n, var(...var(--args)))";
    assert_eq!(r(nested), "x");
    // Not with anything between, or fewer dots.
    assert_eq!(
        r("--args: --n, x; --r: var(--n, .. .var(--args))"),
        ".. .--n, x"
    );
    assert_eq!(
        r("--args: --n, x; --r: var(--n,... var(--args))"),
        "... --n, x"
    );
    assert_eq!(r("--args: --n, x; --r: var(--n,..var(--args))"), "..--n, x");
    // Nor outside of a var().
    assert_eq!(r("--a: x; --r: ...var(--a)"), "...x");
    // An early one without a value makes all of it invalid; so does a
    // result that doesn't match the argument grammar.
    assert_eq!(r("--r: var(...var(--n), y)"), "");
    assert_eq!(r("--args: ,; --r: var(...var(--args) y)"), "");
}

#[test]
fn variable_units() {
    let gap = "--gap: 4px; --w: calc(1px + 2%)";
    let width = |v: &str| on("", &format!("{gap}; width: {v}"), "width");
    assert_eq!(width("2--gap"), "8px");
    assert_eq!(width("+1.5--gap"), "6px");
    assert_eq!(width(".5--gap"), "2px");
    assert_eq!(width("1e1--gap"), "40px");
    assert_eq!(width("1E+1--gap"), "40px");
    assert_eq!(width("10e-1--gap"), "4px");
    assert_eq!(width("calc(-1--gap + 1--gap + 1px)"), "1px");
    assert_eq!(width("2--none"), "auto");
    let r = |v: &str| r(&format!("{gap}; --r: {v}"));
    assert_eq!(r("-2.50--w"), "calc(-2.50 * (calc(1px + 2%)))");
    // `calc(` joins like the function it is.
    assert_eq!(r("a/**/2--gap"), "a/**/calc(2 * (4px))");
    assert_eq!(r("var(--gap)2--gap"), "4px/**/calc(2 * (4px))");
    assert_eq!(r("2--gap a"), "calc(2 * (4px)) a");
    // A cycle through a unit.
    assert_eq!(r("2--r"), "");
    // `--` alone is an unknown unit.
    assert_eq!(r("2--"), "2--");
    assert_eq!(width("2--"), "auto");
}

#[test]
fn keywords_after_substitution() {
    let x = |style: &str| on("--x: outer", style, "--x");
    assert_eq!(x("--x: var(--n, inherit)"), "outer");
    assert_eq!(x("--x: var(--n, UNSET)"), "outer");
    assert_eq!(x("--x: var(--n, initial)"), "");
    assert_eq!(x("--x: var(--n, /* c */ initial )"), "");
    assert_eq!(x("--x: var(--n, initial) y"), "initial y");
    // An invalid custom property is guaranteed-invalid, not unset.
    assert_eq!(x("--x: var(--n)"), "");
    // A longhand is unset, whether by the keyword or by being invalid.
    let color = |style: &str| on("color: blue", style, "color");
    assert_eq!(color("color: var(--n, inherit)"), "rgb(0, 0, 255)");
    assert_eq!(color("color: var(--n, inherit) red"), "rgb(0, 0, 255)");
    assert_eq!(color("--e:; color: var(--e) red"), "rgb(255, 0, 0)");
    assert_eq!(color("color: var(--n)"), "rgb(0, 0, 255)");
    // An empty result isn't a value for a longhand.
    assert_eq!(color("--e:; color: var(--e)"), "rgb(0, 0, 255)");
    // `all` takes nothing but the keywords.
    assert_eq!(color("color: red; all: var(--n, unset)"), "rgb(0, 0, 255)");
    assert_eq!(on("", "width: 1px; all: var(--n, red)", "width"), "auto");

    // Rolling back goes on down the cascade, past values that are
    // themselves substituted.
    let sheet = "p { --v: 1px } @layer a { p { width: 2px; --x: a } } \
                 @layer b { p { width: var(--n, revert-layer); --x: var(--n, revert-layer) } } \
                 @layer c { p { width: var(--n, revert-layer); --x: var(--n, revert-layer) } }";
    let mut t = Tree::new(true, "html");
    let p = t.add(0, HTML, "p", &[]);
    let all = compute(&[(sheet, Origin::Author)], &t, &[]);
    assert_eq!(all[p].get("width").unwrap(), "2px");
    assert_eq!(all[p].get("--x").unwrap(), "a");
}

#[test]
fn input_that_ends_inside_a_value() {
    // css-syntax-3 closes everything at the end of input, so what comes
    // after the reference isn't taken in.
    let r = |last: &str| {
        // The last declaration is the open one.
        on("", &format!("--r: var(--a) z; --a: {last}"), "--r")
    };
    assert_eq!(r("f([{(x"), "f([{(x)}]) z");
    assert_eq!(r("f(x "), "f(x ) z");
    assert_eq!(r("'x"), "'x' z");
    assert_eq!(r("\"x"), "\"x\" z");
    assert_eq!(r("f('x"), "f('x') z");
    assert_eq!(r("url(x"), "url(x) z");
    assert_eq!(r("(url( x"), "(url( x)) z");
    // A backslash at the end is dropped in a string, and U+FFFD elsewhere.
    // (The space after an escape is kept apart whichever escape it is.)
    assert_eq!(r("'x\\"), "'x\\\n' z");
    assert_eq!(r("'x\\\\"), "'x\\\\' z");
    assert_eq!(r("x\\"), "x\\\u{FFFD}/**/ z");
    assert_eq!(r("url(x\\"), "url(x\\\u{FFFD}) z");
    // A comment isn't part of the value.
    assert_eq!(r("x /* y"), "x z");
    // The value itself, and one with a reference in it.
    assert_eq!(on("", "--r: f(x", "--r"), "f(x)");
    assert_eq!(on("", "--a: 1; --r: (var(--a", "--r"), "(1)");
    assert_eq!(on("", "--r: var(--n, (x", "--r"), "(x)");
    assert_eq!(
        on("", "--a: 3px; width: calc(1px + var(--a", "width"),
        "4px"
    );
}

/// The style of an element with one style attribute.
fn with_style<R>(css: &str, f: impl FnOnce(&Style<'_>) -> R) -> R {
    let a = StyleAttribute::parse(Wtf8::from_str(css));
    let t = Tree::new(true, "html");
    let set = StyleSet::new();
    let c = set.prepare();
    c.with_session(false, |s| {
        f(&s.style(&t.el(0), 0, Some(&a), &Style::initial()))
    })
}

#[test]
fn a_value_that_grows_too_long_is_invalid() {
    // --v0 is 1024 bytes and each next one a little more than twice the one
    // before, so --v10 is just over half of MAX_TEXT and --v11 passes it.
    let mut css = format!("--v0:{};", "x ".repeat(512).trim_end().to_string() + "y");
    for i in 1..=30 {
        css += &format!("--v{i}:[var(--v{0})var(--v{0})];", i - 1);
    }
    css += "--ok: var(--v12, fallback); width: var(--v30); height: 1px";
    with_style(&css, |s| {
        let len = |n: &str| s.custom(n).map(|v| v.text().len());
        assert_eq!(len("--v0"), Some(1024));
        // The brackets, and `/**/` between `y` and `x`.
        assert_eq!(len("--v1"), Some(2 * 1024 + 6));
        // From then on only the brackets.
        assert_eq!(len("--v2"), Some(2 * 2054 + 2));
        let longest = (1..=30).filter(|i| len(&format!("--v{i}")).is_some()).max();
        assert_eq!(longest, Some(10));
        assert!(len("--v10").unwrap() <= MAX_TEXT && 2 * len("--v10").unwrap() > MAX_TEXT);
        assert_eq!(s.custom("--ok").unwrap().text().as_str(), Some("fallback"));
    });
}

#[test]
fn one_element_can_only_copy_so_much() {
    // Each value is within MAX_TEXT; all of them together aren't within
    // MAX_WORK.
    let big = "x".repeat(MAX_TEXT / 2);
    let mut css = format!("--big:{big};");
    let n = 2 * MAX_WORK / big.len() + 8;
    for i in 0..n {
        css += &format!("--c{i:03}:(var(--big));");
    }
    with_style(&css, |s| {
        let have = (0..n).filter(|i| s.custom(&format!("--c{i:03}")).is_some());
        // In the order of their names, until the bytes are used up.
        assert_eq!(
            have.collect::<Vec<_>>(),
            (0..MAX_WORK / big.len()).collect::<Vec<_>>()
        );
        assert_eq!(s.custom("--big").unwrap().text().len(), big.len());
    });
    // Early substitution copies the contents of every level around it.
    let deep = 20_000;
    let css = format!(
        "--a:x;--r:{}x{}",
        "var(...var(--n,--n),".repeat(deep),
        ")".repeat(deep)
    );
    with_style(&css, |s| assert_eq!(s.custom("--r"), None));
}

#[test]
fn the_limits_are_themselves_allowed() {
    let has = |css: &str| with_style(css, |s| s.custom("--r").is_some());
    // Two strings, which join as they are, of MAX_TEXT together.
    let string = |n: usize| format!("'{}'", "x".repeat(n - 2));
    let two = |a, b| {
        let (a, b) = (string(a), string(b));
        has(&format!("--a:{a};--b:{b};--r:var(--a)var(--b)"))
    };
    assert!(two(MAX_TEXT / 2, MAX_TEXT / 2));
    assert!(!two(MAX_TEXT / 2, MAX_TEXT / 2 + 1));
    // --c00 to --c30 copy MAX_WORK less 1 MiB. In --r, `...var(--t)` copies
    // --t, and `--n,` and --t are copied again when they are read.
    let last = |t: usize| {
        let mut css = format!("--big:{};--t:{};", "x".repeat(1 << 20), "x".repeat(t));
        for i in 0..MAX_WORK / (1 << 20) - 1 {
            css += &format!("--c{i:02}:var(--big);");
        }
        has(&(css + "--r:var(--n,...var(--t))"))
    };
    // Only the contents that hold `...` themselves are copied, not all of
    // the ones around them, which here would be 400 MB.
    let (open, close) = ("var(--n,".repeat(10_000), ")".repeat(10_000));
    assert!(has(&format!("--a:x;--r:{open}var(--n,...var(--a)){close}")));
    assert!(last((1 << 19) - 2));
    assert!(!last((1 << 19) - 1));
}

//! Substitution on hostile input: time and size grow linearly, nothing
//! overflows the stack, and what would grow exponentially is cut off
//! (css-variables-2 #long-substitution). The sizes are checked always; the
//! timing is only meaningful in release builds, so it runs when
//! `CSS_SCALING=1`.

mod common;

use common::tree::Tree;
use optimal_style::substitution::{MAX_TEXT, MAX_WORK};
use optimal_style::{Style, StyleAttribute, StyleSet};
use optimal_wtf8::Wtf8;
use std::fmt::Write;
use std::time::{Duration, Instant};

/// Styles one element with `css`. Returns the bytes of all its custom
/// properties and the text of `--r`, if it has a value.
fn run(css: &str) -> (usize, Option<String>) {
    let a = StyleAttribute::parse(Wtf8::from_str(css));
    let t = Tree::new(true, "html");
    let set = StyleSet::new();
    let c = set.prepare();
    c.with_session(false, |s| {
        let style = s.style(&t.el(0), 0, Some(&a), &Style::initial());
        let bytes = style.custom.iter().map(|(_, v)| v.text().len()).sum();
        let r = style.custom("--r").and_then(|v| v.text().as_str());
        (bytes, r.map(str::to_string))
    })
}

/// A style attribute at size n.
type Case = fn(usize) -> String;

/// `n` times `open`, `inner`, `n` times `close`.
fn nest(n: usize, open: &str, inner: &str, close: &str) -> String {
    open.repeat(n) + inner + &close.repeat(n)
}

/// `--v0` to `--v(n-1)`, each given by its number.
fn properties(n: usize, value: impl Fn(usize) -> String) -> String {
    let mut css = String::new();
    for i in 0..n {
        write!(css, "--v{i}:{};", value(i)).expect("a string");
    }
    css
}

const CASES: &[(&str, Case)] = &[
    // --v0 refers to --v1, and so on: the chain is as deep as it is long.
    ("chain, first to last", |n| {
        properties(n, |i| format!("var(--v{})", i + 1)) + &format!("--v{n}:x;--r:var(--v0)")
    }),
    ("chain, last to first", |n| {
        "--v0:x;".to_string()
            + &properties(n, |i| format!("var(--v{})", i.saturating_sub(1))).replacen(
                "--v0:var(--v0);",
                "",
                1,
            )
            + &format!("--r:var(--v{})", n - 1)
    }),
    ("one long cycle", |n| {
        properties(n, |i| format!("var(--v{})", (i + 1) % n)) + "--r:var(--v0,x)"
    }),
    ("every property refers to the cycle's first", |n| {
        properties(n, |i| format!("var(--v{}) var(--v0)", (i + 1) % n)) + "--r:var(--v0,x)"
    }),
    ("many small cycles", |n| {
        properties(n, |i| format!("var(--v{})", i ^ 1)) + "--r:x"
    }),
    ("nested fallbacks", |n| {
        format!("--r:{}", nest(n, "var(--n,", "x", ")"))
    }),
    ("nested names", |n| {
        format!("--a:--a;--r:{}", nest(n, "var(", "--n", ",--a)"))
    }),
    ("nested blocks around a reference", |n| {
        format!("--a:x;--r:{}", nest(n, "(", "var(--a)", ")"))
    }),
    ("nested arguments in braces", |n| {
        format!("--r:{}", nest(n, "var(--n,{", "x", "})"))
    }),
    ("unclosed blocks", |n| {
        format!("--r:var(--v);--v:{}", "(".repeat(n))
    }),
    ("unclosed fallbacks", |n| {
        format!("--r:{}x", "var(--n,".repeat(n))
    }),
    ("many references", |n| {
        format!("--a:x;--r:{}", "var(--a)".repeat(n))
    }),
    ("many references to nothing", |n| {
        format!("--r:{}", "var(--n,x)".repeat(n))
    }),
    ("many spread arguments", |n| {
        format!("--a:x;--r:var(--n,{})", "...var(--a) ".repeat(n))
    }),
    ("many variable units", |n| {
        format!("--a:1px;--r:{}", "2--a ".repeat(n))
    }),
    ("a long value, copied", |n| {
        format!("--a:{};--r:var(--a)", "x ".repeat(n.min(MAX_TEXT / 4)))
    }),
    ("a long value in a longhand", |n| {
        format!("--a:{};color:var(--a);width:var(--a)", "x ".repeat(n))
    }),
    ("many declarations, each invalid", |n| {
        "--r:var(--n);".repeat(n) + &"color:var(--n);".repeat(n)
    }),
];

#[test]
fn hostile_values_have_the_values_they_should() {
    let n = 3000;
    let expected: &[Option<String>] = &[
        Some("x".into()),
        Some("x".into()),
        Some("x".into()),
        Some("x".into()),
        Some("x".into()),
        Some("x".into()),
        Some("--a".into()),
        Some(nest(n, "(", "x", ")")),
        Some("x".into()),
        Some(nest(n, "(", "", ")")),
        Some("x".into()),
        Some(vec!["x"; n].join("/**/")),
        Some(vec!["x"; n].join("/**/")),
        Some(vec!["x"; n].join(" ")),
        Some(vec!["calc(2 * (1px))"; n].join(" ")),
        Some(vec!["x"; n].join(" ")),
        None,
        None,
    ];
    assert_eq!(CASES.len(), expected.len());
    for ((name, make), expected) in CASES.iter().zip(expected) {
        assert_eq!(run(&make(n)).1, *expected, "{name}");
    }
}

/// Each case would be far too long without the limits.
#[test]
fn what_would_blow_up_is_cut_off() {
    let laughs = "--v0:lol;".to_string()
        + &(1..100)
            .map(|i| format!("--v{i}:{};", format!("var(--v{})", i - 1).repeat(10)))
            .collect::<String>();
    let wide = format!("--big:{};", "x".repeat(MAX_TEXT / 2))
        + &properties(5000, |_| "var(--big)".to_string());
    // The longhands' values count too, though none is kept.
    let longhands =
        format!("--big:{};", "x".repeat(MAX_TEXT / 2)) + &"color:var(--big);".repeat(5000);
    let spread = format!("--a:{};", "x ".repeat(MAX_TEXT / 8))
        + &format!(
            "--r:{}",
            nest(5000, "var(--n,...var(--n,", "var(--a)", "))")
        );
    for (name, css) in [
        ("billion laughs", laughs),
        ("many properties, each long", wide),
        ("many longhands, each long", longhands),
        ("a long value through many levels", spread),
    ] {
        let start = Instant::now();
        let (bytes, _) = run(&css);
        println!("{name}: {bytes} bytes in {:?}", start.elapsed());
        // What is written plus what may be copied.
        assert!(bytes <= css.len() + MAX_WORK + MAX_TEXT, "{name}: {bytes}");
    }
}

/// A limit on nothing but what grows: a value may be as long as it is
/// written.
#[test]
fn a_long_value_without_references_is_kept() {
    let long = "x".repeat(2 * MAX_TEXT);
    assert_eq!(run(&format!("--r:{long}")).1, Some(long));
}

#[test]
fn hostile_values_take_linear_time() {
    if std::env::var_os("CSS_SCALING").is_none() {
        return;
    }
    let time = |make: Case, n: usize| {
        let css = make(n);
        (0..3)
            .map(|_| {
                let start = Instant::now();
                std::hint::black_box(run(&css));
                start.elapsed()
            })
            .min()
            .expect("three runs")
    };
    // As in scaling.rs: linear over at least one of the two steps.
    let n = 10_000;
    for (name, make) in CASES {
        let t1 = time(*make, n);
        let t4 = time(*make, 4 * n);
        let t16 = time(*make, 16 * n);
        println!("{name:44} n={n}: {t1:?}, 4n: {t4:?}, 16n: {t16:?}");
        let slack = Duration::from_millis(20);
        assert!(
            t4 <= t1 * 8 + slack || t16 <= t4 * 8 + slack,
            "{name}: growth {t1:?} -> {t4:?} -> {t16:?} is not linear"
        );
    }
}

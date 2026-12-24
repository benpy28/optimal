//! `:lang()` range matching against the IANA Language Subtag Registry, by a
//! literal model of RFC 5646 section 4.5 (canonicalization and extlang
//! form) and RFC 4647 section 3.3.2 (extended filtering) that reads the
//! registry's records directly, so the generated tables
//! (`src/lang_table.rs`) are checked as well as the code that uses them.
//!
//! Registry location: `LANG_REGISTRY` (default: the pinned copy that
//! `browser/scripts/fetch-test-suites.sh` puts in `browser/build/`). A
//! missing registry fails.

use optimal_selectors::{lang_matches, language_tag_well_formed};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;

/// The registry's records, by (type, lowercase tag or subtag).
struct Registry(HashMap<(String, String), BTreeMap<String, String>>);

fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| {
        let path = std::env::var_os("LANG_REGISTRY").map_or_else(
            || {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
                    "../../build/language-subtag-registry/tools/cldr-code/src/main/resources/\
                     org/unicode/cldr/util/data/language-subtag-registry",
                )
            },
            PathBuf::from,
        );
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} (run browser/scripts/fetch-test-suites.sh)",
                path.display()
            )
        });
        let mut out = HashMap::new();
        for record in text.split("%%\n").skip(1) {
            // The fields used here are never folded or repeated (but for a
            // variant's Prefix, which isn't used).
            let fields: BTreeMap<String, String> = record
                .lines()
                .filter(|l| !l.starts_with(' '))
                .filter_map(|l| l.split_once(": "))
                .map(|(k, v)| (k.to_string(), v.to_ascii_lowercase()))
                .collect();
            let name = fields.get("Tag").or(fields.get("Subtag")).unwrap().clone();
            out.insert((fields["Type"].clone(), name), fields);
        }
        Registry(out)
    })
}

impl Registry {
    fn field(&self, kind: &str, name: &str, field: &str) -> Option<&str> {
        self.0
            .get(&(kind.to_string(), name.to_string()))?
            .get(field)
            .map(String::as_str)
    }
    fn names(&self, kind: &str) -> BTreeSet<&str> {
        self.0
            .keys()
            .filter(|k| k.0 == kind)
            .map(|k| k.1.as_str())
            .collect()
    }
}

/// The type of each subtag of a well-formed tag, by RFC 5646 2.2's rules on
/// position and size.
fn kinds(tag: &str) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let mut in_extension = false;
    let mut in_private = false;
    for s in tag.split('-') {
        let letters = s.chars().all(|c| c.is_ascii_alphabetic());
        let kind = if in_private {
            "private"
        } else if s == "x" {
            in_private = true;
            "private"
        } else if s.len() == 1 {
            in_extension = true;
            "singleton"
        } else if in_extension {
            "extension"
        } else if out.is_empty() {
            "language"
        } else if s.len() == 3 && letters {
            "extlang"
        } else if s.len() == 4 && letters {
            "script"
        } else if s.len() <= 3 {
            "region"
        } else {
            "variant"
        };
        out.push((kind, s.to_string()));
    }
    out
}

/// The extlang form of a well-formed tag or range, or `None` if it has a
/// repeated variant or singleton, or a second extlang.
fn extlang_form(tag: &str) -> Option<String> {
    let r = registry();
    let mut tag = tag.to_ascii_lowercase();
    for kind in ["grandfathered", "redundant"] {
        if r.0.contains_key(&(kind.into(), tag.clone())) {
            match r.field(kind, &tag, "Preferred-Value") {
                Some(p) => tag = p.to_string(),
                None if kind == "grandfathered" => return Some(tag),
                None => {}
            }
        }
    }
    let mut parts = kinds(&tag);
    for kind in ["variant", "singleton"] {
        let all: Vec<_> = parts.iter().filter(|p| p.0 == kind).collect();
        if all.iter().collect::<BTreeSet<_>>().len() != all.len() {
            return None;
        }
    }
    if parts.iter().filter(|p| p.0 == "extlang").count() > 1 {
        return None;
    }
    // Canonical form 1: sort the extensions.
    let first = parts.iter().position(|p| p.0 == "singleton");
    if let Some(first) = first {
        let end = parts
            .iter()
            .position(|p| p.0 == "private")
            .unwrap_or(parts.len());
        let mut groups: Vec<Vec<_>> = Vec::new();
        for p in parts.drain(first..end) {
            if p.0 == "singleton" {
                groups.push(Vec::new());
            }
            groups.last_mut().unwrap().push(p);
        }
        groups.sort();
        parts.splice(first..first, groups.into_iter().flatten());
    }
    // Canonical form 3: preferred values, the extlang first.
    if let Some(i) = parts.iter().position(|p| p.0 == "extlang")
        && let Some(p) = r.field("extlang", &parts[i].1, "Preferred-Value")
    {
        let p = p.to_string();
        parts.remove(i);
        parts[0].1 = p;
    }
    for (kind, s) in &mut parts {
        if let Some(p) = r.field(kind, s, "Preferred-Value") {
            *s = p.to_string();
        }
    }
    // Extlang form 2.
    if parts[0].0 == "language"
        && let Some(prefix) = r.field("extlang", &parts[0].1, "Prefix")
    {
        parts.insert(0, ("language", prefix.to_string()));
    }
    Some(parts.into_iter().map(|p| p.1).collect::<Vec<_>>().join("-"))
}

/// RFC 4647 3.3.2 on lists of subtags, after the first one.
fn filter(range: &[&str], tag: &[&str]) -> bool {
    match (range, tag) {
        ([], _) => true,
        (_, []) => false,
        ([r, rs @ ..], [t, ts @ ..]) => {
            if r == t {
                filter(rs, ts)
            } else {
                t.len() > 1 && filter(range, ts)
            }
        }
    }
}

fn model(tag: &str, range: &str) -> bool {
    if tag.is_empty() || range.is_empty() {
        return tag == range;
    }
    if !language_tag_well_formed(tag.as_bytes()) {
        return false;
    }
    let Some(tag) = extlang_form(tag) else {
        return false;
    };
    let t: Vec<&str> = tag.split('-').collect();
    if range == "*" {
        return true;
    }
    if let Some(rest) = range.strip_prefix("*-") {
        // The `*` stands for any subtag: try the tag's own language as
        // written there, and an unregistered one.
        let with = format!("zz-{rest}");
        if !language_tag_well_formed(with.as_bytes()) {
            return false;
        }
        let Some(with) = extlang_form(&with) else {
            return false;
        };
        let r: Vec<&str> = with.split('-').collect();
        // An extlang took the place of zz, and may have got its prefix.
        let r = if r[0] == "zz" {
            &r[1..]
        } else {
            &r[usize::from(
                r.len() > 1 && registry().field("extlang", r[1], "Prefix") == Some(r[0]),
            )..]
        };
        return filter(r, &t[1..]);
    }
    if !language_tag_well_formed(range.as_bytes()) {
        return false;
    }
    let Some(range) = extlang_form(range) else {
        return false;
    };
    let r: Vec<&str> = range.split('-').collect();
    r[0] == t[0] && filter(&r[1..], &t[1..])
}

fn check(tag: &str, range: &str) -> bool {
    let expect = model(tag, range);
    assert_eq!(
        lang_matches(tag.as_bytes(), range.as_bytes()),
        expect,
        "tag {tag:?}, range {range:?}"
    );
    expect
}

/// Every registry record that canonicalization uses, in both directions.
#[test]
fn every_registry_entry() {
    let r = registry();
    let mut replaced = 0;
    for ((kind, name), fields) in &r.0 {
        let whole = |s: &str| match kind.as_str() {
            "language" | "grandfathered" | "redundant" => s.to_string(),
            "region" | "script" | "variant" => format!("en-{s}"),
            "extlang" => format!("{}-{s}", fields["Prefix"]),
            other => panic!("unknown type {other}"),
        };
        // Private use ranges, such as qaa..qtz.
        if name.contains("..") {
            continue;
        }
        let tag = whole(name);
        assert!(check(&tag, &tag), "{tag}");
        assert!(check(&tag, &tag.to_ascii_uppercase()), "{tag}");
        check(&tag, &format!("*-{name}"));
        if let Some(p) = fields.get("Preferred-Value") {
            replaced += 1;
            let p = if kind == "extlang" {
                p.clone()
            } else {
                whole(p)
            };
            assert!(check(&tag, &p) && check(&p, &tag), "{tag} is {p}");
        }
        if kind == "extlang" {
            let prefix = &fields["Prefix"];
            // Both ways to write it match the prefix, and not the reverse.
            assert!(check(name, prefix) && check(&tag, prefix), "{tag}");
            assert!(!check(prefix, name) && !check(prefix, &tag), "{tag}");
        }
    }
    // The registry of 2026-11-30: 21 grandfathered tags, 25 redundant tags,
    // 112 languages, 259 extlangs, 6 regions and 1 variant.
    assert_eq!(replaced, 21 + 25 + 112 + 259 + 6 + 1);
}

/// Canonical and extlang forms, worked by hand from RFC 5646 4.5.
#[test]
fn canonical_forms_by_hand() {
    let yes = |tag: &str, range: &str| assert!(check(tag, range), "{tag} {range}");
    let no = |tag: &str, range: &str| assert!(!check(tag, range), "{tag} {range}");
    // Step 3's own example: en-BU is en-MM. Both ways, also after a `*`.
    yes("en-BU", "en-MM");
    yes("en-MM", "en-BU");
    yes("en-MM", "*-BU");
    // Deprecated language codes.
    yes("iw", "he");
    yes("he-IL", "iw");
    // The section's extlang example: hak-CN is zh-hak-CN, so zh matches it.
    yes("hak-CN", "zh");
    yes("hak-CN", "zh-CN");
    yes("hak-CN", "zh-hak-CN");
    yes("zh-hak-CN", "hak");
    no("zh-CN", "hak");
    no("hak", "yue");
    yes("hak", "*-hak");
    // ajp is an extlang (prefix ar) deprecated as a language, for apc.
    yes("ar-ajp", "apc");
    yes("ajp", "ar-apc");
    yes("apc", "*-ajp");
    // Whole tags: i-klingon is tlh; sgn-US is ase, whose extlang form is
    // sgn-ase, so sgn-US no longer matches the region US.
    yes("tlh", "i-klingon");
    yes("sgn-US", "ase");
    yes("ase", "sgn");
    no("sgn-US", "*-US");
    // Only when the tag is the whole one.
    no("sgn-US-x-a", "ase");
    // en-GB-oed is en-GB-oxendict: a region and a variant.
    yes("en-GB-oed", "*-GB");
    yes("en-GB-oed", "en-oxendict");
    // zh-min has no preferred value: it stays whole, and isn't Malay (ms),
    // the prefix of the extlang min.
    yes("zh-min", "zh-min");
    yes("zh-min", "zh");
    no("zh-min", "ms");
    yes("min", "ms");
    // An extlang replaces a primary language that is not its prefix.
    yes("iw-ase-Jpan", "sgn");
    no("iw-ase-Jpan", "iw");
    // An unregistered extlang stays, after its language's replacement.
    yes("iw-abc", "he-abc");
    // Step 1: extensions in the order of their singletons, private use last.
    yes("en-b-ccc-bbb-a-aaa-X-xyz", "en-a-aaa-b-ccc-bbb-x-xyz");
    yes("en-a-aaa-b-ccc-bbb-x-xyz", "en-b-ccc-bbb-a-aaa");
    no("en-a-aaa-b-ccc", "en-b-ccc");
    // Private use subtags are never replaced.
    no("en-x-bu", "en-x-mm");
    yes("x-iw", "x-iw");
    no("x-iw", "x-he");
}

/// RFC 5646 2.2.9's conditions, apart from registration.
#[test]
fn invalid_tags_and_ranges_match_nothing() {
    for bad in [
        // A repeated variant, whatever the case.
        "de-1901-1901",
        "sl-rozaj-biske-ROZAJ",
        // A repeated singleton.
        "en-a-bbb-a-ccc",
        "en-a-bbb-b-ccc-A-ddd",
        // A second extlang (2.2.2 rule 4: always invalid).
        "zh-yue-cmn",
    ] {
        assert!(language_tag_well_formed(bad.as_bytes()), "{bad}");
        let language = bad.split('-').next().unwrap();
        for (tag, range) in [(bad, bad), (bad, "*"), (bad, language)] {
            assert!(!check(tag, range), "{tag} {range}");
        }
        assert!(!check("de", &format!("*-{bad}")));
        let rest = bad.split_once('-').unwrap().1;
        assert!(!check(bad, &format!("*-{rest}")));
    }
    // Not repeats: the same letters as a variant and in an extension or in
    // private use, or a singleton again in private use.
    for good in [
        "de-1901-a-1901-1901",
        "de-1901-x-1901",
        "en-a-bbb-x-a-ccc",
        "en-a-bbb-b-bbb",
    ] {
        assert!(check(good, good), "{good}");
    }
    // An unregistered subtag still matches (selectors-4 7.2's `qq`).
    for new in ["qq", "xx", "en-QQ", "en-Abcd", "en-foobar"] {
        assert!(check(new, new) && check(new, "*"), "{new}");
    }
}

/// Subtags that make replacements, repeats and near misses likely.
fn subtag() -> impl Strategy<Value = String> {
    let r = registry();
    let of = |kind: &str| -> Vec<String> {
        r.names(kind)
            .into_iter()
            .filter(|n| !n.contains(".."))
            .map(String::from)
            .collect()
    };
    let replaced: Vec<String> =
        r.0.iter()
            .filter(|(k, f)| f.contains_key("Preferred-Value") && !k.1.contains('-'))
            .flat_map(|(k, f)| [k.1.clone(), f["Preferred-Value"].clone()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    let common = [
        "zh", "sgn", "ar", "iw", "he", "en", "cmn", "ase", "apc", "ajp", "latn", "mm", "bu", "dd",
        "de", "1901", "heploc", "alalc97", "a", "b", "x", "qq", "abc", "foobar", "12",
    ];
    prop_oneof![
        6 => prop::sample::select(common.to_vec()).prop_map(String::from),
        2 => prop::sample::select(replaced),
        1 => prop::sample::select(of("extlang")),
        1 => prop::sample::select(of("region")),
        1 => prop::sample::select(of("variant")),
        1 => prop::sample::select(of("script")),
    ]
}

/// A tag, usually well-formed: subtags sorted into their places.
fn tag() -> impl Strategy<Value = String> {
    let r = registry();
    let whole: Vec<String> = r
        .names("grandfathered")
        .into_iter()
        .chain(r.names("redundant"))
        .map(String::from)
        .collect();
    let rank = |s: &String| match s.len() {
        1 => 9,
        2 | 3 if s.starts_with(|c: char| c.is_ascii_digit()) => 4,
        3 => 1,
        4 if s.starts_with(|c: char| c.is_ascii_alphabetic()) => 2,
        2 => 4,
        _ => 5,
    };
    prop_oneof![
        1 => prop::sample::select(whole),
        8 => (
            subtag(),
            prop::collection::vec(subtag(), 0..4),
            prop::collection::vec(subtag(), 0..5),
        )
            .prop_map(move |(first, mut middle, end)| {
                middle.sort_by_key(rank);
                let mut all = vec![first];
                all.extend(middle);
                all.extend(end);
                all.join("-")
            }),
    ]
}

proptest! {
    /// Random tags against ranges made from them (some subtags dropped or
    /// swapped, an initial wildcard) and against unrelated ones.
    #[test]
    fn agrees_with_the_literal_model(
        t in tag(),
        other in tag(),
        keep in prop::collection::vec(any::<bool>(), 12),
        wild in any::<bool>(),
    ) {
        let mut kept: Vec<&str> = t
            .split('-')
            .enumerate()
            .filter(|(i, _)| *i == 0 || keep[i % 12])
            .map(|(_, s)| s)
            .collect();
        if wild {
            kept[0] = "*";
        }
        let kept = kept.join("-");
        for range in [t.as_str(), &other, &kept, "*", ""] {
            check(&t, range);
        }
    }
}

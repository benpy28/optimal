//! Language range matching for `:lang()` (selectors-4 7.2).
//!
//! An element's content language matches a language range when both are
//! well-formed (RFC 5646 section 2.1; for the range, after an initial `*`
//! is replaced with a language subtag) and the tag matches the range under
//! extended filtering (RFC 4647 section 3.3.2), once both are canonicalized
//! and converted to extlang form (RFC 5646 section 4.5). So `:lang(he)`
//! matches `iw`, and `:lang(zh)` matches `yue`, whose extlang form is
//! `zh-yue`. `*` matches every tagged element (`und` included), and the
//! empty range matches only untagged ones.
//!
//! selectors-4 also says that tags and ranges that aren't *valid* match
//! nothing. Of RFC 5646 2.2.9's conditions, the ones on the tag's shape
//! apply here: no repeated variant, no repeated singleton, and no second
//! extended language subtag (2.2.2 rule 4). The remaining one, that every
//! subtag is registered, does not: the same section of selectors-4 says
//! that `:lang(qq)` could match "even though qq is not a registered
//! language code", web-platform-tests match `lang=xx`, and a subtag
//! registered after a release would stop matching in it.

use crate::lang_table::{EXTLANGS, GRANDFATHERED, LANGUAGES, REDUNDANT, REGIONS, VARIANTS};

/// Whether an element whose content language is `tag` (empty when the
/// language is not tagged) matches the language range `range`.
pub fn lang_matches(tag: &[u8], range: &[u8]) -> bool {
    Range::new(range).matches(&Tag::new(tag))
}

/// A content language, prepared for matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tag {
    /// The language is not tagged.
    Untagged,
    /// An ill-formed or invalid tag, which nothing matches.
    Invalid,
    /// A tag in lowercase extlang form.
    Valid(Vec<u8>),
}

impl Tag {
    pub(crate) fn new(tag: &[u8]) -> Self {
        if tag.is_empty() {
            return Tag::Untagged;
        }
        extlang_form(tag, false).map_or(Tag::Invalid, Tag::Valid)
    }
}

/// A language range, prepared for matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Range {
    /// The empty range: untagged elements.
    Untagged,
    /// `*`: tagged elements.
    Any,
    /// An ill-formed or invalid range, which matches nothing.
    Invalid,
    /// A range in lowercase extlang form.
    Valid(Vec<u8>),
}

impl Range {
    pub(crate) fn new(range: &[u8]) -> Self {
        if range.is_empty() {
            return Range::Untagged;
        }
        if range == b"*" {
            return Range::Any;
        }
        let form = match range.strip_prefix(b"*-") {
            Some(rest) => extlang_form(&[b"zz-", rest].concat(), true),
            None => extlang_form(range, false),
        };
        form.map_or(Range::Invalid, Range::Valid)
    }

    pub(crate) fn matches(&self, tag: &Tag) -> bool {
        match (self, tag) {
            (Range::Untagged, Tag::Untagged) | (Range::Any, Tag::Valid(_)) => true,
            (Range::Valid(r), Tag::Valid(t)) => extended_filter(t, r),
            _ => false,
        }
    }
}

/// `key`'s value in one of the registry's tables.
fn find(table: &[(&str, &'static str)], key: &[u8]) -> Option<&'static [u8]> {
    let i = table
        .binary_search_by(|(k, _)| k.as_bytes().cmp(key))
        .ok()?;
    Some(table[i].1.as_bytes())
}

/// The extlang form of `tag` (RFC 5646 4.5) in lowercase, or `None` if it is
/// ill-formed or invalid. With `wildcard`, `tag` is a range whose initial
/// `*` was replaced with a language subtag; the result has the `*` back.
fn extlang_form(tag: &[u8], wildcard: bool) -> Option<Vec<u8>> {
    let mut tag = tag.to_ascii_lowercase();
    // Canonical form, step 2: whole tags.
    match find(GRANDFATHERED, &tag) {
        // No preferred value. The tag means something only as a whole, so
        // its subtags aren't looked up (the `min` of `zh-min` is not the
        // extlang `min`, whose prefix is `ms`).
        Some(b"") => return Some(tag),
        Some(preferred) => tag = preferred.to_vec(),
        None => {
            if let Some(preferred) = find(REDUNDANT, &tag) {
                tag = preferred.to_vec();
            }
        }
    }
    let parts = parse(&tag)?;
    if !parts.is_valid() {
        return None;
    }
    let mut out: Vec<&[u8]> = Vec::with_capacity(parts.subtags.len() + 1);
    // Step 3 for the languages: an extlang takes the place of the primary
    // language, then the primary language gets its preferred value (an
    // extlang can be deprecated as a language: `ar-ajp` is `ajp`, now
    // `apc`).
    let (mut language, mut unregistered) = (parts.language(), parts.extlangs());
    if let [ext, rest @ ..] = unregistered
        && find(EXTLANGS, ext).is_some()
    {
        (language, unregistered) = (ext, rest);
    }
    let from_wildcard = wildcard && language == parts.language();
    if !from_wildcard {
        language = find(LANGUAGES, language).unwrap_or(language);
    }
    // Extlang form, step 2. (After a `*`, any prefix will do.)
    if wildcard {
        out.push(b"*");
    } else if let Some(prefix) = find(EXTLANGS, language) {
        out.push(prefix);
    }
    if !from_wildcard && !language.is_empty() {
        out.push(language);
    }
    out.extend(unregistered);
    out.extend(parts.script());
    out.extend(parts.region().map(|r| find(REGIONS, r).unwrap_or(r)));
    out.extend(
        parts
            .variants()
            .iter()
            .map(|v| find(VARIANTS, v).unwrap_or(v)),
    );
    // Step 1: extensions in the order of their singletons.
    let mut extensions = parts.extensions();
    extensions.sort_unstable_by_key(|e| e[0]);
    for e in extensions {
        out.extend(e);
    }
    out.extend(parts.private_use());
    Some(out.join(&b'-'))
}

/// RFC 4647 3.3.2, extended filtering, for one range and one tag.
fn extended_filter(tag: &[u8], range: &[u8]) -> bool {
    let mut r = range.split(|&b| b == b'-');
    let mut t = tag.split(|&b| b == b'-');
    // 2. The first subtags must match, or the range's must be `*`.
    let (Some(r0), Some(t0)) = (r.next(), t.next()) else {
        return false;
    };
    if r0 != b"*" && !r0.eq_ignore_ascii_case(t0) {
        return false;
    }
    let mut t_cur = t.next();
    // 3. Walk the rest of the range.
    for rs in r {
        // A. A wildcard matches zero or more subtags: skip it.
        if rs == b"*" {
            continue;
        }
        loop {
            match t_cur {
                // B. No tag subtags left: no match.
                None => return false,
                // C. Equal: both move on.
                Some(ts) if ts.eq_ignore_ascii_case(rs) => {
                    t_cur = t.next();
                    break;
                }
                // D. A singleton in the tag stops the search.
                Some(ts) if ts.len() == 1 => return false,
                // E. Otherwise the tag moves on.
                Some(_) => t_cur = t.next(),
            }
        }
    }
    true
}

/// Whether `tag` is a well-formed language tag (RFC 5646 2.1's
/// `Language-Tag` production), ASCII case-insensitively.
pub fn well_formed(tag: &[u8]) -> bool {
    find(GRANDFATHERED, &tag.to_ascii_lowercase()).is_some() || parse(tag).is_some()
}

/// A tag's subtags, and where each part ends (a part starts where the one
/// before it ends, and is empty when absent).
struct Parts<'a> {
    subtags: Vec<&'a [u8]>,
    /// 1, or 0 for a tag that is only private use.
    language: usize,
    extlangs: usize,
    script: usize,
    region: usize,
    variants: usize,
    extensions: usize,
}

impl<'a> Parts<'a> {
    /// The primary language subtag, or empty.
    fn language(&self) -> &'a [u8] {
        self.subtags[..self.language]
            .first()
            .copied()
            .unwrap_or(b"")
    }
    fn extlangs(&self) -> &[&'a [u8]] {
        &self.subtags[self.language..self.extlangs]
    }
    fn script(&self) -> Option<&'a [u8]> {
        self.subtags[self.extlangs..self.script].first().copied()
    }
    fn region(&self) -> Option<&'a [u8]> {
        self.subtags[self.script..self.region].first().copied()
    }
    fn variants(&self) -> &[&'a [u8]] {
        &self.subtags[self.region..self.variants]
    }
    /// The extensions, each with its singleton first.
    fn extensions(&self) -> Vec<&[&'a [u8]]> {
        self.subtags[self.variants..self.extensions]
            .chunk_by(|_, next| next.len() > 1)
            .collect()
    }
    /// The private use part, `x` first.
    fn private_use(&self) -> &[&'a [u8]] {
        &self.subtags[self.extensions..]
    }

    /// The conditions on a valid tag that don't need the registry, for a
    /// lowercase tag.
    fn is_valid(&self) -> bool {
        let distinct = |mut subtags: Vec<&[u8]>| {
            subtags.sort_unstable();
            subtags.windows(2).all(|w| w[0] != w[1])
        };
        self.extlangs().len() <= 1
            && distinct(self.variants().to_vec())
            && distinct(self.extensions().iter().map(|e| e[0]).collect())
    }
}

/// The parts of a tag that matches RFC 5646 2.1's `langtag` or `privateuse`
/// production, or `None`.
fn parse(tag: &[u8]) -> Option<Parts<'_>> {
    let subtags: Vec<&[u8]> = tag.split(|&b| b == b'-').collect();
    if subtags
        .iter()
        .any(|s| s.is_empty() || s.len() > 8 || !s.iter().all(u8::is_ascii_alphanumeric))
    {
        return None;
    }
    let alpha = |s: &[u8]| s.iter().all(u8::is_ascii_alphabetic);
    let digit = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    let n = subtags.len();
    // privateuse = "x" 1*("-" (1*8alphanum)), which runs to the end.
    let private = |i: usize| subtags[i].eq_ignore_ascii_case(b"x") && i + 1 < n;
    if private(0) {
        return Some(Parts {
            subtags,
            language: 0,
            extlangs: 0,
            script: 0,
            region: 0,
            variants: 0,
            extensions: 0,
        });
    }
    // language = 2*3ALPHA ["-" extlang] / 4ALPHA / 5*8ALPHA
    let lang = subtags[0];
    if !alpha(lang) || lang.len() < 2 {
        return None;
    }
    let mut i = 1;
    if lang.len() <= 3 {
        // extlang = 3ALPHA *2("-" 3ALPHA)
        while i <= 3 && i < n && subtags[i].len() == 3 && alpha(subtags[i]) {
            i += 1;
        }
    }
    let extlangs = i;
    // ["-" script]: 4ALPHA
    if i < n && subtags[i].len() == 4 && alpha(subtags[i]) {
        i += 1;
    }
    let script = i;
    // ["-" region]: 2ALPHA / 3DIGIT
    if i < n
        && ((subtags[i].len() == 2 && alpha(subtags[i]))
            || (subtags[i].len() == 3 && digit(subtags[i])))
    {
        i += 1;
    }
    let region = i;
    // *("-" variant): 5*8alphanum / (DIGIT 3alphanum)
    while i < n
        && (subtags[i].len() >= 5 || (subtags[i].len() == 4 && subtags[i][0].is_ascii_digit()))
    {
        i += 1;
    }
    let variants = i;
    // *("-" extension): singleton 1*("-" (2*8alphanum))
    while i < n && subtags[i].len() == 1 && !subtags[i].eq_ignore_ascii_case(b"x") {
        let start = i;
        i += 1;
        while i < n && subtags[i].len() >= 2 {
            i += 1;
        }
        if i == start + 1 {
            return None;
        }
    }
    let extensions = i;
    // ["-" privateuse]
    (i == n || private(i)).then_some(Parts {
        subtags,
        language: 1,
        extlangs,
        script,
        region,
        variants,
        extensions,
    })
}

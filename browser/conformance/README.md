# Conformance

Pass rates on the official suites. CI prints the current numbers in each
run's summary and uploads them as the `browser-conformance` artifact.

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| html5lib-tests `tokenizer/` | c5495c5 | 7046 / 7046 | tokens, error codes and error positions; each test run whole, one code point at a time, and in random chunks |
| WPT `html/syntax/parsing` tree construction (`*.dat`) | 6852422 | 3898 / 3898 runnable | the tree, in documents and fragments, scripting on and off; whole, per code point (same parse errors too) and random chunks. 6 more are blocked, see below |

`xmlViolation.test` is not counted: it tests the XML-infoset coercion an XML
serializer applies, not the HTML tokenizer.

## Errata

[`html5lib-tokenizer-errata.json`](html5lib-tokenizer-errata.json) lists
expectations in the suite that contradict the standard, each with the reason
and the spec-derived correction we test against instead. The harness fails if
an erratum stops matching the suite (for example after an upstream fix), so
the list can't go stale silently.

## Tree construction: blocked tests

Blocked tests are counted apart, never as passes:

- **6 need the JS engine**: the `scripted_*.dat` files expect `<script>` to
  run and call `document.write` during parsing.
- Tests that need DOM behaviour not built yet go in
  [`wpt-tree-blocked.json`](wpt-tree-blocked.json) with the reason. It is
  empty: the 8 tests that expect `<selectedcontent>` to mirror the selected
  `<option>` pass since the DOM gained the select element model. The
  harness fails if a listed test starts passing.

## Tree construction: parse error counts

The suite's own README says only the number of parse errors matters, and
its counts come from an older implementation's choices (for example one
error per character of foster-parented text). The standard itself doesn't
fix a count for runs of text. So counts are gated against the suite where
they match (currently 2931 of 3898), and every difference elsewhere is pinned
in [`wpt-tree-error-counts.json`](wpt-tree-error-counts.json): a change to
which errors the tree builder reports fails CI until that file is regenerated
(`TREE_ERROR_COUNTS_OUT=<path>`) and the change reviewed.
Our errors are deterministic: chunking never changes their number or order,
which the harness and the property tests check.

[`wpt-tree-errata.json`](wpt-tree-errata.json) holds corrections where a
tree expectation contradicts the standard. It is empty: no tree expectation
needed correcting.

## CSS tokenizer

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| romainmenke/css-tokenizer-tests | 0db1d12 | 287 / 287 | token type, raw text, start and end index, and the structured value (unescaped value, numeric value, type flag, sign, unit); each test run whole, one code point at a time, and in random chunks, which must all give the same tokens and errors |

The suite reports comments as tokens, as our tokenizer does, so they are
compared too. [`css-tokenizer-errata.json`](css-tokenizer-errata.json)
corrects 2 tests where the suite contradicts css-syntax-3 4.3.4: after
`url(`, all whitespace but the last code point belongs to the function
token. Types and values are unchanged; the harness fails if an erratum
stops differing from the suite.

The suite has no expected parse errors, so error kinds and offsets are
checked against a literal model of the spec (`crates/css/tests/common/reference.rs`)
on random inputs, together with every token, value and offset.

## CSS parser

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| SimonSapin/css-parsing-tests | 203ce36 | 149 / 149 | component_value_list, one_component_value, declaration_list, one_declaration, rule_list, one_rule, stylesheet and blocks_contents; stylesheet_bytes, An+B and color files are for later stages |

The suite follows the 2021 Candidate Recommendation; we follow the 2026
text of css-syntax-3 section 5 (nested rules, nested declarations,
speculative declaration parsing, custom properties keep their original
text). Two kinds of difference are handled:

- Mechanical conversions of the expected output: the suite's
  `["error", "eof-in-string"]`, `["error", "eof-in-url"]` and
  `["error", "invalid"]` markers, which its reference implementation puts
  in the tree where a parse error happened, are dropped (the spec reports
  parse errors apart, and ours are checked against the model below), and
  the 2021 match tokens (`~=`, `|=`, `^=`, `$=`, `*=`, `||`) are split into
  the two delims the 2026 tokenizer gives.
- [`css-parsing-errata.json`](css-parsing-errata.json) replaces the
  expected output of 16 tests where the 2026 text gives a different tree,
  each with the section it follows. The harness fails if an erratum stops
  differing from the suite.

Parse error kinds and offsets are checked against a literal recursive
model of section 5 (`crates/css/tests/common/parse_reference.rs`) on
random token streams for all seven entry points. A hostile-input test
times 15 input shapes (deep nesting, unclosed blocks, long speculative
declarations) at three sizes and fails on worse than linear growth.

## CSS An+B

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| SimonSapin/css-parsing-tests `An+B.json` | 203ce36 | 128 / 128 | A and B, or no match |
| web-platform-tests `css/css-syntax/anb-parsing.html` | 6852422 | 67 / 67 | each `testANB` call read from the file: parsed and serialized |
| web-platform-tests `css/css-syntax/anb-serialization.html` | 6852422 | 20 / 20 | as above |

No errata. A and B are clamped to `i32` (css-values-4 5.1 lets a UA clamp
integers to the range it supports), with the negation in clauses such as
`-n- <integer>` done before clamping. Random token streams are checked
against a literal model that writes out each clause of the grammar in 6.2
as a sequence of token matchers, for whole values and for the longest
matching prefix.

## Selectors

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| web-platform-tests `css/selectors/parsing` | 6852422 | 352 / 352 | every `test_valid_selector`, `test_invalid_selector` and related call, read from the files' JavaScript; each run through "parse a selector" and as a style rule's prelude (the two must agree), and each valid serialization parsed again (it must give itself back) |
| web-platform-tests `dom/nodes` (Selectors API) | 6852422 | 941 / 941 | `selectors.js` against `ParentNode-querySelector-All-content.html` parsed with `optimal-html`, set up as `ParentNode-querySelector-All.js` does (namespaced elements, clones, appended divs), in the document, element, detached element and fragment contexts: every `querySelectorAll` case, the invalid selectors, `null`/`undefined` tag names and `*` in tree order |
| web-platform-tests `css/selectors/i18n/css3-selectors-lang-*`, `css/selectors/selectors-4/lang-*` | 6852422 | 104 / 104 | each `offsetWidth` assert, "must be green" reference test and `querySelectorAll` count, through a cascade just big enough for them; 12 with errata |
| web-platform-tests `css/css-shadow` (with `part`), `css/selectors/featureless-*`, `css/css-nesting/host-nesting-*` | 6852422 | 273 / 273 | 153 files: the `assert_*` calls that follow a straight-line script, each reference test's "a green box and no red", and the two featureless tables, through a small script reader and cascade; 6 with errata |

Four files are left out because their features are Selectors Level 5 or
tentative: `parse-heading.html` (`:heading`), the two
`*class-prefix.tentative.html` files, and `parse-has-slotted.tentative.html`
(functional `:has-slotted()`; css-shadow-1 has only `:has-slotted`).

[`wpt-selectors-errata.json`](wpt-selectors-errata.json) records 5 cases
where the 2026 spec text gives another answer than the test: `:lang()`
arguments serialize as strings (cssom-1 5.2), `:has()` is syntactically
allowed after the element-backed `::part()` (css-pseudo-4 section 5), and
user action pseudo-classes are allowed after `::slotted()` (selectors-4
3.6.3). The harness fails if an erratum stops being needed.

`crates/selectors/tests/common/reference.rs` is a literal model written
separately: it builds its own component value tree, parses the section 16
grammar production by production with no restrictions, and then checks
every validity rule in a second pass, with its own cssom-1 serializer.
Random selectors (from fragments, and from the grammar's shapes with
nested functional pseudo-classes) must get the same validity and
serialization from both, with and without a default namespace. Valid
serializations must parse back to themselves with the same specificity.
`crates/selectors/tests/scaling.rs` times 17 hostile shapes (long
compounds and lists, deep blocks in forgiving arguments, nesting past the
limit) at three sizes with `CSS_SCALING=1`.

For matching, the XHTML variant of the Selectors API tests
(`ParentNode-querySelector-All-xht.xht`) waits for an XML parser, and the
`matches()` and scoped cases of `selectors.js` (`scopedSelectors`) and the
other `dom/nodes` querySelector tests, which build their trees from script,
wait for the script engine. [`wpt-query-errata.json`](wpt-query-errata.json)
records 8 cases (2 selectors in 4 contexts): selectors-4 13.2 now lets an
`:empty` element hold document white space, so `<p> </p>` is empty.
`crates/selectors/tests/common/match_reference.rs` is a literal model of
matching (every candidate tried, `:has()` searching the whole tree), run
against random trees (any namespace, text, comments, a fragment) and random
selectors for every element, with no scoping root, an element, the
document and a fragment as the scoping root, with and without quirks mode
and a nesting parent; `query_all` must equal filtering the subtree, and
matching every element through one `MatchSession` in reverse and in
rotated order (caches filled from elsewhere first) must agree too. The
scaling test also times matching: linear on wide trees for 12 hostile
selectors, and linear on one run of up to 320,000 siblings and one chain of
up to 320,000 ancestors for 20 selectors that make each element look at all
of its earlier siblings or ancestors unless earlier answers are reused
(`~`, `:nth-*()` with and without `of S`, `:*-of-type`, descendant chains,
and `:has()` with descendant and sibling combinators), in tree order and in
reverse. Without the caches the first of them does not finish in 5 minutes.
A second random test aims at `:has()`, with relative selectors of up to four
compound selectors.

`:lang()` compares canonical extlang forms (RFC 5646 4.5), with data from the
IANA Language Subtag Registry of 2026-11-30 (Unicode CLDR's copy, pinned).
`crates/selectors/tests/lang.rs` checks the generated tables and the code
against a literal model that reads the registry itself, on every record and
on random tags. [`wpt-lang-errata.json`](wpt-lang-errata.json) records 12
cases: selectors-4 7.2 makes ill-formed ranges and tags (`fr-x`, `x`) match
nothing, and canonicalizes both sides, where the tests apply extended
filtering alone. An unregistered subtag still matches, although 7.2 also
says that tags that aren't valid match nothing: its own example says
`:lang(qq)` could match with `qq` unregistered, 24 of these test files need
`lang=xx` to match, and a subtag registered after a release would otherwise
stop matching in it. The conditions on validity that don't depend on the
registry (no repeated variant or singleton, one extlang at most) apply.

In the shadow tree tests, the harness attaches declarative shadow roots
itself (our HTML parser doesn't make them yet). [`wpt-shadow.json`](wpt-shadow.json)
lists every file that is left out with the reason: features outside
selectors (`@font-face`, animations, constructed style sheets), parsing and
script interface tests, scripts with functions, loops or events, and the
tentative functional `:has-slotted()`. A file that isn't listed must run.
Its 6 errata are for `featureless-007.html`, which expects a default
namespace to keep `:is(:host)`, `:where(:host)` and `:not(:not(:host))` from
matching the host; selectors-4 says that it does not prevent the match.

`crates/selectors/tests/shadow_differential.rs` runs the literal model on
random documents with nested shadow trees, named slots, fallback content and
exported parts: each selector is taken as the document's and as each shadow
tree's, against every element there, with fresh and shared caches, with and
without scoping roots and nesting, and `::slotted()` and `::part()` against
every element of every tree. The model reads the flattened slottables and
the part element map off their definitions. `:scope` with no scoping root
matches nothing in a shadow tree: css-shadow-1's list of what matches the
host leaves it out and `scope-pseudo-in-shadow.html` tests that, though
selectors-4 8.4 makes it equivalent to `:host`. Pseudo-elements after
`::slotted()` and `::part()`, and those that `exportparts` forwards, are left
to the cascade.

## Cascade

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| web-platform-tests `css/css-cascade/layer-basic.html`, `layer-important.html` | 6852422 | 43 / 43 | each case's `style` read from the script's `testCases` array; both `target` elements must cascade `color` to `green` |
| web-platform-tests `css/css-cascade/layer-vs-inline-style.html` | 6852422 | 4 / 4 | the case's sheet and inline style; `#target`'s `background-color` must be `#reference`'s (`green`) |
| web-platform-tests `css/css-cascade/layer-rule-invalid-name.html` | 6852422 | 4 / 4 | each `<style>`'s rule count |
| web-platform-tests `css/css-cascade/parsing/layer.html` | 6852422 | 11 / 11 | `test_valid_rule` / `test_invalid_rule`: a valid `@layer` declares a layer |
| web-platform-tests `css/css-cascade/parsing/layer-import-parsing.html` | 6852422 | 13 / 13 | a valid layered `@import` declares its layer; with an invalid `layer()` it stays a valid import (the `@import` after it still counts) |
| web-platform-tests static pages in `css/css-cascade` and `css/css-nesting` | 6852422 | 49 / 49 | the page's `<style>` elements and markup (parsed by `optimal-html`), and each `getComputedStyle` assert written out as (element, property, value) in `crates/style/tests/wpt.rs`: `layers-basic`, `important-vs-inline-001` (first assert), `nesting-layer`, `top-level-parent-pseudo-specificity`, `implicit-nesting-ident`, `nested-error-recovery`, `nested-declarations-matching`, `revert-rule-basic`, `revert-rule-important`, `revert-rule-layer`, `revert-rule-custom-property`, `revert-rule-revert-layer`, `nesting-revert-rule` (`#test1` to `#test3`), `inherit-initial` |
| web-platform-tests reftests of the defaulting keywords in `css/css-cascade` | 6852422 | 36 / 36 (20 pages) | each page "passes if there is a filled green square" (or names its condition, or matches a reference page); the specified values that make it so are written out in `crates/style/tests/wpt.rs` with the reasoning: `revert-layer-001` to `-003`, `-005` to `-007`, `-009`, `-012`, `revert-val-001`, `-002`, `unset-val-001`, `-002`, `initial-color-background-001`, `initial-background-color`, `all-prop-001`, `-002`, `all-prop-{inherit,initial,revert,unset}-color`. Pages whose result depends on the user agent sheet get its `display: block` rule for `div` and `p`, copied from the HTML standard's rendering section |
| web-platform-tests `*crash*.html` in both directories | 6852422 | 14 / 14 | every page collected and cascaded without a panic |

## Value grammars

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| web-platform-tests `test_valid_value` / `test_invalid_value` calls in `css/css-values` and the `parsing` directory of each module the property table cites | 6852422 | 3,146 / 3,354 (208 listed) | `crates/style/tests/wpt_values.rs`: every call whose property and value are string literals, for properties in the table (824 calls for other properties and 264 non-literal calls are counted, not run; `*.tentative.*` pages skipped). Only validity is checked here: whether the declaration is kept |
| web-platform-tests expected serializations of the valid longhand cases, plus the `css/css-values` math serialization pages and the `css/css-color/parsing` color tables | 6852422 | 2,231 / 2,339 (108 listed) | `wpt_valid_values_serialize` in the same file: the specified value's serialization must be one of the expected strings. 1,253 cases are page calls; 1,086 come from the pages' own helpers (`test_serialization`-style math pages with their templates, the fuzzy `rgb`/`hsl`/`hwb` tables within 0.01 per number, the exact `lab()` table and the `color()` template loop). 317 shorthand cases are counted and not run (shorthand serialization is a later step), as are values holding a substitution function |

The 208 listed cases are in `conformance/wpt-values-expected.json`, each
with its reason; the harness fails when a listed case passes. 196 are
later spec levels the table doesn't follow yet: css-color-5 (81),
css-sizing-4 (24), css-fonts-5 (18), css-images-4 `image()` and
`cross-fade()` (16), css-transforms-2 (16), container query units (8),
css-backgrounds-4 (6), css-logical-1 (4), css-overflow-4 (3), plus 12
invalid uses of `attr()`, `inherit()` and `random-item()`, whose own
argument grammars aren't checked yet (`var()`'s is). The other 18 are errata, where the test
disagrees with the spec text at 7027ab6:

- css-align-3 gives `align-items` and `justify-items`
  `<overflow-position>? <self-position>`, which `normal` is not part of, so
  `safe normal` is invalid (8);
- css-align-3 defines `<baseline-position> = [ first | last ]? &&
  baseline`, so `baseline last` is valid (5);
- css-fonts-4 puts no parse-time limit on the `font-language-override`
  string (4);
- css-content-3 replaced `quotes: match-parent` with the placeholder
  `bikeshed-this` (issue 5478), left out until it is named (2, see
  `property::GRAMMAR_DEVIATIONS`);
- css-counter-styles-3 `symbols()` allows `<image>` symbols (1).

The grammars are checked against the spec text
(`crates/style/tests/value_grammars.rs`): every production and property
grammar as written in its spec's definition, every unit and its canonical
factor, the 148 named colors and the system colors. Where the spec states
a rule in prose (a unitless zero in `flex`, generic names in
`font-family`, four-character tags, the `circle`/`ellipse` sizes of
`radial-gradient()`), the table holds an equivalent grammar and the
sentence it stands for, and the test finds that sentence in the spec.
Three property grammars deviate on purpose, each with its reason
(`property::GRAMMAR_DEVIATIONS`).

The matcher is checked against a literal reading of css-values-4 2
(`crates/style/tests/values_matcher_reference.rs`): on random grammars of
every combinator and multiplier, with grammar commas and functions, the
reference writes out every sentence the grammar describes and drops
grammar commas by the three conditions of "Commas", and the two must agree
on random values and on sentences of the grammar. This found one bug,
fixed: a `#` list that could start with an empty repetition didn't try the
separator after it. Hand-worked cases (`values_hand_worked.rs`) cover the
calc() white space and type rules, percentage contexts, each math
function, ranges, unitless zero, the comma rule, colors and the
reorderable combinators. Matching time grows linearly with the value on
long and nested hostile values for every property (`scaling.rs`,
`CSS_SCALING=1`).

The 108 listed serialization cases are in
`conformance/wpt-serialization-expected.json`, each with its reason; the
harness fails when a listed case passes. 21 are later spec levels:
`palette-mix()` percentages, which css-fonts-4 normalizes by css-color-5
(18), and `sibling-index()`, which is css-values-5 (3). The other 87 are
places where the test disagrees with the spec text at 7027ab6:

- css-cascade-5 "Value Aliasing" converts a legacy value alias at parse
  time, so `flex-start` and `flex-end` (css-align-3) are declared as, and
  serialize as, `flow-start` and `flow-end`; the tests expect the alias
  back, though the computed value tests expect the new value (14);
- a second `auto` in `caret-color` is what an omitted second value means
  (css-ui-4), so it is omitted, by the same cssom-1 rule as the counter
  integers below (2);
- css-color-4 "Resolving color() values" makes only the computed and used
  value of `color(xyz ...)` be `xyz-d65`; for the sRGB functions it says
  "declared, computed and used", so the declared value keeps `xyz` (34);
- `hanging-punctuation` components are written in grammar order, the
  canonical order cssom-1 asks for; the tests keep the author's order (8);
- `transform-origin` with one value stays one value: css-transforms-1
  assumes the missing ones but has no serialization text that writes them
  (8);
- `counter-increment`, `counter-reset` and `counter-set` omit an integer
  equal to its default, by cssom-1's rule to omit what can be omitted (9);
- a single-child Product in a calculation is its child, so
  `calc(pow(2, sign(1em - 18px)))` serializes as `pow(...)`. The literal
  reading (no unwrap) keeps `calc()` here, but fails 11 cases elsewhere,
  including `calc(clamp(1px, 1em, 1vh))`, which `clamp-length-serialize`
  expects as `clamp(1px, 1em, 1vh)`: the tests disagree with each other
  (3);
- `background-size: auto` serializes as `auto auto`, as css-backgrounds-3
  "Serialization of background-size values" says (2);
- `translateX()` is written `translatex()`, the lowercase name of
  css-values-4 "Serialization of Functional Notations"; the same page
  expects `skewx()` (2);
- `1.28rad` in `lch()` and `oklch()` is `73.338598` to cssom-1's six
  decimals; the tests expect six significant digits (2);
- a first color stop at `0%` drops the `0%`, as css-images-3's own
  serialization example does (`red 0%` becomes `red`), since an omitted
  first position is 0%; the tests keep it (2);
- `font-style: oblique 0deg` is not `normal`: css-fonts-4 matches them by
  different paths and defines no equivalence (1).

There are no computed values yet, so a value is checked as the specified
value's text (a declaration's value as written, or the property table's
initial value), and an expected `rgb(0, 128, 0)` is the computed value of
the keyword `green` (likewise red, yellow, black, and `rgba(0, 0, 0, 0)`
for `transparent`).

The property table (`crates/style/src/property.rs`, 154 longhands, 29
shorthands, 2 legacy aliases) is checked against the property definition
tables of the specs it cites, at csswg-drafts 7027ab6
(`crates/style/tests/property_table.rs`): every longhand's initial value
and inherited flag, every shorthand's definition and longhands.

No errata. Two bugs were found by these files and fixed: a `@layer`
statement inside a style rule is invalid (only at-rules that hold style
rules nest; `nesting-layer.html`), and an `@import` whose `layer()` holds
no valid name is still a valid import, with that `layer()` read as a
condition (`layer-import-parsing.html`).

Waiting, with the reason (the rest of both directories):

- **script**: CSSOM edits and serialization (`layer-cssom-*`,
  `layer-rules-cssom`, `layer-replaceSync-*`, `layer-stylesheet-*`,
  `layer-statement-before-import`, `cssom`, `set-selector-text`,
  `nested-declarations-cssom*`, `serialize-group-rules-with-decls`,
  `css-nesting/parsing`, `idlharness`), and the tests that change the page
  and check again (`*invalidation*`, `duplicate-stylesheets`,
  `import-removal`, the later asserts of `important-vs-inline-*` and of
  `nested-declarations-matching`);
- **`@import` loading**: `layer-import`, `import-*`;
- **conditional rules** (`@media`, `@supports`, `@container`):
  `layer-media-*`, `conditional-*`, `supports-*`, `nested-media-in-layer`,
  `mixed-declarations-rules`, `#test1` of `nested-error-recovery` and the
  `@media` cases of `nested-declarations-matching`;
- **`@scope`**: `at-scope-*`, `scope-*`, the `@scope` cases of
  `nested-declarations-matching`;
- **defaulting keywords, needing something else first**: script
  (`revert-val-004` after its class change, `-011`, `all-prop-revert-noop`,
  `all-prop-revert-layer-noop`, `all-prop-revert-layer` (every property of
  a browser), `unset-value-storage`, `inline-style-*`), animations and
  transitions (`revert-layer-008`, `-010`, `-011`, `revert-val-003`, `-006`,
  `-007`), a user agent sheet with `h1` margins (`revert-val-005`, which
  also needs logical properties), shadow trees (`revert-layer-004`, `-013`,
  `-014`, `-015`, `revert-rule-shadow`), `@scope` (`#test4` of
  `nesting-revert-rule`), `:visited` (`all-prop-*-visited`), XML
  documents (`all-prop-initial-xml`);
- **`revert-rule-cycle.tentative.html`** (tentative): it expects a cycle
  between `revert-rule !important` and `revert-layer` to give `unset`.
  The spec text rolls back "as if" the reverted declarations were absent;
  reading that as cumulative, as the other `revert-rule` tests need (a
  chain of `revert-rule` works), there is no cycle and the result is the
  lower layer's value (`red` there). Recorded here, not as an erratum,
  until the test leaves tentative status;
- **shadow trees**: `layer-slotted-rule`, `layer-order-invalidation-shadow-dom`,
  `host-nesting-*`;
- **pseudo-element styles**: the `::after` case of
  `nested-declarations-matching`;
- **other at-rules** (`@font-face`, `@keyframes`, `@counter-style`,
  `@property` in layers): `layer-*-override`;
- **rendering**: the reftests.

`crates/style/tests/common/reference.rs` is a literal model written
separately: placement of `@import` and `@namespace` checked against the
list of every earlier valid rule, layers kept as full names and ordered by
comparing them segment by segment, nested selectors made absolute as text
(`& ` written in front) and parsed again, every declaration tried on every
element with a fresh matcher, and a sort that follows css-cascade-5 6.1
criterion by criterion. Random sheets (nesting, named, nested, anonymous
and invalid layers, layer statements, `@namespace` and `@import` in and
out of place, dropped at-rules, invalid selectors, `!important`, three
origins) on random trees with style attributes, in and out of quirks mode,
must give every element the same declarations in the same order (100,000
cases passed locally). `crates/style/tests/scaling.rs` (with
`CSS_SCALING=1`) times 14 hostile shapes (many rules, long selector lists,
many classes, deep and wide trees, many layers, deep layers, deep nesting
with many rules, long style attributes), which must grow linearly.

## Computed values

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| web-platform-tests `test_computed_value` calls in the same directories as the value tests | 6852422 | 1,338 / 1,576 (238 listed) | `crates/style/tests/wpt_computed.rs`: each page's `<style>` elements are its author sheets and its markup the tree; the case's declaration is added to `#target`'s `style` attribute, every element's values are computed root first, and `#target`'s resolved value, serialized, must be one the call accepts. No user-agent sheet, an 800×600 viewport, fallback font metrics. 231 shorthand cases, 462 cases of properties not in the table and 126 calls with a comparison function or non-literal arguments are counted, not run |

The 238 listed cases are in `conformance/wpt-computed-expected.json`,
each with its reason; the harness fails when a listed case passes.
147 are values not valid here (the later spec levels and substitution
functions the value tests list). 36 need layout: the resolved value of
`padding`, `width` and `transform-origin` is the used value (cssom-1
#resolved-values), and a percentage needs the containing block or the
reference box. 44 are rules not built yet: `palette-mix()` and the
substitution functions other than `var()`. 11 are errata, where the test disagrees with the
spec text at 7027ab6:

- `background-size: auto` computes and serializes as `auto auto`
  (css-backgrounds-3 #bg-size-serialization) (5);
- `font-style: oblique 0deg` stays `oblique 0deg`: the computed value is
  "the keyword specified, plus angle in degrees if specified" (2);
- a color stop with two positions stays one stop: it is equivalent to two
  stops of that color (css-images-4 #color-stop-syntax), and the shorter
  form is serialized (1);
- `calc(10% + 0px)` keeps both terms: simplification only combines
  identical units (1);
- a first color stop at `0%` drops the `0%`, and `1.5708rad` is
  `90.00021deg` to six decimal places, as in the serialization errata (2).

Hand-worked cases (`values_computed_hand_worked.rs`) cover every length
unit against odd font metrics and viewport sizes, canonical angles, math
functions (relative units, kept percentages, NaN, infinity, ranges),
integer rounding, colors and `currentcolor`, `font-size` keywords and
relative sizes, font-relative units in font properties, the
`font-weight` table's edges, `line-height`, border width snapping,
`opacity`, and inheritance of computed values.

## Custom properties and `var()`

| Suite | Pinned commit | Passed | Notes |
|---|---|---|---|
| web-platform-tests `css/css-variables` | 6852422 | 524 / 577 (53 listed) | `crates/style/tests/wpt_variables.rs`: 192 pages. There is no script engine, so the harness reads what each page's script does and does the same: every innermost element of a green-text reftest must compute to green, tables of cases are read and run, and single asserts are listed in the harness and checked against the page. The pages' `test_valid_value` and `test_computed_value` calls run with the tables above. 60 pages are not run, each with its reason in the harness (animations, script changes through CSSOM, pseudo-elements, external sheets, `@font-face`, pictures, and crash tests with nothing to compare) |

The 53 listed cases are in `conformance/wpt-variables-expected.json`; the
harness fails when a listed case passes. 34 need a shorthand's value split
into its longhands' values, 9 need `@property`, 5 need `ident()`, `attr()`,
`if()` or `random-item()`, 2 are of properties not in the table and 1 needs
the system color palette. 2 are errata, where the test disagrees with the
spec text at 7027ab6:

- `variable-substitution-variable-declaration.html` `#target6` expects
  `--varC` to keep its value, but a fallback that is used is substituted
  (css-values-5 appendix A), so `--varC` is in the cycle;
- a gradient's first and last color stops drop the `0%` and `100%` they
  would have without them, as in the serialization errata.

Values keep the comments, case and number formats they were written
with, and `/**/` goes between two tokens that would read as one, by
css-syntax-3's serialization table. The table leaves out four pairs, which
are kept apart here too: `--` and `>`, `<!` and `--`, an escape and a
space, and a backslash and anything but a newline.

`crates/style/tests/common/substitution_model.rs` is a literal model
written separately, on lists of tokens: it follows each step of the
replacement algorithms and finds cycles by asking, for each property,
whether it reaches itself. Random sets of custom properties (fallbacks,
names made by substitution, `...var()`, `{}` arguments, variable units,
CSS-wide keywords, cycles, two elements) must give the same tokens (100,000
cases passed locally). `substitution_hand_worked.rs` has the specs'
examples and every row of the serialization table.
`substitution_scaling.rs` times 18 hostile shapes (long chains and cycles,
deep nesting, many references), which must grow linearly, and checks that
4 that would grow without bound are cut off: a value may grow to 2 MiB by
substitution, and one element may copy 32 MiB.

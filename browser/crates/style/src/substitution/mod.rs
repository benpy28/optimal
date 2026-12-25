//! Arbitrary substitution (css-values-5 appendix A, css-variables-2):
//! replacing `var()`, and variable units such as `2--gap`, in the values
//! that apply to an element.
//!
//! For each custom property that applies, `Resolver::custom_properties`
//! gives its computed value; for any other property, `Resolver::value`
//! gives the text its value becomes. Both follow the spec's algorithms:
//! functions in order, early-invoked (`...var()`) ones before the arguments
//! are split, a fallback only when the custom property has no value, and
//! every property of a cycle invalid.
//!
//! Design choices (chosen, why, rejected):
//!
//! - **A result is text**, joined so it reads back as the same tokens (see
//!   the notes of `text.rs`). Why: a computed custom property has to serialize as the
//!   author wrote it, comments and number formats included, and text is
//!   the smallest form that does; what a value refers to is copied into it
//!   without being read. Rejected: token lists (each token owns its
//!   strings, and the text would be needed as well).
//! - **An explicit stack** (`Frame`) runs the nested algorithms, so
//!   neither a long chain of properties nor deep nesting can exhaust the
//!   thread's stack.
//! - **Cycles are strongly connected components** (Tarjan's algorithm),
//!   found while the values are computed, each property once. The spec's
//!   guards mark the properties between the two visits of one as cyclic;
//!   a component is what they mark when every property is started from in
//!   turn. A reference counts when it is evaluated: one in a fallback that
//!   isn't used makes no cycle (WPT `variable-cycles.html`).
//! - **Limits** ([`MAX_TEXT`], [`MAX_WORK`]) on what expands ("UAs must
//!   impose a UA-defined limit", css-values-5 #long-substitution). They
//!   count bytes, not tokens: a token is a byte at least, and memory is
//!   what they protect.
//!
//! `attr()`, `env()`, `ident()`, `if()`, `inherit()`, `random-item()` and
//! custom functions aren't replaced yet: one that is reached makes its
//! value invalid at computed-value time.

mod replace;
pub(crate) mod syntax;
mod text;

pub use replace::{CustomValue, MAX_TEXT, MAX_WORK, Substituted};
pub(crate) use replace::{Declared, Resolver};

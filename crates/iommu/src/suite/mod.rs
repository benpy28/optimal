//! Tests: hand-worked machines and register values (with the working in
//! comments), and random topologies against a plain reference model.

mod build;
mod cover;
mod domain;
mod formats;
mod live;
mod regs;
mod remap;
mod ring;
mod space;
mod storm;

use proptest::test_runner::Config;

/// `PROPTEST_CASES` overrides each property's own number of cases.
fn config(default: u32) -> Config {
    let n = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok());
    Config::with_cases(n.unwrap_or(default))
}

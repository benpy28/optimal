//! Anti-rollback: the security version number (SVN) floor a config must
//! reach (DESIGN.md, "Security version number and anti-rollback"; the
//! rules are boot.md's "TPM ownership and the anti-rollback counter").
//!
//! The loader never raises the floor. It only reads it:
//!
//! - From the TPM anti-rollback counter, when the counter and its write-once
//!   base both exist as Optimal defines them (`tpmnv`): floor = counter − base.
//!   Configs on the ESP never move it, so a newer config copied there (or a
//!   security update whose kernel hangs) cannot stop an older slot booting.
//! - From the B2 floor variable on machines without a TPM.
//! - Otherwise (no anti-rollback state yet, a cleared TPM, a missing or
//!   corrupt variable), from the highest SVN among the bootable configs on
//!   the ESP, so the floor is never above the highest SVN that can boot.
//!
//! In every case the floor is at least the loader's built-in minimum, which
//! survives a TPM clear because it is part of the signed loader binary.

/// Where the loader's floor comes from on this boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authority {
    /// The TPM counter and its base were read and are defined as Optimal
    /// defines them (`tpmnv::public_ok`). `counter < base` cannot happen on an intact TPM (the counter
    /// only increases and the base is locked), so it is treated as
    /// tampering.
    TpmCounter { counter: u64, base: u64 },
    /// The B2 floor variable (no TPM) was read and is well formed.
    Variable(u64),
    /// Nothing trustworthy to read: no anti-rollback state set up yet, a
    /// cleared or redefined TPM, or a missing or corrupt B2 variable.
    None(NoAuthority),
}

/// Why there is no floor authority, for the console message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoAuthority {
    /// No anti-rollback counter or floor variable has been set up yet.
    NotSetUp,
    /// The counter, its base or the SRK is missing or has another name, or
    /// the counter is below its base: the TPM was cleared or tampered with.
    TpmCleared,
    /// The TPM did not answer the reads (or is in failure mode).
    TpmUnreadable,
    /// The B2 floor variable (read only without a TPM) is malformed, has
    /// attributes other than non-volatile and boot-services-only, or could
    /// not be read. A missing one is `NotSetUp`.
    VariableBad,
}

/// The floor and the rule that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Floor {
    pub value: u64,
    pub rule: Rule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// The built-in minimum was the largest term.
    BuiltIn,
    /// counter − base.
    Counter,
    /// The B2 variable.
    Variable,
    /// The highest SVN among the bootable configs on the ESP.
    HighestPresent(NoAuthority),
}

impl Rule {
    pub fn describe(&self) -> &'static str {
        match self {
            Rule::BuiltIn => "the loader's built-in minimum",
            Rule::Counter => "the TPM anti-rollback counter",
            Rule::Variable => "the floor variable",
            Rule::HighestPresent(NoAuthority::NotSetUp) => {
                "the newest config present (no anti-rollback counter or floor variable set up yet)"
            }
            Rule::HighestPresent(NoAuthority::TpmCleared) => {
                "the newest config present (WARNING: the TPM was cleared or tampered with)"
            }
            Rule::HighestPresent(NoAuthority::TpmUnreadable) => {
                "the newest config present (WARNING: the TPM anti-rollback counter could not be read)"
            }
            Rule::HighestPresent(NoAuthority::VariableBad) => {
                "the newest config present (WARNING: the floor variable is damaged or was not written by Optimal Boot)"
            }
        }
    }
}

/// The floor for this boot. `min` is the built-in minimum config SVN;
/// `highest_present` is the highest SVN among the bootable configs on the
/// ESP (a config counts only if its kernel and modules are present and
/// match its hashes; `None` if there is none).
pub fn floor(min: u64, authority: Authority, highest_present: Option<u64>) -> Floor {
    let (term, rule) = match authority {
        Authority::TpmCounter { counter, base } if counter >= base => {
            (counter - base, Rule::Counter)
        }
        Authority::TpmCounter { .. } => (
            highest_present.unwrap_or(0),
            Rule::HighestPresent(NoAuthority::TpmCleared),
        ),
        Authority::Variable(v) => (v, Rule::Variable),
        Authority::None(why) => (highest_present.unwrap_or(0), Rule::HighestPresent(why)),
    };
    if term > min {
        Floor { value: term, rule }
    } else {
        Floor {
            value: min,
            rule: Rule::BuiltIn,
        }
    }
}

/// Whether configs on the ESP set the floor (`Rule::HighestPresent`): the
/// loader then has to look at every one that can boot, not only its choice.
pub fn counts_configs(authority: Authority) -> bool {
    match authority {
        Authority::TpmCounter { counter, base } => counter < base,
        Authority::Variable(_) => false,
        Authority::None(_) => true,
    }
}

/// The floor a counter or variable holds, without the built-in minimum or
/// the configs on the ESP; 0 with neither.
pub fn stored(authority: Authority) -> u64 {
    match authority {
        Authority::TpmCounter { counter, base } => counter.saturating_sub(base),
        Authority::Variable(v) => v,
        Authority::None(_) => 0,
    }
}

/// A config below the floor is refused before any file it names is read.
pub fn admits(floor: Floor, config_svn: u64) -> bool {
    config_svn >= floor.value
}

/// The first PCR 8 event: the loader's own SVN and the ID of the key that
/// signed the config (SHA-256 of the Ed25519 public key, 64 hex digits).
/// The event data is this text, so a host replay can rebuild it.
pub fn event_text(loader_svn: u64, key_id: &[u8; 32], out: &mut [u8; 128]) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut n = 0;
    let mut put = |b: &[u8]| {
        out[n..n + b.len()].copy_from_slice(b);
        n += b.len();
    };
    put(b"optimal-boot svn loader=");
    let mut digits = [0u8; 20];
    let mut i = digits.len();
    let mut v = loader_svn;
    loop {
        i -= 1;
        digits[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    put(&digits[i..]);
    put(b" config-key=");
    for b in key_id {
        put(&[HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
    }
    n
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::fuzzkit;
    use std::format;

    use Authority as A;
    use NoAuthority as N;

    fn f(value: u64, rule: Rule) -> Floor {
        Floor { value, rule }
    }

    #[test]
    fn floor_hand_worked() {
        let tpm = |counter, base| A::TpmCounter { counter, base };
        // The counter decides; ESP configs never raise it.
        assert_eq!(
            floor(3, tpm(1_000_010, 1_000_000), Some(99)),
            f(10, Rule::Counter)
        );
        // Counter at or below the minimum: the minimum.
        assert_eq!(
            floor(10, tpm(1_000_010, 1_000_000), Some(99)),
            f(10, Rule::BuiltIn)
        );
        assert_eq!(
            floor(11, tpm(1_000_010, 1_000_000), None),
            f(11, Rule::BuiltIn)
        );
        // Counter below its base: tampering, fall back to the ESP.
        assert_eq!(
            floor(3, tpm(5, 6), Some(8)),
            f(8, Rule::HighestPresent(N::TpmCleared))
        );
        assert_eq!(floor(3, tpm(5, 6), Some(2)), f(3, Rule::BuiltIn));
        assert_eq!(floor(3, tpm(5, 6), None), f(3, Rule::BuiltIn));
        // A counter freshly defined at its base: floor 0, so the minimum.
        assert_eq!(floor(0, tpm(7, 7), Some(4)), f(0, Rule::BuiltIn));
        // B2 variable.
        assert_eq!(floor(3, A::Variable(9), Some(20)), f(9, Rule::Variable));
        assert_eq!(floor(3, A::Variable(2), Some(20)), f(3, Rule::BuiltIn));
        // No authority: the highest SVN present, never below the minimum.
        for why in [N::NotSetUp, N::TpmCleared, N::TpmUnreadable, N::VariableBad] {
            assert_eq!(
                floor(3, A::None(why), Some(8)),
                f(8, Rule::HighestPresent(why))
            );
            assert_eq!(floor(3, A::None(why), Some(3)), f(3, Rule::BuiltIn));
            assert_eq!(floor(3, A::None(why), Some(1)), f(3, Rule::BuiltIn));
            assert_eq!(floor(3, A::None(why), None), f(3, Rule::BuiltIn));
        }
        // Extremes.
        assert_eq!(floor(0, tpm(u64::MAX, 0), None), f(u64::MAX, Rule::Counter));
        assert_eq!(
            floor(u64::MAX, tpm(u64::MAX, 0), None),
            f(u64::MAX, Rule::BuiltIn)
        );
        assert_eq!(floor(0, tpm(0, u64::MAX), Some(1)).value, 1);
    }

    #[test]
    fn admits_hand_worked() {
        let fl = f(5, Rule::Counter);
        assert!(!admits(fl, 0));
        assert!(!admits(fl, 4));
        assert!(admits(fl, 5));
        assert!(admits(fl, 6));
        assert!(admits(fl, u64::MAX));
        assert!(admits(f(0, Rule::BuiltIn), 0));
    }

    #[test]
    fn event_text_hand_worked() {
        let mut out = [0u8; 128];
        let mut id = [0u8; 32];
        id[0] = 0xab;
        id[31] = 0x01;
        let n = event_text(7, &id, &mut out);
        assert_eq!(
            core::str::from_utf8(&out[..n]).unwrap(),
            format!(
                "optimal-boot svn loader=7 config-key=ab{}01",
                "00".repeat(30)
            )
        );
        let n = event_text(0, &[0xff; 32], &mut out);
        assert_eq!(&out[24..n - 76], b"0");
        let n = event_text(u64::MAX, &[0; 32], &mut out);
        assert_eq!(
            core::str::from_utf8(&out[..n]).unwrap(),
            format!(
                "optimal-boot svn loader={} config-key={}",
                u64::MAX,
                "0".repeat(64)
            )
        );
    }

    /// The rules written the obvious way, checked against the code.
    fn model(min: u64, a: Authority, hp: Option<u64>) -> u64 {
        let term = match a {
            A::TpmCounter { counter, base } => {
                if counter >= base {
                    counter - base
                } else {
                    hp.unwrap_or(0)
                }
            }
            A::Variable(v) => v,
            A::None(_) => hp.unwrap_or(0),
        };
        term.max(min)
    }

    #[test]
    fn fuzz_floor_matches_model() {
        fuzzkit::run("svn-floor", 0x5f17, |rng| {
            // Small values collide often; large ones probe the edges.
            let mut v = || match rng.below(4) {
                0 => u64::MAX - rng.below(3),
                1 => rng.next(),
                _ => rng.below(12),
            };
            let min = v();
            let (c, b, var, hpv) = (v(), v(), v(), v());
            let hp = (hpv % 5 != 0).then_some(hpv);
            let a = match rng.below(6) {
                0 => A::TpmCounter {
                    counter: c,
                    base: b,
                },
                1 => A::TpmCounter {
                    counter: b.max(c),
                    base: b.min(c),
                },
                2 => A::Variable(var),
                3 => A::None(N::TpmCleared),
                4 => A::None(N::TpmUnreadable),
                _ => A::None(N::NotSetUp),
            };
            let got = floor(min, a, hp);
            assert_eq!(got.value, model(min, a, hp), "{min} {a:?} {hp:?}");
            // Never below the built-in minimum.
            assert!(got.value >= min);
            // The rule names the term that won.
            if got.rule == Rule::BuiltIn {
                assert_eq!(got.value, min);
            } else {
                assert!(got.value > min);
            }
            // Without an authority the floor never shuts out every config
            // present unless the built-in minimum does.
            if (matches!(a, A::None(_)) || matches!(got.rule, Rule::HighestPresent(_)))
                && let Some(h) = hp
            {
                assert!(admits(got, h) || min > h);
            }
            // An authority ignores what is on the ESP.
            if let A::TpmCounter { counter, base } = a
                && counter >= base
            {
                assert_eq!(floor(min, a, Some(u64::MAX)), got);
                assert_eq!(floor(min, a, None), got);
            }
        });
    }
}

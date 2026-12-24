use std::collections::HashMap;

use proptest::prelude::*;

use crate::storm::*;

const MS: u64 = 1_000_000;
const SECOND: u64 = 1000 * MS;

#[test]
fn one_source_past_its_limit() {
    let mut m = Meter::default();
    // 100 in one second is not a storm, however often.
    for second in 0..5 {
        for n in 0..100 {
            assert!(!m.fault(second * SECOND + n, 0x108));
        }
    }
    // The 101st in the sixth is.
    for n in 0..100 {
        assert!(!m.fault(5 * SECOND + n * MS, 0x108));
        assert!(!m.fault(5 * SECOND + n * MS, 0x200));
    }
    assert_eq!(m.quiet().count(), 0);
    let now = 6 * SECOND - 1;
    assert!(m.fault(now, 0x108));
    let quiet = Quiet {
        source: 0x108,
        since: now,
        faults: 601,
    };
    assert!(m.quiet().eq([&quiet]));
    // Said once, also if some recorded before it was quiet still come.
    for n in 0..1000 {
        assert!(!m.fault(6 * SECOND + n, 0x108));
    }
    assert!(m.quiet().eq([&quiet]));
    assert!(!m.fault(6 * SECOND, 0x200));
}

#[test]
fn a_flooded_unit_until_a_calm_second() {
    let mut m = Meter::default();
    assert!(!m.flooded(0));
    for n in 0..1000 {
        m.fault(n, n as u16);
        assert!(!m.flooded(n));
    }
    // One lost makes 1,001.
    m.lost(1000);
    assert!(m.flooded(1000));
    // The second it began in ends flooded; the next one is watched whole.
    assert!(m.flooded(SECOND));
    assert!(m.flooded(2 * SECOND - 1));
    for _ in 0..1000 {
        m.lost(2 * SECOND - 1);
    }
    assert!(!m.flooded(2 * SECOND));
    // Not in the middle of a second that is still too much.
    for _ in 0..1001 {
        m.lost(3 * SECOND);
    }
    assert!(m.flooded(4 * SECOND));
    for _ in 0..1001 {
        m.lost(4 * SECOND + 1);
    }
    assert!(m.flooded(5 * SECOND));
    assert!(!m.flooded(6 * SECOND));
}

#[test]
fn made_up_ids_cost_a_fixed_amount() {
    let mut m = Meter::default();
    // Every ID, over and over in one second: none is named, all counted.
    for round in 0..200u64 {
        for id in 0x400..0x2000u16 {
            let quiet = m.fault(round * MS, id);
            // The first 1,024 have a place.
            assert_eq!(quiet, round == 100 && id < 0x800, "{round} {id:#x}");
        }
    }
    assert_eq!(m.quiet().count(), 1024);
    assert!(m.flooded(200 * MS));
    // Those that went still make room for a new one.
    let mut m = Meter::default();
    for id in 0..1024 {
        m.fault(0, id);
    }
    for _ in 0..200 {
        assert!(!m.fault(SECOND - 1, 5000));
    }
    let named: Vec<bool> = (0..101).map(|_| m.fault(SECOND, 5000)).collect();
    assert_eq!(named.iter().position(|q| *q), Some(100));
}

proptest! {
    // Against a count by hand of each ID's seconds.
    #[test]
    fn sources_match_a_plain_count(steps in prop::collection::vec((0u64..20, 0u16..4), 0..3000)) {
        let mut m = Meter::default();
        let mut starts: HashMap<u16, (u64, u32)> = HashMap::new();
        let mut quiet = Vec::new();
        let mut now = 0;
        for (gap, id) in steps {
            now += gap * MS;
            let told = m.fault(now, id);
            if quiet.contains(&id) {
                prop_assert!(!told);
                continue;
            }
            let (start, n) = starts.entry(id).or_insert((now, 0));
            if now - *start >= SECOND {
                (*start, *n) = (now, 0);
            }
            *n += 1;
            prop_assert_eq!(told, *n > 100);
            if told {
                quiet.push(id);
                quiet.sort_unstable();
            }
        }
        prop_assert_eq!(m.quiet().map(|q| q.source).collect::<Vec<_>>(), quiet);
    }
}

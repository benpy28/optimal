//! Device table entries changed under a unit that reads them.

use crate::amdvi::live::{Half, InUse, replace};

#[derive(Debug, PartialEq)]
enum Step {
    Put(u64, Half, [u64; 2]),
    Forget(Vec<u64>),
}
use Step::*;

/// Notes what is done, and fails at the `fail`th [`InUse::forget`].
struct Noted(Vec<Step>, usize);

impl InUse for Noted {
    type Error = ();
    fn put(&mut self, id: u64, half: Half, value: [u64; 2]) {
        self.0.push(Put(id, half, value));
    }
    fn forget(&mut self, ids: &[u64]) -> Result<(), ()> {
        self.0.push(Forget(ids.to_vec()));
        self.1 = self.1.checked_sub(1).ok_or(())?;
        Ok(())
    }
}

/// The order design/drivers.md gives, "Multi-word entries".
#[test]
fn an_entry_blocks_before_it_changes() {
    let new = |id| [[id, 1], [id, 2]];
    let blocked = [[3, 0], [1, 0]];
    let steps = [
        Put(7, Half::Dma, [3, 0]),
        Put(7, Half::Interrupts, [1, 0]),
        Put(9, Half::Dma, [3, 0]),
        Put(9, Half::Interrupts, [1, 0]),
        Forget(vec![7, 9]),
        Put(7, Half::Interrupts, [7, 2]),
        Put(9, Half::Interrupts, [9, 2]),
        Forget(vec![7, 9]),
        Put(7, Half::Dma, [7, 1]),
        Put(9, Half::Dma, [9, 1]),
        Forget(vec![7, 9]),
    ];
    let mut unit = Noted(vec![], 3);
    assert_eq!(replace(&mut unit, &[7, 9], blocked, new), Ok(()));
    assert_eq!(unit.0, steps);
    // A unit that doesn't answer is given nothing more.
    for (answers, done) in [(0, 5), (1, 8), (2, 11)] {
        let mut unit = Noted(vec![], answers);
        assert_eq!(replace(&mut unit, &[7, 9], blocked, new), Err(()));
        assert_eq!(unit.0, steps[..done]);
    }
}

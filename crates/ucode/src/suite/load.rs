use std::vec::Vec;

use super::make::intel;
use crate::cpu::Cpu;
use crate::load::*;

const CPU: Cpu = Cpu::Intel {
    signature: 0x0003_06C3,
    platform: 2,
};

/// A processor that does as told: what each load answers and what it then
/// reports.
struct Model {
    revisions: Vec<Option<u32>>,
    answer: Result<(), LoadError>,
    loads: Vec<Vec<u8>>,
}

impl Processor for Model {
    fn revision(&mut self) -> Option<u32> {
        self.revisions.remove(0)
    }
    fn load(&mut self, data: &[u8]) -> Result<(), LoadError> {
        self.loads.push(data.to_vec());
        self.answer
    }
}

fn run(
    revisions: &[Option<u32>],
    answer: Result<(), LoadError>,
) -> (Option<Report<'static>>, usize) {
    let blob: &'static [u8] = intel(0x28, 0x0003_06C3, 2, 976, &[]).leak();
    let mut m = Model {
        revisions: revisions.to_vec(),
        answer,
        loads: Vec::new(),
    };
    let r = update(CPU, blob, &mut m);
    assert!(m.revisions.is_empty(), "every scripted revision was read");
    assert!(m.loads.iter().all(|d| d == &blob[48..1024]));
    (r, m.loads.len())
}

#[test]
fn outcomes() {
    use Action::*;
    let fault = Err(LoadError::Fault);
    let nomem = Err(LoadError::NoMemory);
    for (revisions, answer, after, action, loads) in [
        (&[Some(7), Some(0x28)][..], Ok(()), Some(0x28), Updated, 1),
        (&[Some(7), Some(7)], Ok(()), Some(7), NotTaken, 1),
        (&[Some(7), None], Ok(()), None, NotTaken, 1),
        (
            &[Some(7), Some(7)],
            fault,
            Some(7),
            Failed(LoadError::Fault),
            1,
        ),
        (
            &[Some(7), Some(7)],
            nomem,
            Some(7),
            Failed(LoadError::NoMemory),
            1,
        ),
        // It faulted and yet runs the update: what it reports wins.
        (&[Some(7), Some(0x28)], fault, Some(0x28), Updated, 1),
        (&[Some(0x28)], Ok(()), Some(0x28), Nothing, 0),
        (&[Some(0x29)], Ok(()), Some(0x29), Nothing, 0),
    ] {
        let (r, n) = run(revisions, answer);
        let r = r.unwrap();
        assert_eq!((r.before, r.after), (revisions[0].unwrap(), after));
        assert_eq!((r.action, n), (action, loads), "{revisions:?} {answer:?}");
    }
}

#[test]
fn a_cpu_that_hides_its_revision_is_left_alone() {
    let (r, n) = run(&[None], Ok(()));
    assert_eq!((r, n), (None, 0));
}

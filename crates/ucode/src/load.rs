//! Loading an update and checking that the CPU took it.

use crate::cpu::Cpu;
use crate::select::{Selection, select};

/// The processor being updated.
pub trait Processor {
    /// The microcode revision it runs, or None if it will not say.
    fn revision(&mut self) -> Option<u32>;
    /// Give it the update data. `Ok` only means that the attempt was made:
    /// a CPU that rejects an update may do so silently.
    fn load(&mut self, data: &[u8]) -> Result<(), LoadError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The CPU faulted on it.
    Fault,
    /// No memory for an aligned copy.
    NoMemory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// There was nothing newer to load.
    Nothing,
    /// The CPU now runs the chosen update.
    Updated,
    /// The load did not fault, but the CPU does not report the chosen
    /// revision.
    NotTaken,
    Failed(LoadError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report<'a> {
    pub before: u32,
    /// The revision read back after a load (`before` when none was tried).
    pub after: Option<u32>,
    pub selection: Selection<'a>,
    pub action: Action,
}

/// Bring `p`, which is a `cpu`, to the newest update in `blob` that it
/// accepts. None, with nothing loaded, if it will not say what it runs.
pub fn update<'a>(cpu: Cpu, blob: &'a [u8], p: &mut impl Processor) -> Option<Report<'a>> {
    let before = p.revision()?;
    let selection = select(blob, cpu, before);
    let Some(best) = selection.best else {
        return Some(Report {
            before,
            after: Some(before),
            selection,
            action: Action::Nothing,
        });
    };
    let loaded = p.load(best.data);
    // Read back even after a fault: what the CPU says it runs is the truth.
    let after = p.revision();
    let action = match loaded {
        _ if after == Some(best.revision) => Action::Updated,
        Ok(()) => Action::NotTaken,
        Err(e) => Action::Failed(e),
    };
    Some(Report {
        before,
        after,
        selection,
        action,
    })
}

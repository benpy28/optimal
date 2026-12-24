//! Choosing the update for one processor.

use crate::blob::{Item, Unreadable, walk};
use crate::cpu::Cpu;
use crate::intel::Match;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub revision: u32,
    /// The bytes the CPU is given the address of.
    pub data: &'a [u8],
}

/// An update held back because the CPU runs less than it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Blocked {
    pub revision: u32,
    pub base: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection<'a> {
    /// The newest update that is for this processor, newer than what it
    /// runs, undamaged, and that it will accept.
    pub best: Option<Candidate<'a>>,
    /// The newest one that needs a later base than the CPU runs, when it
    /// is newer than `best`.
    pub blocked: Option<Blocked>,
    /// Updates in the blob, for any processor.
    pub updates: u32,
    /// Undamaged ones for this processor, of any revision.
    pub matching: u32,
    /// Ones for this processor that cannot be used.
    pub damaged: u32,
    pub unreadable: Option<Unreadable>,
}

pub fn select(blob: &[u8], cpu: Cpu, running: u32) -> Selection<'_> {
    let mut s = Selection::default();
    for item in walk(blob) {
        let item = match item {
            Ok(i) => i,
            Err(e) => {
                s.unreadable = Some(e);
                break;
            }
        };
        s.updates += 1;
        let (verdict, revision, data, base) = match (item, cpu) {
            (
                Item::Intel(u),
                Cpu::Intel {
                    signature,
                    platform,
                },
            ) => (u.matches(signature, platform), u.revision(), u.data(), 0),
            (Item::Amd(p), Cpu::Amd { signature }) => (
                p.matches(signature),
                p.revision(),
                p.data(),
                p.base(signature),
            ),
            _ => continue,
        };
        match verdict {
            Match::No => continue,
            Match::Damaged => {
                s.damaged += 1;
                continue;
            }
            Match::Yes => s.matching += 1,
        }
        if !cpu.newer(revision, running) {
            continue;
        }
        if base > running {
            if s.blocked.is_none_or(|b| cpu.newer(revision, b.revision)) {
                s.blocked = Some(Blocked { revision, base });
            }
        } else if s.best.is_none_or(|b| cpu.newer(revision, b.revision)) {
            s.best = Some(Candidate { revision, data });
        }
    }
    if let (Some(held), Some(best)) = (s.blocked, s.best)
        && !cpu.newer(held.revision, best.revision)
    {
        s.blocked = None;
    }
    s
}

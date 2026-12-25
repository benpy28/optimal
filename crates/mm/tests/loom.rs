//! The page tables changed while the CPU walks them: the walker is a thread that sets accessed and dirty bits as the Intel SDM
//! (Vol. 3A, "Accessed and Dirty Flags") says the processor does. proofs.toml
//! lists the models; scripts/loom-tests.py runs them.
#![cfg(loom)]

use std::collections::BTreeSet;

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU64, Ordering};
use optimal_mm::paging::{ADDR_MASK, AddressSpace, Flags, PageSize, TableMemory};

const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const ACCESSED: u64 = 1 << 5;
const DIRTY: u64 = 1 << 6;

/// Every index these models use is 0 or 1; the direct map's top-level index,
/// 256, is folded onto 0.
type Tables = [[AtomicU64; 2]; 4];

/// Table `n` is at physical address (n + 1) * 4096.
#[derive(Clone)]
struct Memory {
    tables: Arc<Tables>,
    used: usize,
}

impl Memory {
    fn new() -> Memory {
        Memory {
            tables: Arc::new(core::array::from_fn(|_| {
                core::array::from_fn(|_| AtomicU64::new(0))
            })),
            used: 0,
        }
    }

    fn entry(&self, table: u64, index: usize) -> &AtomicU64 {
        &self.tables[(table / 4096 - 1) as usize][index % 256]
    }
}

impl TableMemory for Memory {
    fn read(&self, table: u64, index: usize) -> u64 {
        self.entry(table, index).load(Ordering::Relaxed)
    }
    fn write(&mut self, table: u64, index: usize, value: u64) {
        let entry = self.entry(table, index);
        assert_eq!(entry.load(Ordering::Relaxed) & PRESENT, 0, "in use");
        // x86 stores are releases.
        entry.store(value, Ordering::Release);
    }
    fn swap(&mut self, table: u64, index: usize, value: u64) -> u64 {
        self.entry(table, index).swap(value, Ordering::AcqRel)
    }
    fn alloc_table(&mut self) -> Option<u64> {
        self.used += 1;
        Some(self.used as u64 * 4096)
    }
}

/// How far the processor got with one access, and through which leaf entry.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    Fault,
    Done { leaf: u64 },
}

/// One access by the processor: every entry it uses gets its accessed bit
/// and, for a write, the leaf its dirty bit, each by an atomic update of the
/// entry it read; it reads an entry again if that changed under it.
fn walk(m: &Memory, root: u64, virt: u64, write: bool) -> Access {
    let mut table = root;
    let mut level = 4;
    loop {
        let entry = m.entry(table, (virt >> (12 + 9 * (level - 1))) as usize & 511);
        let used = loop {
            // A read, but one that loom takes for a write: after a plain load
            // it would not try this thread's update before the other
            // thread's earlier loads (proofs.toml, "What loom leaves out").
            let old = entry.fetch_or(0, Ordering::AcqRel);
            if old & PRESENT == 0 || (write && old & WRITABLE == 0) {
                return Access::Fault;
            }
            let dirty = if write && level == 1 { DIRTY } else { 0 };
            let new = old | ACCESSED | dirty;
            if entry
                .compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break new;
            }
        };
        if level == 1 {
            return Access::Done { leaf: used };
        }
        table = used & ADDR_MASK;
        level -= 1;
    }
}

static REACHED: std::sync::Mutex<BTreeSet<&str>> = std::sync::Mutex::new(BTreeSet::new());

fn reached(state: &'static str) {
    REACHED.lock().unwrap().insert(state);
}

/// The interleavings of `model`, which have to reach all of `states` and no
/// others. scripts/loom-tests.py runs one model at a time.
fn explore(states: &[&str], model: impl Fn() + Sync + Send + 'static) {
    REACHED.lock().unwrap().clear();
    loom::model(model);
    let reached = REACHED.lock().unwrap().clone();
    assert_eq!(reached, states.iter().copied().collect(), "states reached");
    for state in states {
        println!("reached: {state}");
    }
}

const K: u64 = 0xffff_8000_0000_0000;
const FRAME: u64 = 0x1234_5000;

fn mapped() -> (Memory, AddressSpace) {
    let mut m = Memory::new();
    let a = AddressSpace::new(&mut m).unwrap();
    a.map(&mut m, K, FRAME, PageSize::Size4K, Flags::READ_WRITE)
        .unwrap();
    (m, a)
}

/// A write that got through before the page was unmapped is reported, and
/// one that was not is not.
#[test]
fn unmap_loses_no_dirty_bit() {
    explore(
        &["the walker changed an A/D bit", "it found the page gone"],
        || {
            let (mut m, a) = mapped();
            let cpu = {
                let m = m.clone();
                loom::thread::spawn(move || walk(&m, a.root, K, true))
            };
            let old = a.unmap(&mut m, K, PageSize::Size4K).unwrap();
            let access = cpu.join().unwrap();
            assert_eq!(old.phys, FRAME);
            assert_eq!(old.used.dirty, access != Access::Fault);
            assert_eq!(old.used.accessed, access != Access::Fault);
            assert_eq!(a.translate(&m, K), None);
            assert!(walk(&m, a.root, K, false) == Access::Fault);
            reached(if old.used.dirty {
                "the walker changed an A/D bit"
            } else {
                "it found the page gone"
            });
        },
    );
}

/// The same when the page is made read-only: a write got through and is
/// reported, or it faulted. The page stays where it was.
#[test]
fn write_protecting_loses_no_dirty_bit() {
    explore(
        &[
            "the walker changed an A/D bit",
            "it found the page read-only",
        ],
        || {
            let (mut m, a) = mapped();
            let cpu = {
                let m = m.clone();
                loom::thread::spawn(move || walk(&m, a.root, K, true))
            };
            let used = a.protect(&mut m, K, PageSize::Size4K, Flags::READ).unwrap();
            let access = cpu.join().unwrap();
            assert_eq!(used.dirty, access != Access::Fault);
            let t = a.translate(&m, K).unwrap();
            assert_eq!((t.phys, t.flags), (FRAME, Flags::READ));
            reached(if used.dirty {
                "the walker changed an A/D bit"
            } else {
                "it found the page read-only"
            });
        },
    );
}

/// A page that stays writable: the write is in what protect returns or in
/// the new entry, and in one of them only.
#[test]
fn a_write_is_in_the_old_entry_or_the_new() {
    explore(&["in the old entry", "in the new entry"], || {
        let (mut m, a) = mapped();
        let cpu = {
            let m = m.clone();
            loom::thread::spawn(move || walk(&m, a.root, K, true))
        };
        let global = Flags {
            global: true,
            ..Flags::READ_WRITE
        };
        let used = a.protect(&mut m, K, PageSize::Size4K, global).unwrap();
        let access = cpu.join().unwrap();
        assert!(access != Access::Fault);
        let later = a.unmap(&mut m, K, PageSize::Size4K).unwrap();
        assert!(used.dirty != later.used.dirty, "lost or counted twice");
        reached(if used.dirty {
            "in the old entry"
        } else {
            "in the new entry"
        });
    });
}

/// Mapping a page beside one in use changes nothing about that, and a walk
/// of the new page faults or finds all of it.
#[test]
fn mapping_disturbs_no_walk() {
    explore(
        &["the new page was there", "the new page was not there yet"],
        || {
            let (mut m, a) = mapped();
            let cpu = {
                let m = m.clone();
                loom::thread::spawn(move || {
                    let beside = walk(&m, a.root, K, true);
                    (beside, walk(&m, a.root, K + 0x1000, false))
                })
            };
            a.map(&mut m, K + 0x1000, 0x5000, PageSize::Size4K, Flags::READ)
                .unwrap();
            let (beside, new) = cpu.join().unwrap();
            let Access::Done { leaf } = beside else {
                panic!("a mapped page faulted");
            };
            assert_eq!(leaf & ADDR_MASK, FRAME);
            reached(match new {
                Access::Done { leaf } => {
                    assert_eq!(leaf & ADDR_MASK, 0x5000);
                    "the new page was there"
                }
                Access::Fault => "the new page was not there yet",
            });
            let old = a.unmap(&mut m, K, PageSize::Size4K).unwrap();
            assert!(old.used.dirty);
        },
    );
}

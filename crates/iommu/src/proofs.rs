//! Kani proofs (design/verification.md, targets 10 and 3a). proofs.toml says
//! what each covers and which seeded bugs it has to find.
//!
//! The memory model: the unit reads 8 bytes at a time, at any moments, and
//! keeps what it read until it is told to forget it. Of a context or
//! interrupt entry it reads the word with the present bit first. That is an
//! assumption, the one behind the order Intel's specification asks for
//! (present bit last): a unit that read the other word first could pair one
//! from before the change with a new present bit, whatever the order. What
//! the CPU wrote it may see at once, but has to see only after the flush of
//! that cache line. New pages are zeroed and flushed before the unit is led
//! to them (kernel/src/iommu/memory.rs does that, outside these proofs).

use kani::{any, assume, cover};

use crate::amdvi::live::{Half, InUse, replace};
use crate::amdvi::{self, event::Event};
use crate::domain::{Domain, Format};
use crate::interrupt::{Deliver, Interrupt};
use crate::mem::{Memory, Refused};
use crate::ring::{Commands, Log};
use crate::vtd::build::{Tables, mode};
use crate::vtd::fault::{self, Fault};
use crate::vtd::remap::{Sender, Table, entry};
use crate::vtd::table::Mode;
use crate::vtd::{self, Caps};

const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

/// Something that reads the tables while they change.
trait Unit {
    fn look(&mut self, ram: &Words);
}
impl Unit for () {
    fn look(&mut self, _: &Words) {}
}

/// Up to N words of memory that were ever written; the others are zero.
const N: usize = 14;
struct Words {
    at: [u64; N],
    /// What the CPU reads, and what is in memory for the unit.
    cpu: [u64; N],
    ram: [u64; N],
    used: usize,
}

impl Words {
    fn read(&self, from: &[u64; N], phys: u64) -> u64 {
        let mut n = 0;
        while n < self.used {
            if self.at[n] == phys {
                return from[n];
            }
            n += 1;
        }
        0
    }
    fn unit_reads(&self, phys: u64) -> u64 {
        self.read(&self.ram, phys)
    }
}

/// Pages from `first` on, one after the other, and who is reading them.
struct Pages<U> {
    words: Words,
    first: u64,
    pages: u64,
    left: u64,
    unit: U,
}

impl<U: Unit> Pages<U> {
    fn new(left: u64, unit: U) -> Pages<U> {
        let first: u64 = any();
        assume(first & !ADDRESS == 0 && first != 0 && first < 1 << 51);
        Pages::from(first, left, unit)
    }
    fn from(first: u64, left: u64, unit: U) -> Pages<U> {
        let zero = [0; N];
        let words = Words {
            at: zero,
            cpu: zero,
            ram: zero,
            used: 0,
        };
        Pages {
            words,
            first,
            pages: 0,
            left,
            unit,
        }
    }
    fn ours(&self, phys: u64) -> bool {
        phys % 8 == 0 && phys >= self.first && phys < self.first + 4096 * self.pages
    }
}

impl<U: Unit> Memory for Pages<U> {
    fn page(&mut self) -> Option<u64> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        self.pages += 1;
        Some(self.first + 4096 * (self.pages - 1))
    }
    fn large_page(&mut self) -> Option<u64> {
        None
    }
    fn read(&self, phys: u64) -> u64 {
        assert!(self.ours(phys), "a read outside the tables");
        self.words.read(&self.words.cpu, phys)
    }
    fn store(&mut self, phys: u64, value: u64) {
        assert!(self.ours(phys), "a write outside the tables");
        let w = &mut self.words;
        let mut n = 0;
        while n < w.used && w.at[n] != phys {
            n += 1;
        }
        if n == w.used {
            assert!(n < N, "the model has too few words");
            w.at[n] = phys;
            w.used += 1;
        }
        w.cpu[n] = value;
        // The cache may write the line back by itself.
        if any() {
            w.ram[n] = value;
        }
        self.unit.look(&self.words);
    }
    fn flush(&mut self, phys: u64) {
        let w = &mut self.words;
        let mut n = 0;
        while n < w.used {
            if w.at[n] / 64 == phys / 64 {
                w.ram[n] = w.cpu[n];
            }
            n += 1;
        }
        self.unit.look(&self.words);
    }
}

/// A word the unit may read now or later, and then keeps.
fn load(kept: &mut Option<u64>, ram: &Words, phys: u64) {
    if kept.is_none() && any() {
        *kept = Some(ram.unit_reads(phys));
    }
}

/// An Intel unit looking a source up.
#[derive(Default)]
struct Intel {
    on: bool,
    scalable: bool,
    /// Where the root entry's half for the source is, and the offset of the
    /// source's context entry in the table it leads to.
    root: u64,
    offset: u64,
    /// What it has read: the root entry, two words of the context entry,
    /// the directory's entry and two words of the PASID entry.
    kept: [Option<u64>; 6],
    /// The words it may act on: those of the domain.
    allowed: Option<[u64; 2]>,
}

impl Intel {
    fn at(tables: &Tables, source: u16) -> Intel {
        let bus = tables.root_register().unwrap() & ADDRESS;
        let bus = bus + 16 * u64::from(source >> 8);
        let devfn = u64::from(source & 0xFF);
        let scalable = tables.mode() == Mode::Scalable;
        Intel {
            on: true,
            scalable,
            root: if scalable && devfn >= 128 {
                bus + 8
            } else {
                bus
            },
            offset: if scalable {
                32 * (devfn % 128)
            } else {
                16 * devfn
            },
            ..Intel::default()
        }
    }
    /// The words it would act on, if it has all it needs for that.
    fn acts_on(&self) -> Option<[u64; 2]> {
        let words = if self.scalable { [4, 5] } else { [1, 2] };
        match (self.kept[words[0]], self.kept[words[1]]) {
            (Some(low), Some(high)) if low & 1 != 0 => Some([low, high]),
            _ => None,
        }
    }
    fn forget(&mut self) {
        self.kept = [None; 6];
    }
}

/// The table a word it has read leads to.
fn leads_to(word: Option<u64>) -> Option<u64> {
    word.filter(|w| w & 1 != 0).map(|w| w & ADDRESS)
}

impl Unit for Intel {
    fn look(&mut self, ram: &Words) {
        if !self.on {
            return;
        }
        let kept = &mut self.kept;
        load(&mut kept[0], ram, self.root);
        if let Some(table) = leads_to(kept[0]) {
            load(&mut kept[1], ram, table + self.offset);
            if kept[1].is_some() {
                load(&mut kept[2], ram, table + self.offset + 8);
            }
        }
        if self.scalable {
            if let Some(directory) = leads_to(kept[1]) {
                load(&mut kept[3], ram, directory);
            }
            if let Some(entry) = leads_to(kept[3]) {
                load(&mut kept[5], ram, entry + 8);
                load(&mut kept[4], ram, entry);
            }
        }
        if let Some(words) = self.acts_on() {
            assert!(
                Some(words) == self.allowed,
                "the unit acts on an entry that is neither the old nor the new"
            );
        }
    }
}

/// What the unit may find in the entry of a source in `d`, by the
/// specification: present, the tables, their depth and the domain's ID;
/// second-stage translation in a PASID entry.
fn words_of(d: &Domain, mode: Mode) -> [u64; 2] {
    let width = u64::from(d.levels()) - 2;
    match mode {
        Mode::Legacy => [d.top() | 1, width | u64::from(d.id) << 8],
        Mode::Scalable => [d.top() | width << 2 | 2 << 6 | 1, u64::from(d.id)],
    }
}

/// A source goes into a domain, out of it, and into another one, under a
/// unit that is on.
fn source_moves(scalable: bool) {
    let caps = Caps::decode(any(), any());
    assume(caps.levels3 || caps.levels4 || caps.levels5);
    assume(
        mode(&caps)
            == if scalable {
                Mode::Scalable
            } else {
                Mode::Legacy
            },
    );
    let mut mem = Pages::new(u64::MAX, Intel::default());
    let mut tables = Tables::new(&mut mem, &caps, mode(&caps)).unwrap();
    let source: u16 = any();
    let mut first = tables.domain(&mut mem).unwrap();
    let mut second = tables.domain(&mut mem).unwrap();
    assert!(first.id != second.id && first.id != 0);

    mem.unit = Intel::at(&tables, source);
    mem.unit.allowed = Some(words_of(&first, tables.mode()));
    tables.attach(&mut mem, source, &mut first).unwrap();
    cover!(
        mem.unit.acts_on().is_some(),
        "the unit uses the first domain"
    );
    mem.unit.forget();
    mem.unit.look(&mem.words);

    // Out: until it is told to forget, it may use the old entry, whole.
    if any() {
        tables.detach(&mut mem, source).unwrap();
    } else {
        tables.silence(&mut mem, source).unwrap();
    }
    cover!(
        mem.unit.acts_on().is_some(),
        "the unit still uses the first"
    );
    mem.unit.forget();
    mem.unit.allowed = None;
    mem.unit.look(&mem.words);

    mem.unit.allowed = Some(words_of(&second, tables.mode()));
    tables.attach(&mut mem, source, &mut second).unwrap();
    cover!(
        mem.unit.acts_on().is_some(),
        "the unit uses the second domain"
    );
}

#[kani::proof]
#[kani::unwind(33)]
fn a_source_moves_legacy() {
    source_moves(false);
}

#[kani::proof]
#[kani::unwind(33)]
fn a_source_moves_scalable() {
    source_moves(true);
}

/// Every other source stays blocked: its context entry is not present.
#[kani::proof]
#[kani::unwind(33)]
fn other_sources_stay_blocked() {
    let caps = Caps::decode(any(), any());
    assume(caps.levels3 || caps.levels4 || caps.levels5);
    let mut mem = Pages::new(any(), ());
    let Some(mut tables) = Tables::new(&mut mem, &caps, mode(&caps)) else {
        return;
    };
    let (source, other): (u16, u16) = (any(), any());
    assume(source != other);
    let Ok(mut domain) = tables.domain(&mut mem) else {
        return;
    };
    let done = tables.attach(&mut mem, source, &mut domain);
    let present = |source| {
        let unit = Intel::at(&tables, source);
        let table = leads_to(Some(mem.words.unit_reads(unit.root)));
        table.is_some_and(|t| mem.words.unit_reads(t + unit.offset) & 1 != 0)
    };
    assert!(!present(other));
    // Out of memory leaves the source itself blocked too.
    assert!(present(source) == done.is_ok());
    cover!(done.is_ok(), "there was enough memory");
    cover!(done == Err(Refused::Memory), "there was not");
}

/// One device table entry, and an AMD unit that reads its halves, each
/// whole, at any two moments.
struct Amd {
    entry: [[u64; 2]; 2],
    kept: [Option<[u64; 2]>; 2],
    old: [[u64; 2]; 2],
    new: [[u64; 2]; 2],
    blocked: [u64; 2],
    may_fail: bool,
}

impl Amd {
    fn look(&mut self) {
        let mut half = 0;
        while half < 2 {
            if self.kept[half].is_none() && any() {
                self.kept[half] = Some(self.entry[half]);
            }
            half += 1;
        }
        let Some(dma) = self.kept[0] else { return };
        let known = [self.old[0], self.blocked, self.new[0]];
        assert!(dma == known[0] || dma == known[1] || dma == known[2]);
        // V and TV: without them DMA passes untranslated.
        assert!(dma == self.old[0] || dma[0] & 0b11 == 0b11, "DMA passes");
        if let Some(interrupts) = self.kept[1] {
            if self.old[1] != self.new[1] {
                let new = dma != self.old[0] && dma != self.blocked;
                assert!(!(new && interrupts == self.old[1]), "a mix");
            }
            if self.old[0] != self.new[0] && self.old[0] != self.blocked {
                let new =
                    interrupts != self.old[1] && interrupts != amdvi::table::INTERRUPTS_BLOCKED;
                assert!(!(dma == self.old[0] && new), "a mix");
            }
        }
    }
}

impl InUse for Amd {
    type Error = ();
    fn put(&mut self, id: u64, half: Half, value: [u64; 2]) {
        if id == 0 {
            self.look();
            self.entry[half as usize] = value;
            self.look();
        }
    }
    fn forget(&mut self, ids: &[u64]) -> Result<(), ()> {
        self.look();
        if self.may_fail && any() {
            return Err(());
        }
        if ids[0] == 0 || ids[1] == 0 {
            self.kept = [None; 2];
        }
        self.look();
        Ok(())
    }
}

/// An entry is changed, whatever it held, from anything to anything that is
/// valid, along with one other entry.
#[kani::proof]
#[kani::unwind(33)]
fn a_device_table_entry_changes() {
    let old: [[u64; 2]; 2] = any();
    let new: [[u64; 2]; 2] = any();
    assume(new[0][0] & 0b11 == 0b11);
    let empty: u64 = any();
    let Some(blocked) = amdvi::table::blocked(empty) else {
        return;
    };
    let mut unit = Amd {
        entry: old,
        kept: [None; 2],
        old,
        new,
        blocked,
        may_fail: any(),
    };
    let ids: [u64; 2] = if any() { [0, 1] } else { [1, 0] };
    let interrupts = amdvi::table::INTERRUPTS_BLOCKED;
    let done = replace(&mut unit, &ids, [blocked, interrupts], |_| new);
    if done.is_ok() {
        assert!(unit.entry == new);
        cover!(
            unit.kept == [Some(new[0]), Some(new[1])],
            "it uses the new one"
        );
    } else {
        // A unit that stopped answering is left with an entry that blocks,
        // or with the whole new one.
        assert!(unit.entry[0] == blocked || unit.entry == new);
        cover!(unit.entry[0] == blocked, "it stays blocked");
    }
}

/// Where the tables of a domain send a request, read the way either
/// specification describes: the page, and may it be written.
fn walk(mem: &Pages<()>, d: &Domain, format: Format, at: u64) -> Option<(u64, bool)> {
    if at >= 1 << (12 + 9 * u32::from(d.levels())) {
        return None;
    }
    let (mut table, mut write) = (d.top(), true);
    let mut level = d.levels();
    while level > 0 {
        level -= 1;
        let e = mem
            .words
            .unit_reads(table + 8 * (at >> (12 + 9 * u32::from(level)) & 0x1FF));
        let (read, w, next) = match format {
            // Bit 7 would make it a large page.
            Format::Vtd => (e & 1 != 0, e & 2 != 0, e >> 7 & 1 == 0),
            Format::AmdVi => (
                e & 1 != 0 && e >> 61 & 1 != 0,
                e >> 62 & 1 != 0,
                (e >> 9 & 7) == u64::from(level),
            ),
        };
        if !read {
            return None;
        }
        assert!(next, "an entry of another level");
        write &= w;
        table = e & ADDRESS;
    }
    Some((table, write))
}

/// Two pages are mapped and one is taken away: a device reaches exactly
/// what is mapped, at any address. The tables are at fixed addresses here,
/// and there is memory for them.
fn a_domain_maps(format: Format, levels: u8) {
    let mut mem = Pages::from(0x7_0000_0000, u64::MAX, ());
    let bits: u32 = any();
    assume(bits >= 12 && bits <= 12 + 9 * u32::from(levels) && bits <= 52);
    let end = 1 << bits;
    let d = Domain::new(&mut mem, any(), format, levels, end).unwrap();
    let x: u64 = any();

    let (a, a_phys, a_write): (u64, u64, bool) = any();
    let a_done = d.map(&mut mem, a, a_phys, a_write);
    if a_done.is_err() {
        // Refused, and nothing was changed.
        assert!(a % 4096 != 0 || a >= end || a_phys & !ADDRESS != 0);
        assert!(mem.words.used == 0);
        return;
    }
    assert!(a % 4096 == 0 && a < end && a_phys & !ADDRESS == 0);
    let (b, b_phys, b_write): (u64, u64, bool) = any();
    let b_done = d.map(&mut mem, b, b_phys, b_write);
    if a == b && b_phys & !ADDRESS == 0 {
        assert!(b_done == Err(Refused::Taken));
    }
    let b_there = (b_done.is_ok() && x & !0xFFF == b).then_some((b_phys, b_write));
    let there = if x & !0xFFF == a {
        Some((a_phys, a_write))
    } else {
        b_there
    };
    assert!(walk(&mem, &d, format, x) == there);
    assert!(d.unmap(&mut mem, a) == Some(a_phys));
    assert!(walk(&mem, &d, format, x) == b_there);
    cover!(b_done.is_ok() && b_there.is_some(), "both were mapped");
}

#[kani::proof]
#[kani::unwind(15)]
fn a_domain_maps_intel_3() {
    a_domain_maps(Format::Vtd, 3);
}

#[kani::proof]
#[kani::unwind(15)]
fn a_domain_maps_intel_4() {
    a_domain_maps(Format::Vtd, 4);
}

#[kani::proof]
#[kani::unwind(15)]
fn a_domain_maps_intel_5() {
    a_domain_maps(Format::Vtd, 5);
}

#[kani::proof]
#[kani::unwind(15)]
fn a_domain_maps_amd() {
    a_domain_maps(Format::AmdVi, 4);
}

fn any_interrupt() -> Interrupt {
    Interrupt {
        deliver: if any() {
            Deliver::Fixed(any())
        } else {
            Deliver::Nmi
        },
        level: any(),
        apic_id: any(),
    }
}

/// An Intel unit reading an interrupt entry.
#[derive(Default)]
struct Remapper {
    at: u64,
    kept: [Option<u64>; 2],
    allowed: Option<[u64; 2]>,
}

impl Unit for Remapper {
    fn look(&mut self, ram: &Words) {
        if self.at == 0 {
            return;
        }
        load(&mut self.kept[0], ram, self.at);
        if self.kept[0].is_some() {
            load(&mut self.kept[1], ram, self.at + 8);
        }
        if let [Some(low), Some(high)] = self.kept {
            assert!(
                low & 1 == 0 || Some([low, high]) == self.allowed,
                "the unit acts on an entry that is neither the old nor the new"
            );
        }
    }
}

/// An interrupt entry gets new contents under a unit that is on.
#[kani::proof]
#[kani::unwind(33)]
fn an_interrupt_entry_changes() {
    let mut mem = Pages::new(1, Remapper::default());
    let page = mem.page().unwrap();
    let extended = any();
    let table = Table::new(page, 8, extended, 0).unwrap();
    let index = u16::from(any::<u8>());
    let sender = || {
        if any() {
            Sender::Id(any())
        } else {
            Sender::Buses(any(), any())
        }
    };
    let Some(old) = entry(any_interrupt(), sender(), extended) else {
        return;
    };
    let Some(new) = entry(any_interrupt(), sender(), extended) else {
        return;
    };
    mem.unit.at = page + 16 * u64::from(index);
    mem.unit.allowed = Some(old);
    table.fill(&mut mem, index, old);
    table.block(&mut mem, index);
    mem.unit.kept = [None; 2];
    mem.unit.allowed = Some(new);
    table.fill(&mut mem, index, new);
    assert!(table.get(&mem, index) == new);
    cover!(mem.unit.kept == [Some(new[0]), Some(new[1])]);
}

/// Entries raise only what was asked for: this vector on this CPU, and no
/// vector of a CPU exception.
#[kani::proof]
fn interrupt_entries_hold_what_was_asked() {
    let i = any_interrupt();
    if let Some((vector, e)) = amdvi::remap::entry(i) {
        assert!(i.deliver == Deliver::Fixed(vector) && vector >= 32);
        assert!(e & 1 != 0 && e >> 2 & 7 == 0 && e >> 6 & 1 == 0);
        assert!(e >> 8 & 0xFF == i.apic_id && e >> 8 & 0xFF != 0xFF);
        assert!(e >> 16 == u32::from(vector));
    }
    let extended = any();
    if let Some([low, _]) = entry(i, Sender::Id(any()), extended) {
        let to = low >> 32;
        let to = if extended { to } else { to >> 8 };
        assert!(to == u64::from(i.apic_id));
        let vector = low >> 16 & 0xFF;
        match i.deliver {
            Deliver::Fixed(v) => assert!(v >= 32 && vector == u64::from(v) && low >> 5 & 7 == 0),
            Deliver::Nmi => assert!(low >> 5 & 7 == 4),
        }
    }
}

/// Rings: whatever the unit's registers say, a slot is inside the ring, and
/// a slot is not given out again before the unit has read it.
#[kani::proof]
#[kani::unwind(33)]
fn rings_stay_inside() {
    let (bytes, size): (u64, u64) = (any(), any());
    // Rings the unit can have; the sizes are not checked for overflow.
    assume(bytes <= 1 << 20 && size <= 1 << 20);
    if let Some(mut ring) = Commands::new(bytes, size) {
        let mut n = 0;
        while n < 3 {
            let (tail, head) = (ring.tail(), any());
            if let Ok(Some(slot)) = ring.push(head) {
                assert!(slot == tail && slot + size <= bytes && ring.tail() != head);
            } else {
                assert!(ring.tail() == tail);
            }
            n += 1;
        }
    }
    if let Some(mut log) = Log::new(bytes, size) {
        let mut n = 0;
        while n < 3 {
            let tail = any();
            if let Ok(Some(slot)) = log.unread(tail) {
                assert!(slot + size <= bytes && slot != tail);
                assert!(log.release() < bytes);
            }
            n += 1;
        }
    }
}

/// No value a unit's registers or records can hold makes the decoders
/// panic.
#[kani::proof]
fn anything_decodes() {
    let caps = Caps::decode(any(), any());
    assert!(caps.register_bytes() >= 16 && caps.domain_bits <= 16);
    let _ = mode(&caps);
    let _ = vtd::Status::decode(any());
    let _ = vtd::protected_memory_on(any());
    let _ = vtd::table::read_root_register(any());
    let _ = fault::Status::decode(any());
    let _ = Fault::decode(any());
    let _ = amdvi::Status::decode(any());
    let _ = amdvi::Control::decode(any());
    let _ = amdvi::Features::decode(any());
    let _ = Event::decode(any());
    let _ = amdvi::remap::table_of(any());
    let (_, entries) = amdvi::table::read_base_register(any());
    assert!(entries >= 128 && entries <= amdvi::table::ENTRIES);
}

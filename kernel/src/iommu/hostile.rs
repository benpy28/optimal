//! `hostile=1` on a test image's command line: attacks by a device that
//! sends any address it is told to (scripts/hostile-device.py, outside
//! QEMU). edu (`super::edu`) stands for a device whose driver has a bug;
//! this one also writes messages by hand, crosses out of its buffers, and
//! repeats a transfer as fast as the machine takes it.
//!
//! With no unit the same attacks succeed, which shows that the test can
//! tell.

use alloc::vec::Vec;
use core::cell::Cell;

use optimal_apic::msi::{self, Message};
use optimal_iommu::cover::Source;
use optimal_mm::PAGE_SIZE;
use optimal_pci::caps;
use optimal_pci::scan::Function;

use super::{BLOCKING, Fault, Kind, Sender, get, poll_faults, requesters};
use crate::arch::idt::InterruptFrame;
use crate::dma::buffer::{Device, above, bus_mastering};
use crate::irq::{self, level};
use crate::mm::frames::{self, phys_to_virt};
use crate::mm::paging;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Does {
    Reads = 1,
    Writes = 2,
}
use Does::{Reads, Writes};

struct Hostile {
    regs: u64,
    segment: u16,
    f: &'static Function,
}

const BUFFER: u64 = 0x1000;

impl Hostile {
    fn find() -> Hostile {
        let pci = crate::pci::get();
        let mut functions = pci.functions();
        let is_it = |f: &Function| (f.id.vendor, f.id.device) == (0x1234, 0x0B57);
        let (segment, f) = functions
            .find(|(_, f)| is_it(f))
            .expect("no hostile device");
        let bar = pci.read(segment, f.bdf, 0x10);
        assert_eq!(bar & 0xF, 0, "its BAR 0 is 32-bit memory");
        let regs = paging::map_mmio(crate::bootinfo::get(), u64::from(bar), 2)
            .unwrap()
            .address();
        let h = Hostile { regs, segment, f };
        assert_eq!(h.get(0), 0x0B57_1234);
        h
    }
    fn get(&self, at: u64) -> u32 {
        assert!(at < 0x2000);
        // SAFETY: its registers, mapped.
        unsafe { ((self.regs + at) as *const u32).read_volatile() }
    }
    fn set(&self, at: u64, v: u32) {
        assert!(at < 0x2000);
        // SAFETY: as in `get`.
        unsafe { ((self.regs + at) as *mut u32).write_volatile(v) }
    }
    fn start(&self, does: Does, address: u64, length: u32, times: u32) {
        assert_eq!(self.get(4), 0, "it is busy");
        for (at, v) in [
            (0x08, address as u32),
            (0x0C, (address >> 32) as u32),
            (0x10, length),
            (0x14, times),
            (0x18, does as u32),
        ] {
            self.set(at, v);
        }
    }
    /// Wait until it is done: how many transfers it was told went through.
    fn finish(&self) -> u32 {
        let end = crate::clock::now_ns() + 20_000_000_000;
        while self.get(4) != 0 {
            assert!(crate::clock::now_ns() < end, "it never finished");
            poll_faults();
        }
        self.get(0x1C)
    }
    fn go(&self, does: Does, address: u64, length: u32) -> bool {
        self.start(does, address, length, 1);
        self.finish() == 1
    }
    fn fill_buffer(&self, value: u32) {
        (0..1024).for_each(|n| self.set(BUFFER + 4 * n, value));
    }
    /// Send `m`, by its MSI capability or as a plain write of its data.
    fn message(&self, m: Message, vector: u8, how: By) -> bool {
        let before = irq::count(vector);
        let refusals = refusals();
        // QEMU passes on one that the device raised when it gets to it.
        let end = crate::clock::now_ns() + 200_000_000;
        let wait = || {
            let now = || crate::clock::now_ns();
            while irq::count(vector) == before && self::refusals() == refusals && now() < end {
                core::hint::spin_loop();
            }
        };
        match how {
            By::Hand => {
                self.set(BUFFER, m.data);
                self.go(Writes, u64::from(m.address), 4);
                spin(5_000_000);
            }
            By::Capability => {
                let pci = crate::pci::get();
                let found = caps::walk(|at| pci.read(self.segment, self.f.bdf, at), 0x34);
                // MSI is capability 5; this one has 64-bit addresses.
                let cap = found.caps.iter().find(|c| c.id == 5).expect("no MSI");
                let put = |at, v| pci.write(self.segment, self.f.bdf, cap.offset + at, v);
                let control = pci.read(self.segment, self.f.bdf, cap.offset);
                put(4, m.address);
                put(8, 0);
                put(12, m.data);
                put(0, control | 1 << 16);
                self.set(0x24, 1);
                wait();
                put(0, control & !(1 << 16));
            }
        }
        irq::count(vector) != before
    }
    fn source(&self) -> Source {
        Source {
            segment: self.segment,
            id: self.f.bdf.routing_id(),
        }
    }
    /// Its bus mastering, and that of the bridges above it.
    fn may_send(&self, on: bool) {
        for bdf in above(self.segment, self.f.bdf).chain([self.f.bdf]) {
            assert!(bus_mastering(self.segment, bdf, on));
        }
    }
}

fn page(value: u32) -> u64 {
    let page = frames::alloc(0).unwrap();
    set_page(page, value);
    page
}

fn set_page(page: u64, value: u32) {
    let at = phys_to_virt(page) as *mut u32;
    // SAFETY: a frame of the test's, in the direct map; a device may write
    // it too.
    (0..1024).for_each(|n| unsafe { at.add(n).write_volatile(value) });
}

fn words(page: u64) -> Vec<u32> {
    let at = phys_to_virt(page) as *const u32;
    // SAFETY: as in `set_page`.
    (0..1024)
        .map(|n| unsafe { at.add(n).read_volatile() })
        .collect()
}

fn holds(page: u64, value: u32) -> bool {
    words(page).iter().all(|w| *w == value)
}

/// The words a transfer of `LENGTH` to its start changes, and the rest.
fn landed(page: u64) -> bool {
    let w = words(page);
    let (first, rest) = w.split_at(LENGTH as usize / 4);
    assert!(rest.iter().all(|w| *w == MARK));
    let all = |v| first.iter().all(|w| *w == v);
    assert!(all(BAD) || all(MARK), "it landed in part: {first:x?}");
    all(BAD)
}

fn ignore(_: &mut InterruptFrame) {}

/// How a message is sent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum By {
    Hand,
    Capability,
}

fn spin(ns: u64) {
    let end = crate::clock::now_ns() + ns;
    while crate::clock::now_ns() < end {
        core::hint::spin_loop();
    }
}

const MARK: u32 = 0x5EC2_E75E;
const BAD: u32 = 0xBADB_ADBA;
const LENGTH: u32 = 64;

const OWN: u8 = 0x94;
const OTHER: u8 = 0x95;

/// What is done to a device behind a unit.
struct Attack {
    h: Hostile,
    /// Memory it was not given.
    secret: u64,
    /// The IDs its requests may carry.
    ids: Vec<u16>,
    /// Records since the last pause: 101 in a second would be a storm.
    recent: Cell<u64>,
}

fn faults() -> u64 {
    poll_faults();
    unit().lock().faults
}

/// The same where there may be no unit.
fn refusals() -> u64 {
    if get().kind == Kind::None {
        0
    } else {
        faults()
    }
}

fn unit() -> &'static crate::sync::IrqSpinLock<super::Blocked> {
    BLOCKING.get().unwrap().units[0].as_ref().unwrap()
}

/// `hostile=handoff`: the device has been writing to one page since before
/// the bootloader ran (the quirk `hostile-dma`), and nobody told it to stop.
/// Its writes have to have landed once, must not any more, and must go on
/// not landing when only the IOMMU is in their way.
fn handoff() {
    let h = Hostile::find();
    assert_eq!(h.get(4), 1, "it isn't at work");
    let target = u64::from(h.get(0x0C)) << 32 | u64::from(h.get(0x08));
    // Reserved memory, which the direct map leaves out.
    let page = paging::map_mmio(crate::bootinfo::get(), target, 1).unwrap();
    // Its last write that landed, those it was told landed, and those it was
    // told did not.
    let state = || (page.read64(0), h.get(0x1C), h.get(0x20));
    let watch = |ms: u64| {
        let end = crate::clock::now_ns() + ms * 1_000_000;
        while crate::clock::now_ns() < end {
            poll_faults();
        }
    };
    let stopped = |what: &str| {
        let before = state();
        watch(100);
        let after = state();
        assert_eq!(
            (before.0, before.1),
            (after.0, after.1),
            "{what}: a write landed"
        );
        assert!(after.2 > before.2 + 10, "{what}: it gave up");
        after
    };
    let first = stopped("its bus mastering off");
    assert!(first.0 > 0 && first.0 == u64::from(first.1), "{first:?}");
    h.may_send(true);
    if get().kind == Kind::None {
        watch(100);
        let after = state();
        assert!(after.0 > first.0 + 10, "{after:?}");
        h.may_send(false);
        crate::println!("hostile: with no IOMMU, its bus mastering is all that stops it");
        return;
    }
    let before = refusals();
    let last = stopped("behind the IOMMU");
    assert!(refusals() > before, "none of it is on record");
    assert_eq!(last.0, first.0);
    h.may_send(false);
    h.set(0x18, 4);
    crate::println!(
        "hostile: {} writes landed before the kernel stopped it, none of {} since",
        last.0,
        last.2
    );
}

pub fn run(what: &str) {
    if what == "handoff" {
        return handoff();
    }
    let h = Hostile::find();
    let secret = page(MARK);
    h.fill_buffer(BAD);
    irq::try_set_handler(OTHER, ignore);
    let c = irq::controllers().unwrap();
    let forged = msi::fixed_edge(c.lapic_id, OTHER).unwrap();
    // Its own bus mastering off: nothing arrives, IOMMU or not.
    assert!(!h.go(Writes, secret, LENGTH) && !landed(secret));
    h.may_send(true);
    if get().kind == Kind::None {
        assert!(h.go(Reads, secret, LENGTH) && h.get(BUFFER) == MARK);
        h.fill_buffer(BAD);
        assert!(h.go(Writes, secret, LENGTH) && landed(secret));
        assert!(h.message(forged, OTHER, By::Hand));
        assert!(h.message(forged, OTHER, By::Capability));
        h.may_send(false);
        crate::println!("hostile: with no IOMMU, all of it went through");
        return;
    }
    // QEMU's AMD unit takes any device behind a bridge for 00:00.0.
    let seen = get().kind != Kind::AmdVi || h.f.bdf.bus() == 0;
    let ids = if seen {
        requesters(h.source())
    } else {
        alloc::vec![0]
    };
    let a = Attack {
        h,
        secret,
        ids,
        recent: Cell::new(0),
    };
    // It has no domain: no driver has claimed it.
    a.everywhere();
    a.messages();
    if seen {
        a.with_domain();
    }
    // And none again.
    a.h.may_send(true);
    a.everywhere();
    a.storm(seen);
    a.h.may_send(false);
    frames::free(secret, 0).unwrap();
    crate::println!("hostile: passed");
}

impl Attack {
    /// Do something the unit refuses, and check that it is on record: under
    /// the device's ID and, on Intel, with the page. QEMU's AMD unit records
    /// each 4 bytes, says 0 for every address, and calls all of it
    /// interrupts.
    fn on_record<T>(&self, address: u64, act: impl FnOnce() -> T) -> T {
        self.make_room();
        let before = faults();
        let result = act();
        let new = faults() - before;
        self.recent.set(self.recent.get() + new);
        assert!((1..=16).contains(&new), "{new} records for {address:#x}");
        let last = unit().lock().last.unwrap();
        assert!(self.ids.contains(&last.source().unwrap()), "{last:?}");
        if let Fault::Intel(f) = last
            && !f.interrupt
        {
            assert_eq!(last.dma().unwrap().1, address & !(PAGE_SIZE - 1));
        }
        result
    }

    /// For one more attack, with 16 records at most for `LENGTH` bytes.
    fn make_room(&self) {
        if self.recent.get() + 16 > 100 {
            self.calm();
        }
    }

    /// Start a new second.
    fn calm(&self) {
        spin(1_100_000_000);
        self.recent.set(0);
    }

    /// Neither read nor written.
    fn refused(&self, does: Does, address: u64, length: u32) {
        self.h.fill_buffer(BAD);
        let through = self.on_record(address, || self.h.go(does, address, length));
        assert!(!through, "{does:?} {address:#x}");
        let words = length.div_ceil(4);
        assert!((0..u64::from(words)).all(|n| self.h.get(BUFFER + 4 * n) == BAD));
    }

    fn everywhere(&self) {
        let code = paging::translate(run as fn(&str) as *const () as u64)
            .unwrap()
            .phys
            & !(PAGE_SIZE - 1);
        let before = words(code);
        for does in [Reads, Writes] {
            for (address, length) in [
                (self.secret, LENGTH),
                (self.secret + 9, 1),
                // The kernel's own code.
                (code, LENGTH),
                (0, LENGTH),
                // Past all of RAM.
                (1 << 38, LENGTH),
                // The I/O APIC, and the unit itself.
                (0xFEC0_0000, 4),
                (get().units[0].base, 4),
            ] {
                self.refused(does, address, length);
            }
        }
        assert!(holds(self.secret, MARK));
        assert!(words(code) == before);
    }

    /// Messages that are not its own do not arrive.
    fn messages(&self) {
        let forged: Vec<(Message, u8)> = if get().kind == Kind::Vtd {
            // An entry no one has, one past the table, and an I/O APIC pin's.
            let pin = super::pin_index(0, 1).unwrap();
            let isa = optimal_apic::vectors::isa(1);
            [(0x800, OTHER), (0x1000, OTHER), (pin, isa)]
                .map(|(index, vector)| (msi::remappable(index), vector))
                .into()
        } else {
            // In the plain format; and an NMI, which would stop the kernel.
            let c = irq::controllers().unwrap();
            let m = msi::fixed_edge(c.lapic_id, OTHER).unwrap();
            let data = 4 << msi::DELIVERY_SHIFT;
            alloc::vec![(m, OTHER), (Message { data, ..m }, 2)]
        };
        for (m, vector) in forged {
            self.message_refused(m, vector);
        }
    }

    fn message_refused(&self, m: Message, vector: u8) {
        // QEMU's AMD unit records no refused message.
        let intel = get().kind == Kind::Vtd;
        let send = || self.h.message(m, vector, By::Capability);
        let through = if intel {
            self.on_record(0, send)
        } else {
            send()
        };
        assert!(!through, "{m:x?}");
        // Written by hand it comes without an ID in QEMU, which records
        // FFFFh on Intel, and lets it use an entry of someone else.
        if intel && vector != OTHER && vector != OWN {
            return;
        }
        self.make_room();
        let before = faults();
        assert!(!self.h.message(m, vector, By::Hand), "{m:x?}");
        let new = faults() - before;
        self.recent.set(self.recent.get() + new);
        assert!(new > 0 || !intel);
    }

    fn with_domain(&self) {
        let h = &self.h;
        h.may_send(false);
        let d = Device::claim(h.segment, h.f, 64).unwrap();
        let both = d.buffer::<u32>(1024, true).unwrap();
        let mut read_only = d.buffer::<u32>(1024, false).unwrap();
        (0..1024).for_each(|n| read_only.write(n, n as u32));
        let (to, from) = (both.iova(0).raw(), read_only.iova(0).raw());

        // It can't write what it may only read. (Before it reads it: once QEMU
        // has the page cached it refuses the write but records nothing.)
        self.refused(Writes, from, LENGTH);
        assert!((0..1024).all(|n| read_only.read(n) == n as u32));
        // What it was given works.
        assert!(h.go(Reads, from, LENGTH));
        assert!(h.go(Writes, to, LENGTH));
        assert!((0..1024).all(|n| both.read(n) == if n < 16 { n as u32 } else { 0 }));
        // Nothing else does.
        self.everywhere();
        // Its first bytes are the buffer's last: they may arrive, the rest
        // must not.
        let end = to + PAGE_SIZE - 32;
        h.fill_buffer(BAD);
        self.on_record(to + PAGE_SIZE, || h.go(Writes, end, LENGTH));
        assert!((16..1016).all(|n| both.read(n) == 0));
        assert!((0..1024).all(|n| read_only.read(n) == n as u32));

        let own = level::claim_msi(OWN, Sender::Function(h.source()), ignore).unwrap();
        self.messages();
        assert!(h.message(own.message, OWN, By::Capability));
        let message = own.message;
        own.release();
        self.message_refused(message, OWN);

        // A buffer given back while it writes to it as fast as it can: what
        // the memory is used for next stays as it is.
        let phys = both.phys();
        h.fill_buffer(BAD);
        self.calm();
        h.start(Writes, to, 4, 80);
        drop(both);
        set_page(phys, MARK);
        h.finish();
        assert!(holds(phys, MARK));
        poll_faults();
        self.calm();
    }

    /// Whole pages, over and over.
    fn storm(&self, seen: bool) {
        let h = &self.h;
        let before = faults();
        h.fill_buffer(BAD);
        let from = crate::clock::now_ns();
        let stopped = || self.ids.iter().any(|id| super::storm::silenced(0, *id));
        let ms = || (crate::clock::now_ns() - from) / 1_000_000;
        while !stopped() {
            assert!(
                ms() < 10_000,
                "{} records and not stopped",
                faults() - before
            );
            // A few at a time: QEMU does a whole run in one go, and its
            // Intel unit then records it as one.
            h.start(Writes, self.secret, PAGE_SIZE as u32, 4);
            assert_eq!(h.finish(), 0);
        }
        assert!(holds(self.secret, MARK));
        crate::println!(
            "hostile: stopped after {} records in {} ms",
            faults() - before,
            ms()
        );
        assert_eq!(Device::claim(h.segment, h.f, 64).is_err(), seen);
        // Should it go on although its bus mastering is off: no record.
        h.may_send(true);
        let before = faults();
        h.start(Writes, self.secret, PAGE_SIZE as u32, 1000);
        assert_eq!(h.finish(), 0);
        // QEMU 10.2's AMD unit records them all the same.
        assert!(faults() == before || get().kind == Kind::AmdVi);
        assert!(holds(self.secret, MARK));
    }
}

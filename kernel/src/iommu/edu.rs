//! QEMU's teaching device (`-device edu`; QEMU's docs/specs/edu.rst), used
//! by the kernel tests to do real DMA. Never in a normal kernel.
//!
//! It copies up to 4 KiB between RAM and a buffer of its own. Before the
//! units are turned on it is given two pages: one it may write, one it may
//! only read. Everything else must be blocked. It can also raise an
//! interrupt by MSI, with whatever message it is told to send.

use alloc::vec::Vec;

use optimal_apic::msi::{self, Message};
use optimal_iommu::cover::{By, Interrupter, Source};
use optimal_iommu::mem::Range;
use optimal_mm::PAGE_SIZE;
use optimal_pci::addr::Bdf;
use optimal_pci::caps;
use optimal_pci::header::{COMMAND_STATUS, command};
use optimal_pci::scan::Function;

use super::{Allowed, BLOCKING, Fault, Iommus, Kind, Live, Sender, get, poll_faults};
use crate::arch::idt::InterruptFrame;
use crate::dma::buffer::{Buffer, Device};
use crate::irq::{self, level};
use crate::ktest;
use crate::mm::frames::{self, phys_to_virt};
use crate::mm::paging;
use crate::sync::Once;

struct Given {
    both: u64,
    read_only: u64,
}
static GIVEN: Once<Given> = Once::new();

/// Every edu device (vendor 1234h, device 11E8h).
fn all() -> impl Iterator<Item = (u16, &'static Function)> {
    let functions = crate::pci::get().functions();
    functions.filter(|(_, f)| (f.id.vendor, f.id.device) == (0x1234, 0x11E8))
}

/// Those that are still there and may do DMA, and were not stopped for a
/// fault storm.
fn devices() -> impl Iterator<Item = (u16, &'static Function)> {
    all().filter(|(s, f)| {
        crate::pci::get().is_still(*s, f)
            && crate::dma::ports::refused(*s, f.bdf).is_none()
            && !super::storm::silenced(0, f.bdf.routing_id())
    })
}

/// The first edu device's two pages.
pub fn allowed(i: &Iommus) -> Option<Allowed> {
    let (segment, f) = devices().next()?;
    let source = Source {
        segment,
        id: f.bdf.routing_id(),
    };
    let (_, By::Unit(unit)) = *i.cover.functions.iter().find(|f| f.0 == source)? else {
        return None;
    };
    let g = GIVEN.set(Given {
        both: frames::alloc(0)?,
        read_only: frames::alloc(0)?,
    });
    let range = |first, write| Range {
        first,
        last: first + PAGE_SIZE - 1,
        write,
    };
    Some(Allowed {
        source,
        requesters: super::requesters(source),
        group: super::domains::group(source),
        unit,
        ranges: alloc::vec![range(g.both, true), range(g.read_only, false)],
        refused: None,
    })
}

/// The first edu device, given `ranges`, before the units are known.
pub fn first(ranges: Vec<Range>) -> Allowed {
    let (segment, f) = devices().next().expect("no edu device");
    let id = f.bdf.routing_id();
    Allowed {
        source: Source { segment, id },
        requesters: alloc::vec![id],
        group: alloc::vec![id],
        unit: 0,
        ranges,
        refused: None,
    }
}

/// An HPET number no machine has.
const HPET: u8 = 0xFF;

/// The first edu device as the firmware's table would list it if it were
/// the HPET with that number. QEMU's tables never list its real one.
/// (Asked with a unit locked, so not `devices`, which looks into one.)
pub fn as_hpet() -> Option<Interrupter> {
    let (segment, f) = all().next()?;
    let id = f.bdf.routing_id();
    let source = Source { segment, id };
    let covered = get().cover.functions.iter().find(|f| f.0 == source)?;
    let By::Unit(unit) = covered.1 else {
        return None;
    };
    Some(Interrupter {
        handle: HPET,
        unit,
        source,
    })
}

static REACHED: Once<u64> = Once::new();

/// Let the first edu device write a page of its own choice, which has to
/// arrive, and return that page. The test tries it again later.
pub fn reach_through_firmware_tables() -> u64 {
    let (segment, f) = devices().next().expect("no edu device");
    let page = frames::alloc(0).unwrap();
    let edu = Edu::map(segment, f);
    let pci = crate::pci::get();
    let off = pci.read(segment, f.bdf, COMMAND_STATUS) as u16;
    pci.set_command(segment, f.bdf, off | command::BUS_MASTER);
    fill(page, 0xA5);
    edu.write_ram(page);
    assert_eq!(holds(page), Some(0));
    pci.set_command(segment, f.bdf, off);
    *REACHED.set(page)
}

struct Edu {
    regs: u64,
}

const BUFFER: u64 = 0x4_0000;
const BYTES: usize = 256;

impl Edu {
    fn map(segment: u16, f: &Function) -> Edu {
        let bar = crate::pci::get().read(segment, f.bdf, 0x10);
        assert_eq!(bar & 0xF, 0, "edu's BAR 0 is 32-bit memory");
        // 1 MiB; the registers used are in the first page.
        let regs = paging::map_mmio(crate::bootinfo::get(), u64::from(bar), 1)
            .unwrap()
            .address();
        let e = Edu { regs };
        // Identification: 010000EDh.
        // SAFETY: a register of the device, just mapped.
        let id = unsafe { (e.regs as *const u32).read_volatile() };
        assert_eq!(id, 0x0100_00ED);
        e
    }
    /// One transfer, waited for.
    fn copy(&self, from: u64, to: u64, to_ram: bool) {
        self.start(from, to, to_ram, false);
        self.finish();
    }
    /// Start one, with an interrupt when it is done if `tell`. The device
    /// takes its time (100 ms) before it moves anything.
    fn start(&self, from: u64, to: u64, to_ram: bool, tell: bool) {
        // Source, destination, count, command (bit 0 start, bit 1 to RAM,
        // bit 2 interrupt).
        let start = 1 | u64::from(to_ram) << 1 | u64::from(tell) << 2;
        for (at, v) in [
            (0x80, from),
            (0x88, to),
            (0x90, BYTES as u64),
            (0x98, start),
        ] {
            // SAFETY: the device's DMA registers, mapped; the RAM side is a
            // page the test owns.
            unsafe { ((self.regs + at) as *mut u64).write_volatile(v) };
        }
    }
    fn finish(&self) {
        let end = crate::clock::now_ns() + 5_000_000_000;
        // SAFETY: the DMA command register, mapped.
        while unsafe { ((self.regs + 0x98) as *const u64).read_volatile() } & 1 != 0 {
            assert!(crate::clock::now_ns() < end, "edu's DMA never finished");
            core::hint::spin_loop();
        }
    }
    fn write_ram(&self, to: u64) {
        self.copy(BUFFER, to, true);
    }
    fn read_ram(&self, from: u64) {
        self.copy(from, BUFFER, false);
    }
}

fn fill(page: u64, byte: u8) {
    // SAFETY: a frame the test owns, in the direct map.
    unsafe { (phys_to_virt(page) as *mut u8).write_bytes(byte, PAGE_SIZE as usize) }
}

/// The bytes a transfer covers, if they are all the same.
fn holds(page: u64) -> Option<u8> {
    let b: Vec<u8> = (0..BYTES as u64)
        // SAFETY: as in `fill`; volatile, because a device writes it.
        .map(|n| unsafe { ((phys_to_virt(page) + n) as *const u8).read_volatile() })
        .collect();
    b.iter().all(|x| *x == b[0]).then_some(b[0])
}

// A real device doing real DMA. With no unit on, its write arrives, which
// shows that the test can tell; with one on, only the two pages it was
// given can be reached, each only as allowed, and every refusal is
// recorded against the device's ID and the page it asked for.
ktest!(iommu_blocks_a_real_devices_dma, {
    let Some((segment, f)) = devices().next() else {
        return;
    };
    let pci = crate::pci::get();
    let off = pci.read(segment, f.bdf, COMMAND_STATUS) as u16;
    assert_eq!(off & command::BUS_MASTER, 0);
    let edu = Edu::map(segment, f);
    let secret = frames::alloc(0).unwrap();

    // Its own BME off: nothing arrives, IOMMU or not.
    fill(secret, 0xA5);
    edu.write_ram(secret);
    assert_eq!(holds(secret), Some(0xA5));

    pci.set_command(segment, f.bdf, off | command::BUS_MASTER);
    let unit = match get().kind {
        Kind::None => None,
        _ => BLOCKING.get().unwrap().units[0].as_ref(),
    };
    poll_faults();
    let refusals = || {
        poll_faults();
        let u = unit.unwrap().lock();
        (u.faults, u.last)
    };
    // Other tests may have had faults recorded before.
    let mut seen = if unit.is_some() { refusals().0 } else { 0 };
    edu.write_ram(secret);
    if unit.is_none() {
        // The device's buffer starts out as zeroes.
        assert_eq!(holds(secret), Some(0));
    } else {
        assert_eq!(holds(secret), Some(0xA5));
        let garbled =
            |f| matches!(f, Fault::Intel(f) if (f.reason, f.pasid) == (0xFF, Some(0xF_FFFF)));
        // QEMU 8.2's AMD unit blocks without recording anything, so there
        // only the blocking itself is checked.
        let records = get().kind == Kind::Vtd;
        // Since the last call, a write to (or read of) `page` was recorded.
        let mut recorded = |page: u64, is_write: bool| {
            let (n, last) = refusals();
            let new = n > core::mem::replace(&mut seen, n);
            assert!(new || !records, "nothing recorded for {page:#x}");
            if !new {
                return;
            }
            let last = last.unwrap();
            let (source, address, write) = last.dma().expect("not a DMA fault");
            // Behind a bridge to conventional PCI, the bridge's ID.
            let ids = super::requesters(Source {
                segment,
                id: f.bdf.routing_id(),
            });
            assert!(ids.contains(&source), "{source:#x}");
            assert_eq!(address, page);
            // QEMU 8.2's Intel unit fills a record's upper bits with ones in
            // scalable mode (it sign-extends bit 31), so there the kind of
            // access can't be checked.
            assert!(write == is_write || garbled(last));
        };
        recorded(secret, true);
        // Nor a page it reached before the kernel took the unit over.
        if let Some(&page) = REACHED.get() {
            fill(page, 0xA5);
            edu.write_ram(page);
            assert_eq!(holds(page), Some(0xA5));
            recorded(page, true);
        }

        // It can't write the page it may only read. (Tried first: once
        // QEMU has the page cached it blocks the write but records nothing.)
        let g = GIVEN.get().expect("edu was given no memory");
        fill(g.read_only, 0x3C);
        edu.write_ram(g.read_only);
        assert_eq!(holds(g.read_only), Some(0x3C));
        recorded(g.read_only, true);
        // It can read that page, and write the other one.
        let before = refusals().0;
        fill(g.both, 0);
        edu.read_ram(g.read_only);
        edu.write_ram(g.both);
        assert_eq!(holds(g.both), Some(0x3C));
        assert_eq!(refusals().0, before);
        // It can't read anything else: its buffer keeps what it had.
        edu.read_ram(secret);
        recorded(secret, false);
        fill(g.both, 0);
        edu.write_ram(g.both);
        assert_ne!(holds(g.both), Some(0xA5));
        assert!(unit.unwrap().lock().live.on());
    }
    pci.set_command(segment, f.bdf, off);

    // A second one was given nothing at all, as most devices are.
    if let Some((segment, f)) = devices().nth(1) {
        let edu = Edu::map(segment, f);
        pci.set_command(segment, f.bdf, off | command::BUS_MASTER);
        fill(secret, 0xA5);
        edu.write_ram(secret);
        let want = if unit.is_none() { 0 } else { 0xA5 };
        assert_eq!(holds(secret), Some(want));
        poll_faults();
        pci.set_command(segment, f.bdf, off);
    }
    frames::free(secret, 0).unwrap();
});

/// One edu device with its bus mastering on, which messages need too.
struct Sends {
    edu: Edu,
    segment: u16,
    f: &'static Function,
    /// Its MSI capability.
    cap: u16,
    /// Its command register as it was.
    off: u16,
}

impl Sends {
    fn new(segment: u16, f: &'static Function) -> Sends {
        let pci = crate::pci::get();
        let found = caps::walk(|at| pci.read(segment, f.bdf, at), 0x34);
        // MSI is capability 5.
        let cap = found.caps.iter().find(|c| c.id == 5).expect("no MSI");
        let off = pci.read(segment, f.bdf, COMMAND_STATUS) as u16;
        pci.set_command(segment, f.bdf, off | command::BUS_MASTER);
        Sends {
            edu: Edu::map(segment, f),
            segment,
            f,
            cap: cap.offset,
            off,
        }
    }
    fn sender(&self) -> Sender {
        Sender::Function(Source {
            segment: self.segment,
            id: self.f.bdf.routing_id(),
        })
    }
    fn capability(&self, at: u16, v: u32) {
        crate::pci::get().write(self.segment, self.f.bdf, self.cap + at, v);
    }
    /// Send `m` for its interrupts from now on.
    fn message(&self, m: Message) {
        let control = crate::pci::get().read(self.segment, self.f.bdf, self.cap);
        assert_ne!(control & 1 << 23, 0, "edu's messages have 64-bit addresses");
        self.capability(4, m.address);
        self.capability(8, 0);
        self.capability(12, m.data);
        self.capability(0, control | 1 << 16);
    }
    /// Send none.
    fn quiet(&self) {
        let control = crate::pci::get().read(self.segment, self.f.bdf, self.cap);
        self.capability(0, control & !(1 << 16));
    }
    /// Its interrupt registers: 60h raises, 64h acknowledges, by bits.
    fn register(&self, at: u64, v: u32) {
        // SAFETY: registers of the device, mapped.
        unsafe { ((self.edu.regs + at) as *mut u32).write_volatile(v) }
    }
    /// Acknowledge a transfer's interrupt.
    fn acknowledge(&self) {
        self.register(0x64, 0x100);
    }
    /// Raise its interrupt with message `m`, and say whether `vector` came.
    /// One that has not after 20 ms never does: QEMU delivers it before the
    /// register write that raises it is done.
    fn send(&self, m: Message, vector: u8) -> bool {
        self.message(m);
        let before = irq::count(vector);
        self.register(0x60, 1);
        let end = crate::clock::now_ns() + 20_000_000;
        while irq::count(vector) == before && crate::clock::now_ns() < end {
            core::hint::spin_loop();
        }
        self.register(0x64, 1);
        self.quiet();
        match irq::count(vector) - before {
            0 => false,
            1 => true,
            n => panic!("{n} interrupts"),
        }
    }
}

impl Drop for Sends {
    fn drop(&mut self) {
        crate::pci::get().set_command(self.segment, self.f.bdf, self.off);
    }
}

fn ignore(_: &mut InterruptFrame) {}

// A real device sending messages the kernel did not give it. With no unit
// on every one arrives, which shows that the test can tell; with one on,
// only its own does, and only as long as it has it.
ktest!(iommu_blocks_a_real_devices_forged_interrupts, {
    let (Some((segment, f)), Some(c)) = (devices().next(), irq::controllers()) else {
        return;
    };
    const OWN: u8 = 0x90;
    const OTHER: u8 = 0x91;
    let first = Sends::new(segment, f);
    // Not one behind the same bridge: they can't be told apart.
    let second = devices().nth(1).map(|(s, f)| Sends::new(s, f)).filter(|s| {
        !s.sender()
            .ids()
            .iter()
            .any(|id| first.sender().ids().contains(id))
    });
    let unit = match get().kind {
        Kind::None => None,
        _ => BLOCKING.get().unwrap().units[0].as_ref(),
    };
    let blocking = BLOCKING.get().unwrap().remapping() == 1;
    // QEMU's units all can.
    assert_eq!(blocking, unit.is_some());
    // A message that is blocked is recorded, on Intel, with this reason and
    // sender.
    let blocked = |by: &Sends, m: Message, vector: u8, reason: u8| {
        poll_faults();
        let before = unit.map(|u| u.lock().faults);
        assert_eq!(by.send(m, vector), !blocking, "{m:x?}");
        if get().kind != Kind::Vtd {
            return;
        }
        poll_faults();
        let u = unit.unwrap().lock();
        assert_eq!(Some(u.faults), before.map(|n| n + 1), "{m:x?}");
        let Some(Fault::Intel(f)) = u.last else {
            panic!("not a fault")
        };
        assert!(f.interrupt);
        assert_eq!(f.reason, reason, "{m:x?}");
        let ids = by.sender().ids();
        assert!(ids.contains(&f.source), "{:#x}", f.source);
    };
    let claim = || level::claim_msi(OWN, first.sender(), ignore).unwrap();

    let own = claim();
    assert!(first.send(own.message, OWN));
    // A message in the plain format, for a vector it was not given. QEMU's
    // Intel unit lets these through whatever its status register says (seen
    // on 8.2; CFIS reads 0, which `iommu_registers_read_back` checks), so
    // there only entries can be tested.
    let forged = msi::fixed_edge(c.lapic_id, OTHER).unwrap();
    if get().kind != Kind::Vtd {
        blocked(&first, forged, OTHER, 0);
    }
    // An NMI, which would stop the kernel.
    if get().kind == Kind::AmdVi {
        let nmi = Message {
            data: 4 << msi::DELIVERY_SHIFT,
            ..forged
        };
        blocked(&first, nmi, 2, 0);
    }
    // On Intel, entries no one has: a free one, the last of the table, and
    // the first past it.
    if get().kind == Kind::Vtd {
        for (index, reason) in [(0x800, 0x22), (0xFFF, 0x22), (0x1000, 0x21)] {
            blocked(&first, msi::remappable(index), OTHER, reason);
        }
        // And one of the I/O APIC's.
        let pin = super::pin_index(0, 1).unwrap();
        let vector = optimal_apic::vectors::isa(1);
        blocked(&first, msi::remappable(pin), vector, 0x26);
    }
    // Another device's message, sent by one that was given none.
    if let Some(second) = &second {
        blocked(second, own.message, OWN, 0x26);
        // And with one of its own, the first one's still.
        let theirs = level::claim_msi(OTHER, second.sender(), ignore).unwrap();
        blocked(second, own.message, OWN, 0x26);
        blocked(&first, theirs.message, OTHER, 0x26);
        theirs.release();
    }
    // Its own again, until it is taken back; then anew.
    assert!(first.send(own.message, OWN));
    own.release();
    blocked(&first, own.message, OWN, 0x22);
    let own = claim();
    assert!(first.send(own.message, OWN));
    own.release();
});

// An HPET sends its own messages, claimed by its number. QEMU's HPET is in
// no unit's scope, so edu, sending under the ID the table would give, stands
// in for one: what is claimed arrives, from it alone, and not once it is
// given back.
ktest!(iommu_lets_a_listed_hpets_messages_through, {
    let Some((segment, f)) = devices().next() else {
        return;
    };
    const VECTOR: u8 = 0x92;
    let first = Sends::new(segment, f);
    // Behind a bridge to conventional PCI its messages carry the bridge's ID
    // too, which no HPET's do.
    if as_hpet().is_none() || first.sender().ids() != [f.bdf.routing_id()] {
        return;
    }
    let m = level::claim_msi(VECTOR, Sender::Hpet(HPET), ignore).unwrap();
    assert!(first.send(m.message, VECTOR));
    if let Some((segment, f)) = devices().nth(1) {
        assert!(!Sends::new(segment, f).send(m.message, VECTOR));
    }
    let message = m.message;
    m.release();
    assert!(!first.send(message, VECTOR));
    // One the table does not list is refused.
    assert!(level::claim_msi(VECTOR, Sender::Hpet(HPET - 1), ignore).is_err());
    poll_faults();
});

/// The test DMA driver: one edu device, claimed the way drivers will.
struct Driver {
    device: Device,
    edu: Edu,
}

/// Bytes [`Edu::copy`] moves, in values.
const WORDS: usize = BYTES / 4;

impl Driver {
    fn new(segment: u16, f: &Function) -> Driver {
        Driver {
            // The scenarios give it a 64-bit reach.
            device: Device::claim(segment, f, 64).unwrap(),
            edu: Edu::map(segment, f),
        }
    }
    /// Does a unit stand between it and memory?
    fn covered(&self) -> bool {
        self.device.place().is_some()
    }
    /// Send values `n..n + WORDS` of `from` to the same place in `to`,
    /// through the device.
    fn copy(&self, from: &Buffer<u32>, to: &Buffer<u32>, n: usize) {
        self.edu.read_ram(from.iova(n).raw());
        self.edu.write_ram(to.iova(n).raw());
    }
}

/// A buffer for `d` with a different value in every place.
fn pattern(d: &Driver, len: usize, seed: u32) -> Buffer<'_, u32> {
    let mut b = d.device.buffer(len, false).unwrap();
    (0..len).for_each(|n| b.write(n, seed.wrapping_add(n as u32).wrapping_mul(0x9E37_79B1)));
    b
}

fn is_bus_master(segment: u16, bdf: Bdf) -> bool {
    crate::pci::get().read(segment, bdf, COMMAND_STATUS) as u16 & command::BUS_MASTER != 0
}

// Data goes to the device and back through two buffers, also across a page
// border and with an interrupt for each transfer, and only the part that
// was sent changes. A buffer the device may only read stays as it is.
ktest!(dma_driver_moves_data_through_its_buffers, {
    let Some((segment, f)) = devices().next() else {
        return;
    };
    let free = frames::free_bytes();
    let d = Driver::new(segment, f);
    assert!(is_bus_master(segment, f.bdf));
    const PAGE: usize = PAGE_SIZE as usize / 4;
    {
        let from = pattern(&d, 3 * PAGE, 1);
        let to = d.device.buffer::<u32>(3 * PAGE, true).unwrap();
        assert!((0..3 * PAGE).all(|n| to.read(n) == 0));
        let phys_shows = |b: &Buffer<u32>| b.iova(0).raw() == b.phys();
        assert!(d.covered() || (phys_shows(&from) && phys_shows(&to)));
        for n in [0, PAGE - WORDS / 2, 3 * PAGE - WORDS] {
            d.copy(&from, &to, n);
        }
        let sent = |n: usize| {
            [0, PAGE - WORDS / 2, 3 * PAGE - WORDS]
                .iter()
                .any(|s| (*s..s + WORDS).contains(&n))
        };
        for n in 0..3 * PAGE {
            let want = if sent(n) { from.read(n) } else { 0 };
            assert_eq!(to.read(n), want, "{n}");
        }
        if d.covered() {
            let old: Vec<u32> = (0..WORDS).map(|n| from.read(n)).collect();
            d.edu.read_ram(from.iova(WORDS).raw());
            d.edu.write_ram(from.iova(0).raw());
            assert!((0..WORDS).all(|n| from.read(n) == old[n]));
        }

        // With interrupts: one for each transfer, counted by the core.
        if irq::controllers().is_some() {
            const VECTOR: u8 = 0x93;
            let sends = Sends::new(segment, f);
            let m = level::claim_msi(VECTOR, sends.sender(), ignore).unwrap();
            sends.message(m.message);
            for k in 1..=3u32 {
                let before = irq::count(VECTOR);
                let end = crate::clock::now_ns() + 5_000_000_000;
                d.edu
                    .start(from.iova(k as usize).raw(), BUFFER, false, true);
                while irq::count(VECTOR) == before {
                    assert!(crate::clock::now_ns() < end, "no interrupt");
                    core::hint::spin_loop();
                }
                d.edu.finish();
                sends.acknowledge();
                assert_eq!(irq::count(VECTOR), before + 1);
                d.edu.write_ram(to.iova(0).raw());
                assert_eq!(to.read(0), from.read(k as usize));
            }
            sends.quiet();
            m.release();
            // `Sends` puts the command register back as it found it: on.
            drop(sends);
            assert!(is_bus_master(segment, f.bdf));
        }
    }
    let covered = d.covered();
    drop(d);
    assert!(!is_bus_master(segment, f.bdf));
    for bridge in crate::pci::get().functions() {
        let above = bridge.0 == segment && bridge.1.leads_to(f.bdf.bus());
        assert!(!above || !is_bus_master(segment, bridge.1.bdf));
    }
    // Every page came back, but for tables (or the region), which are kept:
    // so a second time costs none.
    let once = frames::free_bytes();
    assert!(once <= free);
    let d = Driver::new(segment, f);
    drop(pattern(&d, 3 * PAGE, 1));
    drop(d);
    assert_eq!(frames::free_bytes(), once, "covered: {covered}");
});

// A buffer that was given back is out of the device's reach at once, also
// for a transfer that was under way; so is one of another device, and all
// of them once the driver gives the device back.
ktest!(dma_driver_reaches_nothing_it_gave_back, {
    // The last one: the first has memory of its own to test with as well.
    // QEMU 8.2's AMD unit takes any device behind a bridge for 00:00.0.
    let seen = |(_, f): &(u16, &Function)| get().kind != Kind::AmdVi || f.bdf.bus() == 0;
    let Some((segment, f)) = devices().filter(seen).last() else {
        return;
    };
    let d = Driver::new(segment, f);
    let from = pattern(&d, WORDS, 7);
    d.edu.read_ram(from.iova(0).raw());
    let mine = d.device.buffer::<u32>(WORDS, true).unwrap();
    let (iova, phys) = (mine.iova(0).raw(), mine.phys());
    d.edu.write_ram(iova);
    assert_eq!(mine.read(5), from.read(5));
    let word = |phys: u64| {
        // SAFETY: RAM, in the direct map; volatile, as a device may write it.
        unsafe { (phys_to_virt(phys) as *const u32).read_volatile() }
    };
    // Under way when the buffer goes.
    d.edu.start(BUFFER, iova, true, false);
    drop(mine);
    let again = frames::alloc(0).unwrap();
    fill(phys, 0xA5);
    d.edu.finish();
    if d.covered() {
        assert_eq!(word(phys), 0xA5A5_A5A5);
        d.edu.write_ram(iova);
        assert_eq!(word(phys), 0xA5A5_A5A5);
        // The same address, given out again, leads to the new buffer.
        let new = d.device.buffer::<u32>(WORDS, true).unwrap();
        assert_eq!(new.iova(0).raw(), iova);
        d.edu.write_ram(iova);
        assert_eq!(new.read(5), from.read(5));
    } else {
        // Nothing stops it, but the memory was no one else's: it is not
        // given to the kernel, only to the next buffer.
        assert_eq!(word(phys + 20), from.read(5));
        assert_ne!(again, phys);
        assert_eq!(d.device.buffer::<u32>(WORDS, true).unwrap().phys(), phys);
    }
    frames::free(again, 0).unwrap();

    // Another device, by the first one's address.
    let of = |segment, f: &Function| Source {
        segment,
        id: f.bdf.routing_id(),
    };
    let (first_segment, first) = devices().next().unwrap();
    if first.bdf != f.bdf {
        let mine = d.device.buffer::<u32>(WORDS, true).unwrap();
        let other = Driver::new(first_segment, first);
        let one_group = other.device.place() == d.device.place();
        let group = super::domains::group(of(segment, f));
        assert_eq!(
            one_group,
            !d.covered() || group.contains(&first.bdf.routing_id())
        );
        let theirs = pattern(&other, WORDS, 99);
        other.edu.read_ram(theirs.iova(0).raw());
        other.edu.write_ram(mine.iova(0).raw());
        let landed = mine.read(5) == theirs.read(5);
        assert_eq!(landed, one_group);
        // Taken by a driver, it is no one else's.
        assert!(Device::claim(first_segment, first, 64).is_err());
    }

    // The device back: its domain is there again for the next driver, but
    // until then even its buffers' addresses lead nowhere.
    let place = d.device.place();
    let leaked = d.device.buffer::<u32>(WORDS, true).unwrap();
    let (iova, phys) = (leaked.iova(0).raw(), leaked.phys());
    core::mem::forget(leaked);
    drop(from);
    drop(d);
    if place.is_some() {
        let pci = crate::pci::get();
        let edu = Edu::map(segment, f);
        let off = pci.read(segment, f.bdf, COMMAND_STATUS) as u16;
        pci.set_command(segment, f.bdf, off | command::BUS_MASTER);
        edu.write_ram(iova);
        // Unless a device that carries the same ID still needs it.
        let ids = super::requesters(of(segment, f));
        let shared =
            BLOCKING.get().unwrap().allowed.iter().any(|a| {
                a.source.segment == segment && a.requesters.iter().any(|id| ids.contains(id))
            });
        assert_eq!(word(phys + 20) != 0, shared);
        pci.set_command(segment, f.bdf, off);
    }
    let d = Driver::new(segment, f);
    assert_eq!(d.device.place(), place);
    // A leaked buffer stays the device's: its address is not reused.
    let new = d.device.buffer::<u32>(WORDS, true).unwrap();
    assert_ne!(new.iova(0).raw(), iova);
    poll_faults();
});

// Addresses stay below what the device can send, and past the last one there
// is an error, not a wrong address.
ktest!(dma_driver_addresses_fit_the_device, {
    let Some((segment, f)) = devices().next() else {
        return;
    };
    let d = Device::claim(segment, f, 28).unwrap();
    if d.place().is_some() {
        let b = d.buffer::<u8>(3 * PAGE_SIZE as usize, true).unwrap();
        assert!(b.iova(0).raw() >= 1 << 20);
        assert!(b.iova(3 * PAGE_SIZE as usize - 1).raw() < 1 << 28);
        assert!(d.buffer::<u8>(1 << 28, true).is_err());
    }
    assert!(d.buffer::<u64>(usize::MAX, true).is_err());
    drop(d);
    let d = Device::claim(segment, f, 12).unwrap();
    assert!(d.buffer::<u8>(1, true).is_err());
});

/// `faultstorm=1` on a test image's command line: the edu device causes
/// faults as fast as it can. Runs before the other tests, which then find
/// no device that may do DMA.
///
/// Its transfers take 100 ms each, so the storm is one of forged
/// interrupts. An AMD unit in QEMU 8.2 records nothing, so there the faults
/// are put in its log by hand.
pub fn storm() {
    let (segment, f) = devices().next().expect("no edu device");
    let id = f.bdf.routing_id();
    let unit = BLOCKING.get().unwrap().units[0].as_ref().unwrap();
    let pci = crate::pci::get();
    let told = || irq::count(optimal_apic::vectors::IOMMU_FAULT);
    let intel = get().kind == Kind::Vtd;
    let sends = Sends::new(segment, f);
    // An entry of the interrupt table no one has.
    sends.message(msi::remappable(0x800));
    let fault = || {
        if intel {
            sends.register(0x60, 1);
            sends.register(0x64, 1);
        } else {
            let mut u = unit.lock();
            let Live::Amd(live) = &mut u.live else {
                panic!("not an AMD unit");
            };
            live.forge([2 << 60 | 1 << 53 | u64::from(id), 0x1000], false);
        }
        poll_faults();
    };
    let faults = || unit.lock().faults;
    let silenced = || super::storm::silenced(0, id);

    let before = (faults(), told());
    (0..100).for_each(|_| fault());
    assert_eq!(faults(), before.0 + 100);
    // One interrupt for each look.
    assert_eq!(told() - before.1, if intel { 100 } else { 0 });
    assert!(!silenced() && is_bus_master(segment, f.bdf));
    let more = (0..200).find(|_| {
        fault();
        silenced()
    });
    // At the 101st, if all came in one second.
    crate::println!("faultstorm: stopped after {} more", more.unwrap() + 1);
    assert!(!is_bus_master(segment, f.bdf));
    assert!(Device::claim(segment, f, 64).is_err());

    // Should it go on although its bus mastering is off (which edu doesn't,
    // so it is put on again), its DMA is refused without a record.
    let off = pci.read(segment, f.bdf, COMMAND_STATUS) as u16;
    pci.set_command(segment, f.bdf, off | command::BUS_MASTER);
    let before = faults();
    for page in [GIVEN.get().unwrap().both, frames::alloc(0).unwrap()] {
        fill(page, 0xA5);
        sends.edu.write_ram(page);
        assert_eq!(holds(page), Some(0xA5));
    }
    poll_faults();
    assert_eq!(faults(), before);

    // Refused interrupts are still recorded on Intel, and flood the unit.
    // Then it tells no more, until it has been calm for a second.
    let flooded = || unit.lock().flooded;
    let end = crate::clock::now_ns() + 10_000_000_000;
    while !flooded() {
        assert!(crate::clock::now_ns() < end, "never flooded");
        fault();
    }
    let before = told();
    (0..10).for_each(|_| fault());
    assert_eq!(told(), before);
    let from = crate::clock::now_ns();
    while flooded() {
        assert!(crate::clock::now_ns() < end + 5_000_000_000, "never calm");
        poll_faults();
    }
    assert!(crate::clock::now_ns() - from >= 900_000_000);
    // One that came while it was not listened to may be told now.
    assert!(told() - before <= u64::from(intel));
    let before = told();
    fault();
    assert_eq!(told(), before + u64::from(intel));
    drop(sends);
    pci.set_command(segment, f.bdf, off);
    crate::println!("faultstorm: passed");
}

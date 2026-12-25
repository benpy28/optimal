//! `hotplug=1` on a test image's command line: a device is pulled out of a
//! hotplug port, put back, and one is put in an empty port, all by QEMU's
//! monitor (scripts/tough-test.sh sends a command when it sees each
//! "hotplug: now" line). Runs before the other tests, and leaves every slot
//! as the scan found it, but both ports closed.

use optimal_pci::addr::Bdf;
use optimal_pci::header::{COMMAND_STATUS, ID, command};
use optimal_pci::scan::Function;
use optimal_pci::slot;

use super::buffer::Device;
use super::ports::{Closed, poll, refused};
use crate::pci::Pci;

/// Slot Status: Attention Button Pressed, Presence Detect State.
const BUTTON: u32 = 1 << 16;
const PRESENT: u32 = 1 << (16 + 6);
/// Slot Control: Power Indicator Control (off is 3, on is 1), and Power
/// Controller Control (1 is off).
const INDICATOR: u32 = 3 << 8;
const POWER_OFF: u32 = 3 << 8 | 1 << 10;
const POWER_ON: u32 = 1 << 8;

struct Slot {
    pci: &'static Pci,
    segment: u16,
    port: Bdf,
    at: u16,
    /// Device 0 on the bus below.
    below: Bdf,
}

impl Slot {
    fn read(&self) -> u32 {
        self.pci.read(self.segment, self.port, self.at)
    }

    /// Order the slot's power on or off. (Zeros leave the status alone.)
    fn power(&self, bits: u32) {
        let control = self.read() & 0xFFFF & !(INDICATOR | 1 << 10);
        self.pci
            .write(self.segment, self.port, self.at, control | bits);
    }

    fn id(&self) -> u32 {
        self.pci.read(self.segment, self.below, ID)
    }

    fn is_master(&self, bdf: Bdf) -> bool {
        let c = self.pci.read(self.segment, bdf, COMMAND_STATUS);
        c != u32::MAX && c as u16 & command::BUS_MASTER != 0
    }

    /// The device is asked for with the button, and goes when the kernel
    /// turns the slot off.
    fn pull(&self, say: &str) {
        crate::println!("hotplug: now {say}");
        wait("the button", || self.read() & BUTTON != 0);
        self.power(POWER_OFF);
        wait("an empty slot", || self.id() == u32::MAX);
        self.pci.write(
            self.segment,
            self.port,
            self.at,
            self.read() & 0xFFFF | BUTTON,
        );
    }

    fn put(&self, say: &str) {
        self.power(POWER_ON);
        crate::println!("hotplug: now {say}");
        wait("a device", || {
            self.read() & PRESENT != 0 && self.id() != u32::MAX
        });
    }
}

fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let end = crate::clock::now_ns() + 20_000_000_000;
    while !until() {
        assert!(crate::clock::now_ns() < end, "hotplug: no sign of {what}");
        core::hint::spin_loop();
    }
}

pub fn run() {
    let pci = crate::pci::get();
    let slots = || {
        pci.functions().filter_map(|(segment, f)| {
            let at = slot::hotplug(f, |o| pci.read(segment, f.bdf, o))?;
            let below = Bdf::new(f.bridge?.secondary, 0, 0)?;
            Some(Slot {
                pci,
                segment,
                port: f.bdf,
                at,
                below,
            })
        })
    };
    let full = slots().find(|s| s.id() != u32::MAX).expect("no full slot");
    let empty = slots().find(|s| s.id() == u32::MAX).expect("no empty slot");
    let device: &Function = pci
        .functions()
        .map(|(_, f)| f)
        .find(|f| f.bdf == full.below)
        .unwrap();

    let before = pci.read(full.segment, full.below, COMMAND_STATUS) as u16;
    // There at boot, so it may run; twice, as giving it back is no change.
    for _ in 0..2 {
        let d = Device::claim(full.segment, device, 64).unwrap();
        assert!(full.is_master(full.port) && full.is_master(full.below));
        drop(d);
        assert!(!full.is_master(full.port) && !full.is_master(full.below));
    }
    // Pulled out while its driver has it.
    let d = Device::claim(full.segment, device, 64).unwrap();
    full.pull("pull");
    assert!(full.is_master(full.port));
    poll();
    assert!(!full.is_master(full.port));
    drop(d);
    let closed = |s: &Slot| {
        assert_eq!(refused(s.segment, s.below), Some(Closed::Changed));
        assert!(!s.is_master(s.port) && !s.is_master(s.below));
    };
    closed(&full);
    assert!(Device::claim(full.segment, device, 64).is_err());
    // The same kind of device, back in the same slot.
    full.put("put back");
    assert!(pci.is_still(full.segment, device));
    assert!(Device::claim(full.segment, device, 64).is_err());
    closed(&full);
    // As firmware had set it, for the tests that follow.
    pci.set_command(full.segment, full.below, before);
    // One where nothing was. The scan is not run again, so no driver ever
    // hears of it; its port was off since boot, and closes.
    assert_eq!(refused(empty.segment, empty.below), None);
    empty.put("fill");
    closed(&empty);
    empty.pull("empty it");
    closed(&empty);
    crate::println!("hotplug: passed");
}

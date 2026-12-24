//! A/B slots on the ESP and the loader state variables (DESIGN.md item 3;
//! the rules are in `optimal_boot_core::bootstate`).
//!
//! Layout: `/EFI/optimal/slot-a/` and `/EFI/optimal/slot-b/` each hold a
//! signed `optimal-boot.conf` and the files it names; `/EFI/optimal/recovery-1/`
//! and `recovery-2/` hold the two copies of the recovery image. A volume
//! with neither slot directory is a single-config install read from `/boot`
//! (test images, removable media), with no boot counting.

use crate::console::runtime_services;
use crate::efi::{self, Guid, ucs2};
use crate::fs::Volume;
use crate::println;
use alloc::vec::Vec;
use optimal_boot_core::bootstate::{self, Decision, Slot, State, Target, Var, Why};
use optimal_boot_core::floorvar;
use optimal_boot_core::protocol as lp;

/// Optimal Boot's vendor GUID for its own variables.
pub const VENDOR_GUID: Guid = Guid(
    0x3cca6d73,
    0xd5eb,
    0x4d0b,
    [0xbc, 0xf8, 0xd3, 0xa3, 0xab, 0x40, 0x3d, 0x90],
);
const VAR_FIRST: [u16; 18] = ucs2::<18>("OptimalBootState1");
const VAR_SECOND: [u16; 18] = ucs2::<18>("OptimalBootState2");
/// Non-volatile, boot services and runtime access: user space marks slots
/// good and bad at runtime.
const ATTRS: u32 = 0x1 | 0x2 | 0x4;

pub const LEGACY_DIR: &str = "/boot";
pub const RECOVERY_DIRS: [&str; 2] = ["/EFI/optimal/recovery-1", "/EFI/optimal/recovery-2"];

pub fn slot_dir(s: Slot) -> &'static str {
    match s {
        Slot::A => "/EFI/optimal/slot-a",
        Slot::B => "/EFI/optimal/slot-b",
    }
}

/// Where this boot's config comes from.
pub struct Chosen {
    /// Directories to try; with more than one (the recovery copies), the
    /// newest valid config at or above the floor wins.
    pub dirs: &'static [&'static str],
    /// For the console and the PCR 8 entry description.
    pub label: &'static str,
    /// None on a single-config volume.
    decided: Option<Decided>,
}

/// The slot decision behind a `Chosen`.
#[derive(Clone, Copy)]
struct Decided {
    /// The state the decision was made from.
    state: State,
    target: Target,
    /// None: the state could not be written.
    why: Option<Why>,
    written: Option<State>,
    /// The variable the next state goes to.
    next: Var,
}

impl Chosen {
    fn new(d: Decided) -> Chosen {
        let (dirs, label): (&'static [&'static str], _) = match d.target {
            Target::Slot(Slot::A) => (&SLOT_A, "slot A"),
            Target::Slot(Slot::B) => (&SLOT_B, "slot B"),
            Target::Recovery => (&RECOVERY_DIRS, "recovery"),
        };
        Chosen {
            dirs,
            label,
            decided: Some(d),
        }
    }

    /// What the kernel is told, given the index in `dirs` of the config
    /// that booted (only the recovery copies have more than one).
    pub fn booted(&self, dir_index: usize) -> lp::BootSlot {
        match &self.decided {
            None => lp::BootSlot::NONE,
            Some(d) => bootstate::booted(&d.state, d.target, d.why, d.written, dir_index),
        }
    }

    /// Every place this boot could boot from: the slots that can boot now,
    /// then the recovery copies. Empty on a single-config volume.
    pub fn places(&self) -> Vec<Place> {
        let mut out = Vec::new();
        let Some(d) = &self.decided else {
            return out;
        };
        for s in [Slot::A, Slot::B] {
            if bootstate::countable(&d.state, s, d.why.is_some()) {
                out.push(Place::Slot(s));
            }
        }
        out.extend([Place::Recovery(0), Place::Recovery(1)]);
        out
    }

    /// Boots `to` instead, writing the state first if `to` is on trial.
    /// None if that write fails: `to` cannot boot. `why` is `Newer` or
    /// `Unusable` (`bootstate::redirect` has what each does to the tries).
    pub fn redirect(&self, to: Place, why: Why) -> Option<Chosen> {
        let d = self.decided.as_ref()?;
        let stored = d.written.unwrap_or(d.state);
        let next = if d.written.is_some() {
            d.next.other()
        } else {
            d.next
        };
        let (state, target, written) = match to {
            Place::Recovery(_) => (stored, Target::Recovery, None),
            Place::Slot(s) => {
                let old = if why == Why::Newer { &d.state } else { &stored };
                let (from, write) = bootstate::redirect(old, stored.version, s)?;
                if let Some(w) = &write
                    && !write_var(next, &w.encode())
                {
                    println!(
                        "Slot: WARNING: the loader state could not be written; not booting slot {} on trial",
                        s.name()
                    );
                    return None;
                }
                (from, Target::Slot(s), write)
            }
        };
        report(&state, target, Some((why, written)));
        Some(Chosen::new(Decided {
            state,
            target,
            why: Some(why),
            written,
            next,
        }))
    }
}

impl Chosen {
    /// Whether the menu should offer safe mode although the config asks for
    /// no menu (`bootstate::after_failure`).
    pub fn after_failure(&self) -> bool {
        match &self.decided {
            Some(d) => match d.target {
                Target::Slot(s) => bootstate::after_failure(&d.state, s, d.why),
                Target::Recovery => false,
            },
            None => false,
        }
    }

    /// The person picked a safe-mode entry: gives back the try this boot
    /// used. If the write fails, the try stays used.
    pub fn safe_mode(&mut self) {
        let Some(d) = &mut self.decided else { return };
        let (Target::Slot(slot), Some(w)) = (d.target, &d.written) else {
            return;
        };
        let Some(back) = bootstate::give_back(w, slot) else {
            return;
        };
        let to = d.next.other();
        if write_var(to, &back.encode()) {
            (d.written, d.next) = (Some(back), to);
            println!(
                "Slot: safe mode uses no try; tries left A {} B {}; state version {}",
                back.tries[0], back.tries[1], back.version
            );
        } else {
            println!(
                "Slot: WARNING: the loader state could not be written; this safe-mode boot used a try"
            );
        }
    }
}

impl Chosen {
    /// The "commit SVN n" request this boot should settle. None without one,
    /// or on a resume from hibernation, which leaves it for the next normal
    /// boot.
    pub fn request(&self) -> Option<u64> {
        let d = self.decided.as_ref()?;
        let n = d.written.unwrap_or(d.state).commit_svn;
        (n != 0 && d.why != Some(Why::Resume)).then_some(n)
    }

    /// Clears the request. If the write fails it stays, and the next boot
    /// settles it again.
    pub fn clear_request(&mut self) {
        let Some(d) = &mut self.decided else { return };
        let to = if d.written.is_some() {
            d.next.other()
        } else {
            d.next
        };
        if let Some(s) = bootstate::clear_request(&d.written.unwrap_or(d.state))
            && write_var(to, &s.encode())
        {
            (d.written, d.next) = (Some(s), to);
        } else {
            println!(
                "Floor: WARNING: the loader state could not be written; the raise request stays"
            );
        }
    }
}

/// One directory that can hold a bootable config.
#[derive(Clone, Copy)]
pub enum Place {
    Slot(Slot),
    /// Index in `RECOVERY_DIRS`.
    Recovery(usize),
}

impl Place {
    pub fn dir(self) -> &'static str {
        match self {
            Place::Slot(s) => slot_dir(s),
            Place::Recovery(i) => RECOVERY_DIRS[i],
        }
    }
    /// Its index in the `dirs` of a `Chosen` that boots it.
    pub fn dir_index(self) -> usize {
        match self {
            Place::Slot(_) => 0,
            Place::Recovery(i) => i,
        }
    }
}

fn var_name(v: Var) -> &'static [u16; 18] {
    match v {
        Var::First => &VAR_FIRST,
        Var::Second => &VAR_SECOND,
    }
}

fn read_var(v: Var, buf: &mut [u8; bootstate::LEN]) -> bool {
    let mut size = buf.len();
    let mut attrs = 0u32;
    let s = (runtime_services().get_variable)(
        var_name(v).as_ptr(),
        &VENDOR_GUID,
        &mut attrs,
        &mut size,
        buf.as_mut_ptr() as *mut _,
    );
    // A variable with other attributes was not written by us: a runtime-only
    // or volatile copy could not survive the reboot the state is for.
    s == efi::SUCCESS && size == bootstate::LEN && attrs == ATTRS
}

fn write_var(v: Var, data: &[u8; bootstate::LEN]) -> bool {
    let s = (runtime_services().set_variable)(
        var_name(v).as_ptr(),
        &VENDOR_GUID,
        ATTRS,
        data.len(),
        data.as_ptr() as *const _,
    );
    s == efi::SUCCESS
}

static SLOT_A: [&str; 1] = ["/EFI/optimal/slot-a"];
static SLOT_B: [&str; 1] = ["/EFI/optimal/slot-b"];
static LEGACY: [&str; 1] = [LEGACY_DIR];

fn has_config(vol: &Volume, dir: &str) -> bool {
    let mut path = alloc::string::String::from(dir);
    path.push_str("/optimal-boot.conf");
    vol.exists(&path)
}

/// Picks this boot's slot, and writes the state change (one try used, or
/// the switch to the other slot) before anything else is read.
pub fn choose(vol: &Volume) -> Chosen {
    if !has_config(vol, slot_dir(Slot::A)) && !has_config(vol, slot_dir(Slot::B)) {
        return Chosen {
            dirs: &LEGACY,
            label: "single config, no boot counting",
            decided: None,
        };
    }
    let mut first = [0u8; bootstate::LEN];
    let mut second = [0u8; bootstate::LEN];
    let f = read_var(Var::First, &mut first);
    let s = read_var(Var::Second, &mut second);
    let (state, next) = bootstate::current(f.then_some(&first[..]), s.then_some(&second[..]));
    let d = bootstate::decide(&state);
    let decided = match d {
        Decision { write: Some(w), .. } if !write_var(next, &w.encode()) => {
            let t = bootstate::on_write_failed(&state);
            println!(
                "Slot: WARNING: the loader state could not be written; booting the last good slot, never one on trial"
            );
            report(&state, t, None);
            Decided {
                state,
                target: t,
                why: None,
                written: None,
                next,
            }
        }
        _ => {
            report(&state, d.target, Some((d.why, d.write)));
            Decided {
                state,
                target: d.target,
                why: Some(d.why),
                written: d.write,
                next,
            }
        }
    };
    Chosen::new(decided)
}

const VAR_FLOOR: [u16; 17] = ucs2::<17>("OptimalBootFloor");

/// The B2 floor variable (`core/src/floorvar.rs`), read whole with its
/// attributes; the rules for what counts are `floorvar::authority`.
pub fn read_floor_var(buf: &mut [u8; 64]) -> (u32, efi::Status, usize) {
    let mut size = buf.len();
    let mut attrs = 0u32;
    let s = (runtime_services().get_variable)(
        VAR_FLOOR.as_ptr(),
        &VENDOR_GUID,
        &mut attrs,
        &mut size,
        buf.as_mut_ptr() as *mut _,
    );
    (attrs, s, size)
}

/// Writes the floor variable, first deleting the one there if `replace`.
pub fn write_floor_var(floor: u64, replace: bool) -> bool {
    let set = |attrs: u32, data: &[u8]| {
        (runtime_services().set_variable)(
            VAR_FLOOR.as_ptr(),
            &VENDOR_GUID,
            attrs,
            data.len(),
            data.as_ptr() as *const _,
        )
    };
    if replace {
        // No attributes and no data delete a variable (UEFI 2.10, 8.2).
        set(0, &[]);
    }
    set(floorvar::ATTRS, &floorvar::encode(floor)) == efi::SUCCESS
}

/// The SRK name the loader state records (empty if none, or if neither
/// variable is valid). Read on every boot, single-config volumes included;
/// it only decides warnings, never the floor.
pub fn recorded_srk_name() -> ([u8; bootstate::MAX_SRK_NAME], usize) {
    let mut first = [0u8; bootstate::LEN];
    let mut second = [0u8; bootstate::LEN];
    let f = read_var(Var::First, &mut first);
    let s = read_var(Var::Second, &mut second);
    let (state, _) = bootstate::current(f.then_some(&first[..]), s.then_some(&second[..]));
    (state.srk_name, state.srk_name_len as usize)
}

fn report(old: &State, t: Target, how: Option<(Why, Option<State>)>) {
    let after = how.and_then(|h| h.1).unwrap_or(*old);
    let why = match how.map(|h| h.0) {
        None => "the state write failed",
        Some(Why::Good) => "marked good",
        Some(Why::Trial) => "on trial",
        Some(Why::Fallback) => "the active slot was bad or out of tries",
        Some(Why::Resume) => "resuming its hibernation image",
        Some(Why::BothFailed) => "both slots are bad or out of tries",
        Some(Why::VersionExhausted) => "the state version is exhausted",
        Some(Why::Newer) => "newer than the first choice, which is below the floor",
        Some(Why::Unusable) => "the first choice could not boot",
    };
    match t {
        Target::Slot(s) => println!(
            "Slot: {} ({why}; tries left A {} B {}; state version {})",
            s.name(),
            after.tries[0],
            after.tries[1],
            after.version
        ),
        Target::Recovery => println!("Slot: recovery ({why})"),
    }
}

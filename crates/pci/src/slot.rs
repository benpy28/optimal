//! Hotplug slots (PCI Express 6.0 sections 7.5.3.2 and 7.5.3.9 to
//! 7.5.3.11): has what is in a port's slot changed since boot?

use crate::caps::port_type;
use crate::scan::Function;

/// Changes the port remembers until they are cleared, in the slot status
/// register: Presence Detect Changed and Data Link Layer State Changed. A
/// device can't be swapped without its link going down.
pub const CHANGED: u16 = 0x0108;

/// The configuration dword with the slot control register in its lower half
/// and the slot status register in its upper one, for a port devices can be
/// plugged into while the machine runs: a root or switch downstream port
/// with a slot (Slot Implemented) that is Hot-Plug Capable. `read` reads the
/// port's configuration space.
pub fn hotplug(f: &Function, mut read: impl FnMut(u16) -> u32) -> Option<u16> {
    let e = f.express?;
    if !matches!(e.port_type, port_type::ROOT_PORT | port_type::DOWNSTREAM) {
        return None;
    }
    // The registers have to be inside the classic space, as the list is.
    let at = e.offset.checked_add(0x18).filter(|at| *at < 0x100)?;
    let (capability, slot) = (read(e.offset), read(e.offset + 0x14));
    let implemented = capability != u32::MAX && capability >> 16 & 1 << 8 != 0;
    let hotplug = slot != u32::MAX && slot & 1 << 6 != 0;
    (implemented && hotplug).then_some(at)
}

/// Is something else, or nothing, in the slot since its status was cleared?
/// `None` if the port itself does not answer.
pub fn changed(control_status: u32) -> Option<bool> {
    (control_status != u32::MAX).then_some((control_status >> 16) as u16 & CHANGED != 0)
}

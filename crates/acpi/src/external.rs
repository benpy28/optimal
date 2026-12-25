//! Does the firmware mark any PCI Express port as leading out of the case?
//!
//! It does that with a device property (`_DSD`) in the port's AML device:
//! "ExternalFacingPort" on a root port of a hierarchy the user can plug
//! into, and "usb4-host-interface" on a port tunnelled through USB4
//! (Microsoft, "ACPI Interface: Device Specific Data (_DSD) for PCIe Root
//! Ports", and "USB4 ACPI requirements"). Which port it is, only an AML
//! interpreter can say. But property names are string constants, so where
//! neither is in any AML table, no table there marks a port. (AML could put
//! a name together from parts, or load more tables; neither shows here.)

const MARKS: [&[u8]; 2] = [b"ExternalFacingPort", b"usb4-host-interface"];

/// Does this DSDT or SSDT hold one of the names?
pub fn marked(table: &[u8]) -> bool {
    MARKS
        .iter()
        .any(|name| table.windows(name.len()).any(|w| w == *name))
}

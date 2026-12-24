//! The common configuration header (PCI 3.0 section 6.1; bridges: PCI-to-PCI
//! Bridge Architecture 1.2 section 3.2), decoded from the dwords the kernel
//! reads. Offsets are byte offsets of the dword that holds each field.

/// Vendor ID (15:0) and device ID (31:16).
pub const ID: u16 = 0x00;
/// Command (15:0) and status (31:16).
pub const COMMAND_STATUS: u16 = 0x04;
/// Revision ID (7:0) and class code (31:8).
pub const CLASS: u16 = 0x08;
/// Cache line size, latency timer, header type (23:16), BIST.
pub const HEADER_TYPE: u16 = 0x0C;
/// Type 1 only: primary (7:0), secondary (15:8), subordinate (23:16) bus.
pub const BRIDGE_BUSES: u16 = 0x18;
/// Type 0 and 1: capabilities pointer (7:0).
pub const CAPS_POINTER: u16 = 0x34;
/// Type 2 (CardBus) keeps its capabilities pointer here instead.
pub const CARDBUS_CAPS_POINTER: u16 = 0x14;

/// Status bit 4 (dword bit 20): the function has a capability list.
const STATUS_CAP_LIST: u32 = 1 << 20;

/// The command register's bits the kernel uses (low half of the dword at
/// [`COMMAND_STATUS`]).
pub mod command {
    /// The function answers at its memory BARs.
    pub const MEMORY: u16 = 1 << 1;
    /// BME: the function may send requests of its own (DMA, MSIs); on a
    /// bridge, it passes requests up from the buses below.
    pub const BUS_MASTER: u16 = 1 << 2;
}

/// Vendor and device IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Id {
    pub vendor: u16,
    pub device: u16,
}

impl Id {
    /// The IDs in dword 0, or `None` when no function answers: a read of an
    /// absent function returns all ones (a master abort or an Unsupported
    /// Request), and FFFFh and 0 are not vendor IDs anyone is given, so a
    /// vendor of either means nothing is there.
    pub fn decode(dword: u32) -> Option<Id> {
        let vendor = dword as u16;
        if vendor == 0 || vendor == 0xFFFF {
            return None;
        }
        Some(Id {
            vendor,
            device: (dword >> 16) as u16,
        })
    }
}

/// Class code and revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Class {
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub revision: u8,
}

impl Class {
    pub fn decode(dword: u32) -> Class {
        Class {
            class: (dword >> 24) as u8,
            subclass: (dword >> 16) as u8,
            prog_if: (dword >> 8) as u8,
            revision: dword as u8,
        }
    }
}

impl Class {
    /// A USB host controller firmware can run a legacy keyboard on: serial
    /// bus controller, USB, with the UHCI, OHCI, EHCI or xHCI interface.
    /// (USB4 host routers and USB device-mode controllers are the same
    /// subclass with other interfaces.)
    pub fn is_usb_host(self) -> bool {
        (self.class, self.subclass) == (0x0C, 0x03)
            && matches!(self.prog_if, 0x00 | 0x10 | 0x20 | 0x30)
    }
    pub fn is_display(self) -> bool {
        self.class == 0x03
    }
}

/// Which header layout follows the common first 16 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Type 0: an endpoint (or host bridge).
    General,
    /// Type 1: a PCI-to-PCI bridge, root port or switch port.
    Bridge,
    /// Type 2: a CardBus bridge.
    CardBus,
    /// A reserved layout. Nothing past the common 16 bytes is read.
    Reserved(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderType {
    pub layout: Layout,
    /// Bit 7: the device has functions other than 0.
    pub multifunction: bool,
}

impl HeaderType {
    /// From the dword at [`HEADER_TYPE`].
    pub fn decode(dword: u32) -> HeaderType {
        let t = (dword >> 16) as u8;
        HeaderType {
            layout: match t & 0x7F {
                0 => Layout::General,
                1 => Layout::Bridge,
                2 => Layout::CardBus,
                n => Layout::Reserved(n),
            },
            multifunction: t & 0x80 != 0,
        }
    }
}

/// Where the capabilities pointer is for a function with this layout and
/// status, `None` if it has no capability list (status bit 4 clear, or a
/// reserved layout).
pub fn caps_pointer_at(layout: Layout, command_status: u32) -> Option<u16> {
    if command_status & STATUS_CAP_LIST == 0 {
        return None;
    }
    match layout {
        Layout::General | Layout::Bridge => Some(CAPS_POINTER),
        Layout::CardBus => Some(CARDBUS_CAPS_POINTER),
        Layout::Reserved(_) => None,
    }
}

/// A bridge's bus numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusNumbers {
    pub primary: u8,
    pub secondary: u8,
    pub subordinate: u8,
}

impl BusNumbers {
    /// From the dword at [`BRIDGE_BUSES`].
    pub fn decode(dword: u32) -> BusNumbers {
        BusNumbers {
            primary: dword as u8,
            secondary: (dword >> 8) as u8,
            subordinate: (dword >> 16) as u8,
        }
    }
}

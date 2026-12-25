//! The root table (VT-d specification 4.1, sections 9.1 and 9.2): 256
//! entries of 16 bytes, one per bus, each pointing to the bus's context
//! entries.
//!
//! An entry that is not present blocks every request from its bus and
//! records a fault, so a zeroed root table denies all DMA: no context
//! table is needed until a device is given memory.

use crate::page_field;

/// Bytes of a root table, a context table, and every table they lead to.
pub const TABLE_BYTES: u64 = 4096;

/// RTADDR.TTM: which format the tables have. It can't be changed while
/// translation is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 256 context entries of 16 bytes per bus.
    Legacy,
    /// 32-byte context entries in two tables per bus, and PASID tables
    /// below them.
    Scalable,
}

/// The root table address register's value for a root table at `phys`.
/// `None` if the register can't hold it.
pub fn root_register(phys: u64, mode: Mode) -> Option<u64> {
    let ttm = match mode {
        Mode::Legacy => 0,
        Mode::Scalable => 1 << 10,
    };
    Some(page_field(phys)? | ttm)
}

/// Where the root table address register points, and the tables' format:
/// `None` for the formats that have no root table the kernel can take over
/// (abort-DMA mode, and the reserved one).
pub fn read_root_register(v: u64) -> Option<(u64, Mode)> {
    let mode = match v >> 10 & 3 {
        0 => Mode::Legacy,
        1 => Mode::Scalable,
        _ => return None,
    };
    Some((v & !0xFFF, mode))
}

/// A bus with no context entries: all its DMA is blocked.
pub const ROOT_BLOCKED: [u64; 2] = [0, 0];

/// A legacy-mode root entry for a bus with its context table at `context`.
pub fn root_legacy(context: u64) -> Option<[u64; 2]> {
    Some([page_field(context)? | 1, 0])
}

/// A scalable-mode root entry: the tables for devices 0 to 15 and 16 to
/// 31. A half left out is not present, and its devices are blocked.
pub fn root_scalable(lower: Option<u64>, upper: Option<u64>) -> Option<[u64; 2]> {
    let half = |t: Option<u64>| match t {
        None => Some(0),
        Some(t) => Some(page_field(t)? | 1),
    };
    Some([half(lower)?, half(upper)?])
}

//! What the kernel asks the bootloader for (the Limine boot protocol,
//! `crate::limine`). The bootloader fills in the answers before it jumps to
//! `kmain`.

use crate::limine::{
    self, BaseRevision, BootloaderInfo, Cmdline, ExecutableAddress, Framebuffers, Hhdm, MemoryMap,
    Modules, PAGING_4_LEVEL, PagingMode, Request, Rsdp,
};

macro_rules! requests {
    ($($(#[$doc:meta])* $name:ident: $of:ty = $value:expr;)*) => {$(
        $(#[$doc])*
        #[used]
        #[unsafe(link_section = ".requests")]
        pub static $name: $of = $value;
    )*};
}

requests! {
    BASE_REVISION: BaseRevision = BaseRevision::new(3);
    BOOTLOADER_INFO: Request<BootloaderInfo> = Request::new([]);
    FRAMEBUFFER: Request<Framebuffers> = Request::new([]);
    MEMORY_MAP: Request<MemoryMap> = Request::new([]);
    CMDLINE: Request<Cmdline> = Request::new([]);
    HHDM: Request<Hhdm> = Request::new([]);
    EXECUTABLE_ADDRESS: Request<ExecutableAddress> = Request::new([]);
    /// Where the firmware's ACPI RSDP is (none on machines without ACPI).
    RSDP: Request<Rsdp> = Request::new([]);
    /// Files loaded beside the kernel. The only one it knows is the CPU
    /// microcode, marked by its string (crate::bootinfo).
    MODULES: Request<Modules> = Request::new([]);
    /// 4-level paging and nothing else: the kernel's page tables are
    /// 4-level until LA57 support lands.
    PAGING_MODE: Request<PagingMode, 3> = Request::new([PAGING_4_LEVEL; 3]);
}

#[used]
#[unsafe(link_section = ".requests_start_marker")]
static _START_MARKER: [u64; 4] = limine::START_MARKER;

#[used]
#[unsafe(link_section = ".requests_end_marker")]
static _END_MARKER: [u64; 2] = limine::END_MARKER;

/// The kernel command line from limine.conf, or "" if none.
pub fn cmdline() -> &'static str {
    CMDLINE
        .get()
        .and_then(|r| r.text().to_str().ok())
        .unwrap_or("")
}

/// Value of `key=value` on the command line, if present.
pub fn arg<'a>(cmdline: &'a str, key: &str) -> Option<&'a str> {
    cmdline
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix(key)?.strip_prefix('='))
}

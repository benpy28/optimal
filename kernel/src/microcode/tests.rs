//! The load path on a model CPU (QEMU's never takes an update), the copy
//! and its failure, and the MSR accesses that must survive a fault.

use alloc::vec;

use super::*;
use crate::ktest;
use crate::mm::frames;

const SIG: u32 = 0x00A0_0F11;

/// An AMD container for `SIG` with one patch, 2 pages and a bit long.
fn container(level: u32) -> Vec<u8> {
    let mut b = vec![0u8; 12 + 32];
    let put = |b: &mut Vec<u8>, at: usize, v: u32| {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    };
    put(&mut b, 0, 0x0041_4D44);
    put(&mut b, 8, 32);
    put(&mut b, 12, SIG);
    put(&mut b, 24, 0xA011);
    let p = b.len();
    b.resize(p + 8, 0);
    put(&mut b, p, 1);
    put(&mut b, p + 4, 9000);
    b.extend((0..9000u32).map(|i| (i * 13) as u8));
    put(&mut b, p + 8 + 4, level);
    put(&mut b, p + 8 + 12, 0);
    put(&mut b, p + 8 + 16, 0);
    put(&mut b, p + 8 + 20, 0);
    put(&mut b, p + 8 + 24, 0xA011);
    b
}

/// Takes whatever it is given through the real copy code, after checking
/// alignment and every byte at the address it would be handed.
struct Model {
    revision: u32,
    expect: Vec<u8>,
}

impl Processor for Model {
    fn revision(&mut self) -> Option<u32> {
        Some(self.revision)
    }
    fn load(&mut self, data: &[u8]) -> Result<(), LoadError> {
        with_aligned(data, 4096, |address| {
            assert!(address.is_multiple_of(4096));
            // SAFETY: with_aligned's address is good for data.len() bytes.
            let seen = unsafe { core::slice::from_raw_parts(address as *const u8, data.len()) };
            assert_eq!(seen, &self.expect[..]);
            self.revision = u32::from_le_bytes(seen[4..8].try_into().unwrap());
            Ok(())
        })
    }
}

ktest!(an_update_reaches_the_cpu_aligned_and_whole, {
    let blob = container(0x0A00_11D5);
    let mut m = Model {
        revision: 0x0A00_1100,
        expect: blob[12 + 32 + 8..].to_vec(),
    };
    let mut warnings = Vec::new();
    let free = frames::free_bytes();
    let cpu = Cpu::Amd { signature: SIG };
    let s = run(cpu, Some(&blob), &mut m, &mut warnings);
    assert_eq!(s, "AMD 00a00f11, revision 0xa001100 updated to 0xa0011d5");
    assert!(warnings.is_empty());
    let s = run(cpu, Some(&blob), &mut m, &mut warnings);
    assert_eq!(s, "AMD 00a00f11, revision 0xa0011d5 (nothing newer)");
    assert!(warnings.is_empty());
    drop(s);
    assert!(frames::free_bytes() >= free, "the copy leaked");
});

ktest!(no_memory_for_the_copy_is_reported, {
    let blob = container(0x0A00_11D5);
    let mut m = Model {
        revision: 1,
        expect: Vec::new(),
    };
    let mut warnings = Vec::with_capacity(4);
    let cpu = Cpu::Amd { signature: SIG };
    let r = {
        frames::fault::fail_every(1);
        let r = load::update(cpu, &blob, &mut m);
        frames::fault::fail_every(0);
        r.unwrap()
    };
    assert_eq!(r.action, Action::Failed(LoadError::NoMemory));
    assert_eq!(m.revision, 1);
    // And a CPU with no module says so without a warning.
    let s = run(cpu, None, &mut m, &mut warnings);
    assert_eq!(s, "AMD 00a00f11, revision 0x1 (no module)");
    assert!(warnings.is_empty());
});

ktest!(aligned_data_is_not_copied, {
    let phys = frames::alloc(0).unwrap();
    let at = frames::phys_to_virt(phys);
    // SAFETY: our own page; offset 48 is where Intel's data starts.
    let data = unsafe { core::slice::from_raw_parts((at + 48) as *const u8, 64) };
    let mut seen = 0;
    with_aligned(data, 16, |a| {
        seen = a;
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, at + 48);
    frames::free(phys, 0).unwrap();
});

ktest!(msr_faults_are_survived, {
    // IA32_PKRS holds 32 bits: writing bit 63 must fault, whether the CPU
    // has protection keys for supervisor pages or lacks the MSR.
    const IA32_PKRS: u32 = 0x6E1;
    // SAFETY: a write that always faults changes nothing.
    assert!(!unsafe { cpu::try_write_msr(IA32_PKRS, 1 << 63) });
    // And accesses that work still do.
    let efer = cpu::read_msr(cpu::MSR_EFER);
    assert_eq!(cpu::try_read_msr(cpu::MSR_EFER), Some(efer));
    // SAFETY: writes back the value it holds.
    assert!(unsafe { cpu::try_write_msr(cpu::MSR_EFER, efer) });
    assert_eq!(cpu::read_msr(cpu::MSR_EFER), efer);
});

ktest!(only_the_two_msr_instructions_are_recovered, {
    // QEMU's emulation reads unknown MSRs as 0 instead of faulting, so the
    // read side is checked by its code: the recovery addresses must be the
    // RDMSR (0F 32) and the WRMSR (0F 30) themselves, and nothing near them.
    let near = cpu::msr_recovery_points();
    for (at, code) in [(near[0], [0x0F, 0x32]), (near[1], [0x0F, 0x30])] {
        // SAFETY: the instructions are mapped, readable kernel text.
        assert_eq!(unsafe { *(at as *const [u8; 2]) }, code);
        assert!(cpu::msr_recovery(at).is_some());
        assert!(cpu::msr_recovery(at - 1).is_none());
        assert!(cpu::msr_recovery(at + 1).is_none());
        assert!(cpu::msr_recovery(at + 2).is_none());
    }
});

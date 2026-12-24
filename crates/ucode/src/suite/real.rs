//! The vendors' own releases, fetched and hash checked by
//! scripts/fetch-microcode.sh. Not in the repository, so these tests are
//! `ignore`d by default; CI runs them with `--ignored`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::string::String;
use std::vec::Vec;

use crate::blob::{Item, walk};
use crate::cpu::Cpu;
use crate::select::select;

fn dir() -> PathBuf {
    std::env::var_os("OPTIMAL_UCODE_DIR")
        .expect("set OPTIMAL_UCODE_DIR to scripts/fetch-microcode.sh's output")
        .into()
}

fn files(sub: &str) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<_> = std::fs::read_dir(dir().join(sub))
        .unwrap()
        .map(|e| e.unwrap())
        .map(|e| {
            let name = e.file_name().into_string().unwrap();
            (name, std::fs::read(e.path()).unwrap())
        })
        .collect();
    v.sort();
    assert!(!v.is_empty());
    v
}

/// Intel names each file family-model-stepping: each must hold an update
/// that this crate picks for exactly that processor.
#[test]
#[ignore = "needs the vendors' files (scripts/fetch-microcode.sh)"]
fn every_intel_file_serves_the_processor_it_is_named_for() {
    let all = files("intel");
    let mut served = 0;
    for (name, bytes) in &all {
        let p: Vec<u32> = name
            .split('-')
            .map(|x| u32::from_str_radix(x, 16).unwrap())
            .collect();
        let (f, m, s) = (p[0], p[1], p[2]);
        let base = f.min(0xF);
        let signature = (f - base) << 20 | (m >> 4) << 16 | base << 8 | (m & 0xF) << 4 | s;
        let picks: Vec<_> = (0..8)
            .map(|b| {
                select(
                    bytes,
                    Cpu::Intel {
                        signature,
                        platform: 1 << b,
                    },
                    0,
                )
            })
            .collect();
        for s in &picks {
            assert_eq!((s.damaged, s.unreadable), (0, None), "{name}");
        }
        if picks.iter().any(|s| s.best.is_some()) {
            served += 1;
        } else {
            // A Pentium II file with no processor flags: it matches no
            // platform bit, and no 64-bit processor.
            assert_eq!(name, "06-03-02");
        }
    }
    assert_eq!(served, all.len() - 1);
}

/// The blob the image carries: readable to the end, nothing for the Xeons
/// scripts/fetch-microcode.sh leaves out, and for every other 64-bit
/// CPU with a file of its own at least as good as that file.
#[test]
#[ignore = "needs the vendors' files (scripts/fetch-microcode.sh)"]
fn the_image_blob_serves_every_cpu_it_should() {
    let blob = std::fs::read(dir().join("microcode.bin")).unwrap();
    let mut updates = 0;
    let mut bytes_in = 0;
    let mut cpus = 0;
    let mut seen = std::collections::BTreeSet::new();
    for (name, bytes) in files("intel") {
        let p: Vec<u32> = name
            .split('-')
            .map(|x| u32::from_str_radix(x, 16).unwrap())
            .collect();
        let (f, m, s) = (p[0], p[1], p[2]);
        let xeon = [0x6A, 0x6C, 0x8F, 0xCF, 0xAD, 0xAE, 0xAF, 0xDD].contains(&m);
        if f == 6 && m < 0xF {
            continue;
        }
        if !(f == 6 && xeon) && seen.insert(bytes.clone()) {
            bytes_in += bytes.len();
            updates += walk(&bytes).count();
        }
        let base = f.min(0xF);
        let signature = (f - base) << 20 | (m >> 4) << 16 | base << 8 | (m & 0xF) << 4 | s;
        for b in 0..8 {
            let cpu = Cpu::Intel {
                signature,
                platform: 1 << b,
            };
            let own = select(&bytes, cpu, 0).best.map(|c| c.revision);
            let got = select(&blob, cpu, 0);
            assert_eq!((got.damaged, got.unreadable), (0, None), "{name}");
            let got = got.best.map(|c| c.revision);
            if f == 6 && xeon {
                assert_eq!(got, None, "{name} is left out");
                continue;
            }
            assert!(got >= own, "{name}: {got:x?} is older than {own:x?}");
            cpus += u32::from(got.is_some());
        }
    }
    for (_, bytes) in files("amd") {
        bytes_in += bytes.len();
        updates += walk(&bytes).count();
    }
    assert!(cpus > 100);
    assert_eq!(walk(&blob).count(), updates);
    assert_eq!(blob.len(), bytes_in);
}

/// Every patch AMD's README lists is found for the processor it names,
/// with the same level and the same minimum base, and nothing else is.
#[test]
#[ignore = "needs the vendors' files (scripts/fetch-microcode.sh)"]
fn amd_patches_are_exactly_the_readmes() {
    let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).unwrap();
    let readme = std::fs::read_to_string(dir().join("amd-README")).unwrap();
    // (signature, level) -> minimum base.
    let mut listed = BTreeMap::new();
    let mut last = None;
    for line in readme.lines() {
        // A patch's own line; the notes below name processors too.
        let patch_line = line.contains("Length=");
        let field = |k: &str| {
            line.split_whitespace()
                .filter(|_| patch_line)
                .find_map(|w| w.strip_prefix(k))
                .map(|v| hex(v.trim_end_matches(':')))
        };
        if let (Some(f), Some(m), Some(s), Some(p)) = (
            field("Family="),
            field("Model="),
            field("Stepping="),
            field("Patch="),
        ) {
            let sig = (f - 0xF) << 20 | (m >> 4) << 16 | 0xF00 | (m & 0xF) << 4 | s;
            listed.insert((sig, p), 0);
            last = Some((sig, p));
        } else if let Some((_, base)) = line.split_once("Minimum base ucode version for loading: ")
        {
            listed.insert(last.unwrap(), hex(base.trim()));
        }
    }
    assert!(listed.len() > 40 && listed.values().any(|&b| b != 0));

    let mut found = BTreeMap::new();
    for (name, bytes) in files("amd") {
        for item in walk(&bytes) {
            let Item::Amd(p) = item.unwrap_or_else(|e| panic!("{name}: {e:?}")) else {
                panic!("{name}: an Intel update");
            };
            for sig in listed.keys().map(|k| k.0) {
                match p.matches(sig) {
                    crate::intel::Match::No => {}
                    crate::intel::Match::Yes => {
                        found.insert((sig, p.revision()), p.base(sig));
                    }
                    d => panic!("{name}: {sig:#x} {d:?}"),
                }
            }
        }
    }
    assert_eq!(found, listed);
}

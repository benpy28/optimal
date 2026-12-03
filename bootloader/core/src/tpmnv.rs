//! Reading the TPM anti-rollback counter and its write-once base
//! (DESIGN.md item 2, part 2; boot.md "The anti-rollback counter" and
//! "TPM clear or redefinition").
//!
//! The loader only reads. It sends `TPM2_NV_ReadPublic` and `TPM2_NV_Read`
//! for two fixed NV handles and `TPM2_ReadPublic` for the SRK, through the
//! firmware's TCG2 `SubmitCommand`. This module builds those commands,
//! parses the responses strictly and turns what it read into a floor
//! [`Authority`]. Nothing here comes from a record root can write: the
//! handles and the attribute rules are compiled in, so a forged loader
//! state can never lower the floor (it can only change a warning).

use crate::sig;
use crate::svn::{Authority, NoAuthority};

/// The anti-rollback NV counter (owner range of the TCG handle registry,
/// 0x01800000 to 0x01BFFFFF).
pub const COUNTER_HANDLE: u32 = 0x01B0_0B00;
/// Its write-once base: an 8-byte ordinary index, big-endian.
pub const BASE_HANDLE: u32 = 0x01B0_0B01;
/// The storage root key's persistent handle (TCG provisioning guidance).
pub const SRK_HANDLE: u32 = 0x8100_0001;

const ST_NO_SESSIONS: u16 = 0x8001;
const ST_SESSIONS: u16 = 0x8002;
const CC_NV_READ: u32 = 0x0000_014e;
const CC_NV_READ_PUBLIC: u32 = 0x0000_0169;
const CC_READ_PUBLIC: u32 = 0x0000_0173;
const RS_PW: u32 = 0x4000_0009;
const ALG_SHA256: u16 = 0x000b;

// TPMA_NV bits (TPM 2.0 Part 2, 13.4).
pub const PPWRITE: u32 = 1 << 0;
pub const OWNERWRITE: u32 = 1 << 1;
pub const AUTHWRITE: u32 = 1 << 2;
pub const POLICYWRITE: u32 = 1 << 3;
pub const NT_COUNTER: u32 = 1 << 4;
pub const NT_MASK: u32 = 0xf << 4;
pub const POLICY_DELETE: u32 = 1 << 10;
pub const WRITELOCKED: u32 = 1 << 11;
pub const WRITEALL: u32 = 1 << 12;
pub const WRITEDEFINE: u32 = 1 << 13;
pub const WRITE_STCLEAR: u32 = 1 << 14;
pub const GLOBALLOCK: u32 = 1 << 15;
pub const PPREAD: u32 = 1 << 16;
pub const OWNERREAD: u32 = 1 << 17;
pub const AUTHREAD: u32 = 1 << 18;
pub const POLICYREAD: u32 = 1 << 19;
pub const NO_DA: u32 = 1 << 25;
pub const ORDERLY: u32 = 1 << 26;
pub const CLEAR_STCLEAR: u32 = 1 << 27;
pub const READLOCKED: u32 = 1 << 28;
pub const WRITTEN: u32 = 1 << 29;
pub const PLATFORMCREATE: u32 = 1 << 30;
pub const READ_STCLEAR: u32 = 1 << 31;

/// Bits that may be set or clear on either index; every other bit must
/// equal the index's `required` set exactly.
pub const OPTIONAL: u32 = OWNERWRITE | OWNERREAD | POLICYWRITE | POLICYREAD | POLICY_DELETE;
/// The counter: a counter type (`NT_COUNTER`), written, readable with an
/// empty password and outside dictionary-attack protection (so a lockout
/// cannot hide the floor). Not orderly (an orderly counter's value can
/// jump forward at a TPM reset), not platform-created, no empty-password
/// writes (`AUTHWRITE` would let anyone raise the floor).
pub const COUNTER_REQUIRED: u32 = NT_COUNTER | WRITTEN | AUTHREAD | NO_DA;
/// The base: an ordinary index, written whole once and locked until it is
/// undefined (`WRITEDEFINE` + `WRITELOCKED`).
pub const BASE_REQUIRED: u32 = WRITTEN | WRITEALL | WRITEDEFINE | WRITELOCKED | AUTHREAD | NO_DA;

/// Response codes that ask the caller to send the command again.
const RC_RETRY: u32 = 0x922;
const RC_YIELDED: u32 = 0x908;
const RC_TESTING: u32 = 0x90a;

pub fn is_retry(rc: u32) -> bool {
    matches!(rc, RC_RETRY | RC_YIELDED | RC_TESTING)
}

/// A format-1 `TPM_RC_HANDLE` (the handle does not exist), whichever
/// handle number the TPM attached.
pub fn is_missing_handle(rc: u32) -> bool {
    rc & 0x80 != 0 && rc & 0x3f == 0x0b
}

pub fn nv_read_public_cmd(handle: u32) -> [u8; 14] {
    no_session_cmd(CC_NV_READ_PUBLIC, handle)
}

pub fn read_public_cmd(handle: u32) -> [u8; 14] {
    no_session_cmd(CC_READ_PUBLIC, handle)
}

fn no_session_cmd(cc: u32, handle: u32) -> [u8; 14] {
    let mut c = [0u8; 14];
    c[0..2].copy_from_slice(&ST_NO_SESSIONS.to_be_bytes());
    c[2..6].copy_from_slice(&14u32.to_be_bytes());
    c[6..10].copy_from_slice(&cc.to_be_bytes());
    c[10..14].copy_from_slice(&handle.to_be_bytes());
    c
}

/// `TPM2_NV_Read` of 8 bytes at offset 0, authorised by the index itself
/// (`TPMA_NV_AUTHREAD`) with an empty password session.
pub fn nv_read_cmd(handle: u32) -> [u8; 35] {
    let mut c = [0u8; 35];
    c[0..2].copy_from_slice(&ST_SESSIONS.to_be_bytes());
    c[2..6].copy_from_slice(&35u32.to_be_bytes());
    c[6..10].copy_from_slice(&CC_NV_READ.to_be_bytes());
    c[10..14].copy_from_slice(&handle.to_be_bytes()); // authHandle
    c[14..18].copy_from_slice(&handle.to_be_bytes()); // nvIndex
    c[18..22].copy_from_slice(&9u32.to_be_bytes()); // authorization size
    c[22..26].copy_from_slice(&RS_PW.to_be_bytes());
    // nonce size 0 (26..28), session attributes 0 (28), hmac size 0 (29..31)
    c[31..33].copy_from_slice(&8u16.to_be_bytes()); // size
    // offset 0 (33..35)
    c
}

/// How a command went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The TPM answered with this response code.
    Rc(u32),
    /// The response did not have the shape the command defines.
    Malformed,
}

struct Rd<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Fail> {
        let end = self.o.checked_add(n).ok_or(Fail::Malformed)?;
        let s = self.b.get(self.o..end).ok_or(Fail::Malformed)?;
        self.o = end;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16, Fail> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, Fail> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn sized(&mut self) -> Result<&'a [u8], Fail> {
        let n = self.u16()? as usize;
        self.take(n)
    }
    fn done(&self) -> Result<(), Fail> {
        if self.o == self.b.len() {
            Ok(())
        } else {
            Err(Fail::Malformed)
        }
    }
}

/// Checks the response header and returns a reader past it, holding
/// exactly the `responseSize` bytes the header claims.
fn header(rsp: &[u8], tag: u16) -> Result<Rd<'_>, Fail> {
    let mut r = Rd { b: rsp, o: 0 };
    let t = r.u16()?;
    let size = r.u32()? as usize;
    let rc = r.u32()?;
    if size < 10 || size > rsp.len() {
        return Err(Fail::Malformed);
    }
    if rc != 0 {
        // An error response is a bare header with TPM_ST_NO_SESSIONS.
        return if size == 10 && t == ST_NO_SESSIONS {
            Err(Fail::Rc(rc))
        } else {
            Err(Fail::Malformed)
        };
    }
    if t != tag {
        return Err(Fail::Malformed);
    }
    Ok(Rd {
        b: &rsp[..size],
        o: 10,
    })
}

/// An NV index's public area, as `TPM2_NV_ReadPublic` returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NvPublic {
    pub index: u32,
    pub name_alg: u16,
    pub attributes: u32,
    pub data_size: u16,
    /// The TPM's name for the index matched the one computed from the
    /// public area (nameAlg || SHA-256(TPMS_NV_PUBLIC)).
    pub name_ok: bool,
}

pub fn parse_nv_read_public(rsp: &[u8]) -> Result<NvPublic, Fail> {
    let mut r = header(rsp, ST_NO_SESSIONS)?;
    let public = r.sized()?;
    let name = r.sized()?;
    r.done()?;
    let mut p = Rd { b: public, o: 0 };
    let index = p.u32()?;
    let name_alg = p.u16()?;
    let attributes = p.u32()?;
    let _policy = p.sized()?;
    let data_size = p.u16()?;
    p.done()?;
    let name_ok = name_alg == ALG_SHA256
        && name.len() == 34
        && name[..2] == ALG_SHA256.to_be_bytes()
        && name[2..] == sig::sha256(public);
    Ok(NvPublic {
        index,
        name_alg,
        attributes,
        data_size,
        name_ok,
    })
}

/// The 8-byte value of `TPM2_NV_Read`, big-endian (an NV counter is a
/// big-endian UINT64; the base is written the same way, as
/// `TPM2_PolicyNV` compares big-endian).
pub fn parse_nv_read(rsp: &[u8]) -> Result<u64, Fail> {
    let mut r = header(rsp, ST_SESSIONS)?;
    let param_size = r.u32()? as usize;
    let params = r.take(param_size)?;
    // The password session's response: empty nonce, attributes, empty hmac.
    let nonce = r.sized()?;
    let _attrs = r.take(1)?;
    let hmac = r.sized()?;
    r.done()?;
    if !nonce.is_empty() || !hmac.is_empty() {
        return Err(Fail::Malformed);
    }
    let mut p = Rd { b: params, o: 0 };
    let data = p.sized()?;
    p.done()?;
    let data: [u8; 8] = data.try_into().map_err(|_| Fail::Malformed)?;
    Ok(u64::from_be_bytes(data))
}

/// The object's name from `TPM2_ReadPublic` (the second of its three
/// TPM2B fields), copied into `out`; returns its length.
pub fn parse_read_public_name(rsp: &[u8], out: &mut [u8; 66]) -> Result<usize, Fail> {
    let mut r = header(rsp, ST_NO_SESSIONS)?;
    let _public = r.sized()?;
    let name = r.sized()?;
    let _qualified = r.sized()?;
    r.done()?;
    if name.is_empty() || name.len() > out.len() {
        return Err(Fail::Malformed);
    }
    out[..name.len()].copy_from_slice(name);
    Ok(name.len())
}

/// Whether a public area is exactly what Optimal defines at `handle`.
pub fn public_ok(p: &NvPublic, handle: u32, required: u32) -> bool {
    p.index == handle
        && p.name_alg == ALG_SHA256
        && p.name_ok
        && p.data_size == 8
        && p.attributes & !OPTIONAL == required
}

/// What reading one index gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Index {
    /// `TPM_RC_HANDLE`: nothing is defined there.
    Missing,
    /// The public area and, if the read worked, the value.
    Present(NvPublic, Result<u64, Fail>),
    /// `TPM2_NV_ReadPublic` failed some other way.
    Failed,
}

/// The floor authority from the counter and the base. `recorded` says
/// whether the loader state records an SRK name, which only an Optimal
/// system that set up its TPM writes; it can turn "not set up yet" into
/// "cleared" (both use the newest-config rule, so a forged record changes
/// only the warning, never the floor).
pub fn authority(tpm_present: bool, counter: Index, base: Index, recorded: bool) -> Authority {
    let gone = if recorded {
        NoAuthority::TpmCleared
    } else {
        NoAuthority::NotSetUp
    };
    if !tpm_present {
        return Authority::None(gone);
    }
    match (counter, base) {
        (Index::Missing, Index::Missing) => Authority::None(gone),
        (Index::Failed, _) | (_, Index::Failed) => Authority::None(NoAuthority::TpmUnreadable),
        (Index::Present(c, Ok(cv)), Index::Present(b, Ok(bv)))
            if public_ok(&c, COUNTER_HANDLE, COUNTER_REQUIRED)
                && public_ok(&b, BASE_HANDLE, BASE_REQUIRED) =>
        {
            Authority::TpmCounter {
                counter: cv,
                base: bv,
            }
        }
        // One missing, a wrong attribute or size, or an unreadable value:
        // not what Optimal defines, so the TPM was cleared and redefined,
        // tampered with, or its setup never finished.
        _ => Authority::None(NoAuthority::TpmCleared),
    }
}

/// What the SRK check found. It never changes the floor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrkCheck {
    /// No SRK name recorded: nothing to compare.
    NotRecorded,
    Matches,
    /// Missing, unreadable or a different name: a clear, or a forged
    /// record. Reported as a warning.
    Differs,
}

pub fn srk_check(recorded: &[u8], read: Option<&[u8]>) -> SrkCheck {
    if recorded.is_empty() {
        SrkCheck::NotRecorded
    } else if read.is_some_and(|r| sig::ct_eq(r, recorded)) {
        SrkCheck::Matches
    } else {
        SrkCheck::Differs
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::fuzzkit;
    use std::vec::Vec;

    fn hex(s: &str) -> Vec<u8> {
        let s: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        s.chunks(2)
            .map(|c| u8::from_str_radix(core::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn commands_hand_worked() {
        // tag 8001, size 14, TPM_CC_NV_ReadPublic 0x169, handle.
        assert_eq!(
            nv_read_public_cmd(COUNTER_HANDLE).to_vec(),
            hex("8001 0000000e 00000169 01b00b00")
        );
        assert_eq!(
            read_public_cmd(SRK_HANDLE).to_vec(),
            hex("8001 0000000e 00000173 81000001")
        );
        // tag 8002, size 35, TPM_CC_NV_Read 0x14e, authHandle = nvIndex,
        // auth area 9 bytes: TPM_RS_PW, empty nonce, attrs 0, empty hmac;
        // size 8, offset 0.
        assert_eq!(
            nv_read_cmd(BASE_HANDLE).to_vec(),
            hex(
                "8002 00000023 0000014e 01b00b01 01b00b01 00000009 40000009 0000 00 0000 0008 0000"
            )
        );
    }

    /// TPMS_NV_PUBLIC for `handle` with empty authPolicy and size 8.
    fn public(handle: u32, attrs: u32) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&handle.to_be_bytes());
        p.extend_from_slice(&ALG_SHA256.to_be_bytes());
        p.extend_from_slice(&attrs.to_be_bytes());
        p.extend_from_slice(&0u16.to_be_bytes());
        p.extend_from_slice(&8u16.to_be_bytes());
        p
    }

    fn read_public_rsp(public: &[u8], name: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(public.len() as u16).to_be_bytes());
        body.extend_from_slice(public);
        body.extend_from_slice(&(name.len() as u16).to_be_bytes());
        body.extend_from_slice(name);
        let mut r = Vec::new();
        r.extend_from_slice(&ST_NO_SESSIONS.to_be_bytes());
        r.extend_from_slice(&(10 + body.len() as u32).to_be_bytes());
        r.extend_from_slice(&0u32.to_be_bytes());
        r.extend_from_slice(&body);
        r
    }

    fn name_of(public: &[u8]) -> Vec<u8> {
        let mut n = ALG_SHA256.to_be_bytes().to_vec();
        n.extend_from_slice(&sig::sha256(public));
        n
    }

    #[test]
    fn nv_read_public_hand_worked() {
        // Attributes: WRITTEN (1<<29) | NO_DA (1<<25) |
        // AUTHREAD (1<<18) | OWNERREAD (1<<17) | NT_COUNTER (1<<4) |
        // OWNERWRITE (1<<1) = 0x20000000 + 0x02000000 + 0x40000 + 0x20000
        // + 0x10 + 0x2 = 0x22060012.
        assert_eq!(COUNTER_REQUIRED | OWNERREAD | OWNERWRITE, 0x2206_0012);
        let p = public(COUNTER_HANDLE, 0x2206_0012);
        let rsp = read_public_rsp(&p, &name_of(&p));
        let got = parse_nv_read_public(&rsp).unwrap();
        assert_eq!(
            got,
            NvPublic {
                index: COUNTER_HANDLE,
                name_alg: ALG_SHA256,
                attributes: 0x2206_0012,
                data_size: 8,
                name_ok: true,
            }
        );
        assert!(public_ok(&got, COUNTER_HANDLE, COUNTER_REQUIRED));
        assert!(!public_ok(&got, BASE_HANDLE, COUNTER_REQUIRED));
        assert!(!public_ok(&got, COUNTER_HANDLE, BASE_REQUIRED));
        // A name that is not the hash of this public area.
        let mut bad = name_of(&p);
        bad[33] ^= 1;
        let got = parse_nv_read_public(&read_public_rsp(&p, &bad)).unwrap();
        assert!(!got.name_ok && !public_ok(&got, COUNTER_HANDLE, COUNTER_REQUIRED));
        // Bytes past responseSize are not part of the response (the loader
        // hands over its whole buffer)...
        let mut t = rsp.clone();
        t.push(0);
        assert_eq!(parse_nv_read_public(&t), parse_nv_read_public(&rsp));
        assert!(parse_nv_read_public(&t).is_ok());
        // ...but an extra byte inside it is malformed. So are a short
        // header and a size field past the buffer.
        let n = t.len() as u32;
        t[2..6].copy_from_slice(&n.to_be_bytes());
        assert_eq!(parse_nv_read_public(&t), Err(Fail::Malformed));
        assert_eq!(parse_nv_read_public(&rsp[..9]), Err(Fail::Malformed));
        assert_eq!(
            parse_nv_read_public(&rsp[..rsp.len() - 1]),
            Err(Fail::Malformed)
        );
        // TPM_RC_HANDLE + TPM_RC_1 (0x18b): nothing defined.
        let e = hex("8001 0000000a 0000018b");
        assert_eq!(parse_nv_read_public(&e), Err(Fail::Rc(0x18b)));
        assert!(is_missing_handle(0x18b) && is_missing_handle(0x98b));
        assert!(!is_missing_handle(0x0b) && !is_missing_handle(0x184));
        // An error code with a body is not a TPM response.
        assert_eq!(
            parse_nv_read_public(&hex("8001 0000000b 0000018b 00")),
            Err(Fail::Malformed)
        );
    }

    #[test]
    fn base_attributes_hand_worked() {
        // WRITTEN 0x20000000 | NO_DA 0x02000000 | AUTHREAD 0x40000 |
        // WRITEDEFINE 0x2000 | WRITEALL 0x1000 | WRITELOCKED 0x800 = 0x22043800.
        assert_eq!(BASE_REQUIRED, 0x2204_3800);
        let ok = |a| {
            let p = public(BASE_HANDLE, a);
            public_ok(
                &parse_nv_read_public(&read_public_rsp(&p, &name_of(&p))).unwrap(),
                BASE_HANDLE,
                BASE_REQUIRED,
            )
        };
        assert!(ok(BASE_REQUIRED));
        assert!(ok(BASE_REQUIRED | OPTIONAL));
        for bit in [WRITELOCKED, WRITEDEFINE, WRITEALL, WRITTEN, AUTHREAD, NO_DA] {
            assert!(!ok(BASE_REQUIRED & !bit), "{bit:#x} missing");
        }
        for bit in [
            PPWRITE,
            AUTHWRITE,
            NT_COUNTER,
            WRITE_STCLEAR,
            GLOBALLOCK,
            PPREAD,
            ORDERLY,
            CLEAR_STCLEAR,
            READLOCKED,
            PLATFORMCREATE,
            READ_STCLEAR,
        ] {
            assert!(!ok(BASE_REQUIRED | bit), "{bit:#x} extra");
        }
    }

    #[test]
    fn nv_read_hand_worked() {
        // tag 8002, size 10+4+2+8+5 = 29, rc 0, parameterSize 10,
        // TPM2B size 8 and 1,000,007 = 0xf4247, then the password
        // session response: nonce 0, attrs 01, hmac 0.
        let r = hex("8002 0000001d 00000000 0000000a 0008 00000000000f4247 0000 01 0000");
        assert_eq!(parse_nv_read(&r), Ok(1_000_007));
        // Wrong data size.
        let r = hex("8002 0000001c 00000000 00000009 0007 000000000f4247 0000 01 0000");
        assert_eq!(parse_nv_read(&r), Err(Fail::Malformed));
        // Missing session response.
        let r = hex("8002 00000018 00000000 0000000a 0008 00000000000f4247");
        assert_eq!(parse_nv_read(&r), Err(Fail::Malformed));
        // TPM_RC_NV_UNINITIALIZED (0x14a).
        assert_eq!(
            parse_nv_read(&hex("8001 0000000a 0000014a")),
            Err(Fail::Rc(0x14a))
        );
    }

    #[test]
    fn read_public_name_hand_worked() {
        // outPublic (3 bytes), name (34), qualifiedName (2).
        let mut body = hex("0003 aabbcc 0022 000b");
        body.extend_from_slice(&[7u8; 32]);
        body.extend_from_slice(&hex("0002 0102"));
        let mut r = hex("8001");
        r.extend_from_slice(&(10 + body.len() as u32).to_be_bytes());
        r.extend_from_slice(&[0; 4]);
        r.extend_from_slice(&body);
        let mut out = [0u8; 66];
        assert_eq!(parse_read_public_name(&r, &mut out), Ok(34));
        assert_eq!(&out[..2], &[0, 0x0b]);
        assert_eq!(&out[2..34], &[7u8; 32]);
    }

    fn present(handle: u32, attrs: u32, v: u64) -> Index {
        let p = public(handle, attrs);
        Index::Present(
            parse_nv_read_public(&read_public_rsp(&p, &name_of(&p))).unwrap(),
            Ok(v),
        )
    }

    #[test]
    fn authority_hand_worked() {
        use Authority as A;
        use NoAuthority as N;
        let c = present(COUNTER_HANDLE, COUNTER_REQUIRED, 1_000_007);
        let b = present(BASE_HANDLE, BASE_REQUIRED, 1_000_000);
        assert_eq!(
            authority(true, c, b, false),
            A::TpmCounter {
                counter: 1_000_007,
                base: 1_000_000
            }
        );
        // The record never changes a good counter's answer.
        assert_eq!(authority(true, c, b, true), authority(true, c, b, false));
        // Nothing defined: not set up, or cleared if the record says
        // Optimal had set the TPM up.
        let m = Index::Missing;
        assert_eq!(authority(true, m, m, false), A::None(N::NotSetUp));
        assert_eq!(authority(true, m, m, true), A::None(N::TpmCleared));
        assert_eq!(authority(false, c, b, false), A::None(N::NotSetUp));
        assert_eq!(authority(false, c, b, true), A::None(N::TpmCleared));
        // Half there, or redefined without the lock, or swapped handles.
        assert_eq!(authority(true, c, m, false), A::None(N::TpmCleared));
        assert_eq!(authority(true, m, b, false), A::None(N::TpmCleared));
        let unlocked = present(BASE_HANDLE, BASE_REQUIRED & !WRITELOCKED, 1_000_000);
        assert_eq!(authority(true, c, unlocked, false), A::None(N::TpmCleared));
        assert_eq!(authority(true, b, c, false), A::None(N::TpmCleared));
        // A value that could not be read.
        let Index::Present(cp, _) = c else { panic!() };
        let unread = Index::Present(cp, Err(Fail::Rc(0x14a)));
        assert_eq!(authority(true, unread, b, false), A::None(N::TpmCleared));
        // A TPM that fails the public read.
        assert_eq!(
            authority(true, Index::Failed, b, false),
            A::None(N::TpmUnreadable)
        );
    }

    #[test]
    fn srk_check_hand_worked() {
        assert_eq!(srk_check(&[], None), SrkCheck::NotRecorded);
        assert_eq!(srk_check(&[], Some(&[1, 2])), SrkCheck::NotRecorded);
        assert_eq!(srk_check(&[1, 2], Some(&[1, 2])), SrkCheck::Matches);
        assert_eq!(srk_check(&[1, 2], Some(&[1, 3])), SrkCheck::Differs);
        assert_eq!(srk_check(&[1, 2], Some(&[1, 2, 3])), SrkCheck::Differs);
        assert_eq!(srk_check(&[1, 2], None), SrkCheck::Differs);
    }

    #[test]
    fn fuzz_parsers_never_panic_and_round_trip() {
        fuzzkit::run("tpmnv-parse", 0x7a11, |rng| {
            let attrs = rng.next() as u32;
            let handle = rng.next() as u32;
            let p = public(handle, attrs);
            let mut rsp = read_public_rsp(&p, &name_of(&p));
            let got = parse_nv_read_public(&rsp).unwrap();
            assert_eq!(
                (got.index, got.attributes, got.name_ok),
                (handle, attrs, true)
            );
            // Model of the attribute rule.
            let want = attrs & !OPTIONAL == COUNTER_REQUIRED && handle == COUNTER_HANDLE;
            assert_eq!(public_ok(&got, COUNTER_HANDLE, COUNTER_REQUIRED), want);
            // Damage: flip, cut or grow; parsers must not panic, and any
            // response they accept must be self-consistent.
            for _ in 0..1 + rng.below(4) {
                match rng.below(3) {
                    0 if !rsp.is_empty() => {
                        let i = rng.below(rsp.len() as u64) as usize;
                        rsp[i] ^= 1 << rng.below(8);
                    }
                    1 => rsp.truncate(rng.below(rsp.len() as u64 + 1) as usize),
                    _ => rsp.push(rng.next() as u8),
                }
            }
            if let Ok(q) = parse_nv_read_public(&rsp)
                && q.name_ok
            {
                assert_eq!(q.name_alg, ALG_SHA256);
            }
            let _ = parse_nv_read(&rsp);
            let mut out = [0u8; 66];
            let _ = parse_read_public_name(&rsp, &mut out);
            // NV_Read round trip.
            let v = rng.next();
            let mut r = hex("8002 0000001d 00000000 0000000a 0008");
            r.extend_from_slice(&v.to_be_bytes());
            r.extend_from_slice(&hex("0000 01 0000"));
            assert_eq!(parse_nv_read(&r), Ok(v));
        });
    }
}

//! Embeds the trusted config-signing public key(s) and the security version
//! numbers into the loader (shared with the BIOS stage:
//! ../build-support/keys.rs and ../build-support/svn.rs).
#[path = "../build-support/keys.rs"]
mod keys;
#[path = "../build-support/svn.rs"]
mod svn;

fn main() {
    keys::write_trusted_keys();
    svn::write_svns();
}

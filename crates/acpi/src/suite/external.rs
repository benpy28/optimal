use crate::external::marked;

#[test]
fn property_names() {
    // Package (2) {"ExternalFacingPort", 1}: PackageOp, length, 2
    // elements, StringPrefix, the name, 0, OneOp.
    let mut aml = b"DSDT\x12\x17\x02\x0DExternalFacingPort\0\x01".to_vec();
    assert!(marked(&aml));
    let at = aml.len() - 3;
    aml[at] = b'T';
    assert!(!marked(&aml));
    assert!(marked(b"\x0Dusb4-host-interface"));
    assert!(!marked(b"\x0Dusb4-host-interfac"));
    assert!(!marked(b""));
}

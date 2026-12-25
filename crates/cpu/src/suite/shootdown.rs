use crate::shootdown::*;

#[test]
fn a_request_is_answered_once() {
    let (r, a, b) = (Request::new(), Answered::new(), Answered::new());
    // Nothing asked yet.
    r.answer(&a, |_, _| panic!("nothing to flush"));
    let n = r.ask(0x1000, 3);
    assert!(!r.answered(&a, n));
    let mut got = Vec::new();
    r.answer(&a, |s, p| got.push((s, p)));
    r.answer(&a, |s, p| got.push((s, p)));
    assert_eq!(got, [(0x1000, 3)]);
    assert!(r.answered(&a, n));
    assert!(!r.answered(&b, n));
    r.answer(&b, |s, p| got.push((s, p)));
    assert!(r.answered(&b, n));

    let m = r.ask(0x5000, 1);
    assert!(m > n);
    assert!(!r.answered(&a, m) && r.answered(&a, n));
    r.answer(&a, |s, p| got.push((s, p)));
    assert_eq!(got.last(), Some(&(0x5000, 1)));
}

#[test]
fn who_joins_owes_nothing() {
    let (r, a) = (Request::new(), Answered::new());
    let n = r.ask(0x1000, 1);
    assert!(!r.answered(&a, n));
    r.join(&a);
    assert!(r.answered(&a, n));
    r.answer(&a, |_, _| panic!("nothing to flush"));
    let m = r.ask(0x2000, 1);
    assert!(!r.answered(&a, m));
}

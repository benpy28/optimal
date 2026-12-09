//! The B+tree's per-node steps as pure functions (no I/O, no store), so
//! Kani can prove the node invariants in `tree.rs` hold after insert,
//! split, remove and merge. `tree.rs` calls these and nothing else to
//! change a node's keys. Keys and values are generic: the tree uses its
//! `Key` (a total order, derived) with `Vec<u8>` values and `Child`
//! pointers. The functions only compare keys, so the proofs use `u8` keys
//! and value lengths as stand-ins: a property that holds for every
//! arrangement of up to a few `u8` keys holds for any total order.

use super::{LEAF_OVERHEAD, NODE_CAP};
use alloc::vec::Vec;

/// Inserts `key` into strictly increasing `items`, or replaces its value.
/// Returns the old value.
pub(crate) fn leaf_put<K: Ord, V>(items: &mut Vec<(K, V)>, key: K, val: V) -> Option<V> {
    match items.binary_search_by(|(k, _)| k.cmp(&key)) {
        Ok(i) => Some(core::mem::replace(&mut items[i].1, val)),
        Err(i) => {
            items.insert(i, (key, val));
            None
        }
    }
}

/// Removes `key` from strictly increasing `items`, if present.
pub(crate) fn leaf_take<K: Ord, V>(items: &mut Vec<(K, V)>, key: &K) -> Option<(K, V)> {
    match items.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(i) => Some(items.remove(i)),
        Err(_) => None,
    }
}

/// Index of the child whose range holds `key`: the last child whose
/// separator is <= `key`, or child 0 when `key` is below every separator.
pub(crate) fn child_index<K: Ord, C>(kids: &[(K, C)], key: &K) -> usize {
    match kids.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(i) => i,
        Err(0) => 0,
        Err(i) => i - 1,
    }
}

/// The child to insert `key` under. A key below every separator goes to
/// child 0, whose separator is lowered to it so it stays <= every key
/// under that child.
pub(crate) fn route_insert<K: Ord + Copy, C>(kids: &mut [(K, C)], key: &K) -> usize {
    let i = child_index(kids, key);
    if *key < kids[i].0 {
        kids[i].0 = *key;
    }
    i
}

/// Size of a leaf item whose value is `len` bytes.
pub(crate) const fn leaf_item(len: usize) -> usize {
    LEAF_OVERHEAD + len
}

/// One step of [`leaf_split_at`]: split before item `i` (size `s`) when
/// the items before it (`acc` bytes) are at least half of `total`, or
/// when taking item `i` would overflow the left node.
pub(crate) fn split_before(i: usize, acc: usize, s: usize, total: usize) -> bool {
    i > 0 && acc + s > total / 2 && (acc + s > NODE_CAP || acc * 2 >= total.saturating_sub(s))
}

/// Where to split an overfull leaf of `n` items of sizes `size(0..n)`:
/// the first `k` items stay, the rest move to a new right node. Splits by
/// bytes so both halves fit. Needs `n >= 2`.
pub(crate) fn leaf_split_at(n: usize, size: impl Fn(usize) -> usize) -> usize {
    let total: usize = (0..n).map(&size).sum();
    let mut acc = 0;
    let mut k = 0;
    for i in 0..n {
        let s = size(i);
        if split_before(i, acc, s, total) {
            k = i;
            break;
        }
        acc += s;
        k = i + 1;
    }
    k.clamp(1, n - 1)
}

/// Where to split an overfull internal node of `n` children: by count.
pub(crate) const fn kids_split_at(n: usize) -> usize {
    n / 2
}

/// After child `i` split, `right` (whose smallest key is `right_min`) goes
/// in as child `i + 1`.
pub(crate) fn add_split_child<K, C>(kids: &mut Vec<(K, C)>, i: usize, right_min: K, right: C) {
    kids.insert(i + 1, (right_min, right));
}

/// The pair `(l, r)` of adjacent children to merge when child `i` is
/// underfull: its right neighbour, or its left one if it is last. Needs
/// at least two children.
pub(crate) fn merge_pair(n: usize, i: usize) -> (usize, usize) {
    if i + 1 < n { (i, i + 1) } else { (i - 1, i) }
}

/// Kani proofs (`cargo kani`, CI job "proofs" in fs.yml): the node
/// invariants listed at the top of `tree.rs` (keys strictly increasing in
/// a node; in an internal node, child `i`'s separator <= every key under
/// it < child `i + 1`'s separator; no node over [`NODE_CAP`]) survive an
/// insert or a remove, including splits and merges.
///
/// The parent's invariant is local: child `i` must sit in the window
/// `[separator i, separator i + 1)`, and the separators must increase.
/// An insert or remove changes one child (a merge two neighbours), so
/// each harness takes that child's window with symbolic bounds and its
/// neighbours' separators, runs the steps `insert_rec`, `remove_rec` and
/// `rebalance` run, and checks the windows that come out. `child_index`
/// is proved separately to pick the window that holds the key. Every
/// level runs the same steps and a child only shows its parent its
/// smallest key, so this carries to any depth; an internal child splits
/// with the same `split_off` at a split point in `1..n` (`kids_split_fits`).
///
/// Bounds: leaves of 1 to 3 items before the change (so a 3-item leaf
/// with large values splits on insert, and a merge yields up to 4 items),
/// any keys, any value sizes up to [`super::MAX_VALUE`]. The leaf
/// split-point proof is unbounded in the number of items (an inductive
/// step over the scan), plus a bounded check of the whole scan for up to
/// 6 items. A first version took a whole parent of up to 3 children with
/// symbolic lengths; it ran the solver out of 15 GiB.
#[cfg(kani)]
mod proofs {
    use super::super::{INTERNAL_ENTRY, MAX_VALUE};
    use super::*;

    /// Largest leaf item.
    const MAX_ITEM: usize = leaf_item(MAX_VALUE);

    /// A leaf: keys with value lengths standing in for the values.
    type Leaf = Vec<(K, u16)>;
    /// Key stand-in (see the module comment).
    type K = u8;

    fn any_key() -> K {
        kani::any()
    }

    fn strictly_increasing<V>(v: &[(K, V)]) -> bool {
        v.windows(2).all(|w| w[0].0 < w[1].0)
    }

    fn size(l: &Leaf) -> usize {
        l.iter().map(|(_, v)| leaf_item(*v as usize)).sum()
    }

    /// A sorted leaf of `n` items with any keys and value sizes.
    fn any_leaf(n: usize) -> Leaf {
        let mut l = Vec::with_capacity(n + 2);
        for _ in 0..n {
            let v: u16 = kani::any();
            kani::assume(v as usize <= MAX_VALUE);
            l.push((any_key(), v));
        }
        kani::assume(strictly_increasing(&l));
        l
    }

    /// Leaf `l` is a valid child in the window `[lo, hi)` (`hi` = `None`:
    /// the last child): non-empty, sorted, fits, keys in the window.
    fn window_ok(lo: K, l: &Leaf, hi: Option<K>) -> bool {
        !l.is_empty()
            && strictly_increasing(l)
            && size(l) <= NODE_CAP
            && l.iter().all(|(k, _)| lo <= *k && hi.is_none_or(|h| *k < h))
    }

    fn any_bound() -> Option<K> {
        if kani::any() { Some(any_key()) } else { None }
    }

    fn holds(l: &Leaf, key: &K) -> Option<u16> {
        l.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }

    /// Splits leaf `l` the way `Node::split` does.
    fn split_leaf(l: &mut Leaf) -> Leaf {
        let k = leaf_split_at(l.len(), |i| leaf_item(l[i].1 as usize));
        l.split_off(k)
    }

    /// One parent step of `insert_rec` on a leaf child with `n` items:
    /// the parent's separators are `prev` (the child before, if any), `lo`
    /// (this child) and `hi` (the next, if any); `route_insert` picks this
    /// child. Then put, and split if it overflows. Afterwards the
    /// separators still increase, the child (or both halves) sit in their
    /// windows, the key maps to the new value and every other key is kept.
    fn insert(n: usize) {
        let (prev, lo, hi) = (any_bound(), any_key(), any_bound());
        let mut l = any_leaf(n);
        kani::assume(prev.is_none_or(|p| p < lo) && window_ok(lo, &l, hi));
        let (key, val): (K, u16) = (any_key(), kani::any());
        kani::assume(val as usize <= MAX_VALUE);
        let other = any_key();
        kani::assume(other != key);
        let other_was = holds(&l, &other);
        let had = holds(&l, &key).is_some();

        let mut seps: Vec<(K, ())> = Vec::with_capacity(3);
        seps.extend(prev.map(|p| (p, ())));
        seps.push((lo, ()));
        seps.extend(hi.map(|h| (h, ())));
        let me = prev.is_some() as usize;
        kani::assume(route_insert(&mut seps, &key) == me);
        let lo = seps[me].0;
        assert!(strictly_increasing(&seps));

        let old = leaf_put(&mut l, key, val);
        assert_eq!(old.is_some(), had);
        assert_eq!(holds(&l, &key), Some(val));
        assert_eq!(holds(&l, &other), other_was);
        assert_eq!(l.len(), n + !had as usize);
        if size(&l) > NODE_CAP {
            let right = split_leaf(&mut l);
            let mut kids = alloc::vec![(lo, l)];
            add_split_child(&mut kids, 0, right[0].0, right);
            let (m, r) = (kids[1].0, &kids[1].1);
            assert!(lo < m && hi.is_none_or(|h| m < h));
            assert!(window_ok(lo, &kids[0].1, Some(m)) && window_ok(m, r, hi));
        } else {
            assert!(window_ok(lo, &l, hi));
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn insert_into_1() {
        insert(1);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn insert_into_2() {
        insert(2);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn insert_into_3() {
        insert(3);
    }

    /// `remove_rec` on a leaf child in window `[lo, hi)` with `n` items:
    /// the key is gone, every other key kept, and the child is either
    /// empty (the parent drops it) or still in its window.
    fn remove(n: usize) {
        let (lo, hi) = (any_key(), any_bound());
        let mut l = any_leaf(n);
        kani::assume(window_ok(lo, &l, hi));
        let (key, other) = (any_key(), any_key());
        kani::assume(other != key);
        let other_was = holds(&l, &other);
        let had = holds(&l, &key).is_some();
        let took = leaf_take(&mut l, &key);
        assert_eq!(took.is_some(), had);
        assert_eq!(holds(&l, &key), None);
        assert_eq!(holds(&l, &other), other_was);
        assert!(l.is_empty() || window_ok(lo, &l, hi));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn remove_from_1() {
        remove(1);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn remove_from_2() {
        remove(2);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn remove_from_3() {
        remove(3);
    }

    /// `rebalance`: neighbours in windows `[lo, mid)` and `[mid, hi)` with
    /// `a` and `b` items, one of them underfull, merge into the left one
    /// (the right one and its separator go), and the result splits again
    /// if it overflows. The result sits in `[lo, hi)` (or two windows
    /// split at a new separator inside it) with every key kept.
    fn merge(a: usize, b: usize) {
        let (lo, mid, hi) = (any_key(), any_key(), any_bound());
        let mut left = any_leaf(a);
        let right = any_leaf(b);
        kani::assume(lo < mid && window_ok(lo, &left, Some(mid)) && window_ok(mid, &right, hi));
        kani::assume(size(&left) < NODE_CAP / 4 || size(&right) < NODE_CAP / 4);
        let probe = any_key();
        let was = holds(&left, &probe).or(holds(&right, &probe));

        left.extend(right);
        assert_eq!(holds(&left, &probe), was);
        if size(&left) > NODE_CAP {
            let nr = split_leaf(&mut left);
            let mut kids = alloc::vec![(lo, left)];
            add_split_child(&mut kids, 0, nr[0].0, nr);
            let (m, r) = (kids[1].0, &kids[1].1);
            assert!(lo < m && hi.is_none_or(|h| m < h));
            assert!(window_ok(lo, &kids[0].1, Some(m)) && window_ok(m, r, hi));
        } else {
            assert!(window_ok(lo, &left, hi));
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn merge_1_1() {
        merge(1, 1);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn merge_1_2() {
        merge(1, 2);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn merge_2_1() {
        merge(2, 1);
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn merge_2_2() {
        merge(2, 2);
    }

    /// `merge_pair` picks two adjacent children, one of them `i`.
    #[kani::proof]
    fn merge_pair_is_adjacent() {
        let (n, i): (usize, usize) = (kani::any(), kani::any());
        kani::assume(n >= 2 && n <= 64 && i < n);
        let (l, r) = merge_pair(n, i);
        assert!(r == l + 1 && r < n && (i == l || i == r));
    }

    /// An internal node only splits above [`NODE_CAP`] (more than 50
    /// children) and only merges an underfull one (under [`NODE_CAP`] / 4)
    /// with one that fits, so at most 63 children; splitting by count
    /// then leaves two non-empty halves that each fit.
    #[kani::proof]
    fn kids_split_fits() {
        let n: usize = kani::any();
        kani::assume(n <= NODE_CAP);
        kani::assume(n * INTERNAL_ENTRY > NODE_CAP);
        kani::assume(n * INTERNAL_ENTRY < NODE_CAP + NODE_CAP / 4 + INTERNAL_ENTRY);
        let k = kids_split_at(n);
        assert!(k >= 1 && k < n);
        assert!(k * INTERNAL_ENTRY <= NODE_CAP && (n - k) * INTERNAL_ENTRY <= NODE_CAP);
    }

    /// The leaf split point, for any number of items, by induction over
    /// the scan in [`leaf_split_at`]. A leaf is split when it is over
    /// [`NODE_CAP`] but under `NODE_CAP + MAX_ITEM` (one item more than
    /// fits: an insert or a grown value; a merge of an underfull leaf
    /// with one that fits is below that too). Invariant before item `i`:
    /// `acc` (the items before it) fits, `acc` is 0 at the start, and
    /// item `i` plus the `rest` after it make up the total. Each step
    /// either splits with both halves fitting and `1 <= i`, or keeps the
    /// invariant, and the scan never passes the last item without
    /// splitting (so the clamp in `leaf_split_at` never acts).
    #[kani::proof]
    fn leaf_split_step() {
        let (i, acc, s, rest): (usize, usize, usize, usize) =
            (kani::any(), kani::any(), kani::any(), kani::any());
        kani::assume(s >= leaf_item(0) && s <= MAX_ITEM);
        kani::assume(acc <= NODE_CAP && rest <= NODE_CAP + MAX_ITEM);
        kani::assume((i == 0) == (acc == 0));
        let total = acc + s + rest;
        kani::assume(total > NODE_CAP && total <= NODE_CAP + MAX_ITEM);
        if split_before(i, acc, s, total) {
            assert!(i >= 1);
            assert!(acc <= NODE_CAP && total - acc <= NODE_CAP);
        } else {
            assert!(acc + s <= NODE_CAP);
            // Not the last item: something is left to scan, and the left
            // side is a proper prefix.
            assert!(rest > 0);
        }
    }

    /// The whole scan for up to 6 items: the split point is in `1..n` and
    /// both halves fit.
    #[kani::proof]
    #[kani::unwind(8)]
    fn leaf_split_fits() {
        let n: usize = kani::any();
        kani::assume((2..=6).contains(&n));
        let sizes: [usize; 6] = kani::any();
        for &s in &sizes[..n] {
            kani::assume(s >= leaf_item(0) && s <= MAX_ITEM);
        }
        let total: usize = sizes[..n].iter().sum();
        kani::assume(total > NODE_CAP && total <= NODE_CAP + MAX_ITEM);
        let k = leaf_split_at(n, |i| sizes[i]);
        assert!(k >= 1 && k < n);
        let left: usize = sizes[..k].iter().sum();
        assert!(left <= NODE_CAP && total - left <= NODE_CAP);
    }

    /// `child_index` picks the child whose range holds the key.
    #[kani::proof]
    #[kani::unwind(5)]
    fn child_index_finds_the_range() {
        let n: usize = kani::any();
        kani::assume((1..=4).contains(&n));
        let mut kids: Vec<(K, ())> = Vec::with_capacity(4);
        for _ in 0..n {
            kids.push((any_key(), ()));
        }
        kani::assume(strictly_increasing(&kids));
        let key = any_key();
        let i = child_index(&kids, &key);
        assert!(i < n);
        assert!(i == 0 || kids[i].0 <= key);
        assert!(i + 1 == n || key < kids[i + 1].0);
    }
}

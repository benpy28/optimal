//! An element that counts the steps taken from it, for the cost tests.

use super::tree::El;
use optimal_selectors::{Direction, Element, PseudoClassKeyword, SlotContents};
use std::cell::Cell;

/// An element that counts the tree steps taken from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Counted<'t> {
    pub el: El<'t>,
}
thread_local! {
    static STEPS: Cell<usize> = const { Cell::new(0) };
}
fn step<'t>(e: Option<El<'t>>) -> Option<Counted<'t>> {
    STEPS.with(|s| s.set(s.get() + 1));
    e.map(|el| Counted { el })
}
impl Element for Counted<'_> {
    fn parent_element(&self) -> Option<Self> {
        step(self.el.parent_element())
    }
    fn is_root(&self) -> bool {
        self.el.is_root()
    }
    fn prev_sibling_element(&self) -> Option<Self> {
        step(self.el.prev_sibling_element())
    }
    fn next_sibling_element(&self) -> Option<Self> {
        step(self.el.next_sibling_element())
    }
    fn first_element_child(&self) -> Option<Self> {
        step(self.el.first_element_child())
    }
    fn same_parent(&self, other: &Self) -> bool {
        self.el.same_parent(&other.el)
    }
    fn any_non_element_child(&self, f: impl FnMut(Option<&[u8]>) -> bool) -> bool {
        self.el.any_non_element_child(f)
    }
    fn is_html_element_in_html_document(&self) -> bool {
        self.el.is_html_element_in_html_document()
    }
    fn local_name(&self) -> &[u8] {
        self.el.local_name()
    }
    fn namespace(&self) -> &[u8] {
        self.el.namespace()
    }
    fn attribute(&self, ns: &[u8], local: &[u8]) -> Option<&[u8]> {
        self.el.attribute(ns, local)
    }
    fn any_attribute(&self, f: impl FnMut(&[u8], &[u8], &[u8]) -> bool) -> bool {
        self.el.any_attribute(f)
    }
    fn state(&self, pc: PseudoClassKeyword) -> bool {
        self.el.state(pc)
    }
    fn containing_shadow_host(&self) -> Option<Self> {
        step(self.el.containing_shadow_host())
    }
    fn first_shadow_child(&self) -> Option<Self> {
        step(self.el.first_shadow_child())
    }
    fn assigned_slot(&self) -> Option<Self> {
        step(self.el.assigned_slot())
    }
    fn slot_contents(&self) -> Option<SlotContents> {
        STEPS.with(|s| s.set(s.get() + 1));
        self.el.slot_contents()
    }
    fn custom_state(&self, name: &str) -> bool {
        self.el.custom_state(name)
    }
    fn with_language<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        self.el.with_language(f)
    }
    fn directionality(&self) -> Direction {
        self.el.directionality()
    }
}

/// Runs `f`, and gives the steps it took too.
pub fn steps<R>(f: impl FnOnce() -> R) -> (R, usize) {
    STEPS.with(|s| s.set(0));
    let r = f();
    (r, STEPS.with(Cell::get))
}

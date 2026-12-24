//! One CPU and an interrupt handler, for loom.
//!
//! The handler is a thread, and whoever may not be interrupted holds the
//! CPU: a thread while its interrupts are off, the handler from its first
//! step to its last. So it never runs while interrupts are off, and it never
//! waits for anything the code it interrupted has to do first, since that
//! code can't go on: [`Interrupts::wait`] in a handler is a failure.
//!
//! On a real CPU the interrupted code stops until the handler returns. Here
//! it can go on beside it while its interrupts are on, so a model allows
//! every real interleaving and some that only a second CPU would make. Which of
//! them loom tries: "What loom leaves out" in proofs.toml.

use core::cell::RefCell;
use std::collections::BTreeSet;

use loom::sync::{Mutex, MutexGuard};

use crate::Interrupts;

loom::lazy_static! {
    static ref CPU: Mutex<()> = Mutex::new(());
}

#[derive(Default)]
struct This {
    handler: bool,
    /// Its interrupts are off while it holds this.
    cpu: Option<MutexGuard<'static, ()>>,
}

loom::thread_local! {
    static THIS: RefCell<This> = RefCell::default();
}

/// The CPU of the model.
pub struct OneCpu;

impl Interrupts for OneCpu {
    fn disable() -> bool {
        if THIS.with(|t| t.borrow().cpu.is_some()) {
            return false;
        }
        let cpu = CPU.lock().unwrap();
        THIS.with(|t| t.borrow_mut().cpu = Some(cpu));
        true
    }

    fn enable() {
        let cpu = THIS.with(|t| {
            let mut this = t.borrow_mut();
            assert!(!this.handler, "a handler turned interrupts on");
            this.cpu.take()
        });
        assert!(cpu.is_some(), "interrupts were on already");
    }

    fn wait() {
        assert!(
            !THIS.with(|t| t.borrow().handler),
            "a handler waits for what it interrupted"
        );
        loom::thread::yield_now();
    }
}

/// An interrupt, at any moment from now on when they are on.
pub fn interrupt(handler: impl FnOnce() + 'static) -> loom::thread::JoinHandle<()> {
    loom::thread::spawn(move || {
        OneCpu::disable();
        THIS.with(|t| t.borrow_mut().handler = true);
        handler();
        let cpu = THIS.with(|t| t.borrow_mut().cpu.take());
        drop(cpu);
    })
}

static REACHED: std::sync::Mutex<BTreeSet<&str>> = std::sync::Mutex::new(BTreeSet::new());

/// This interleaving got to `state`.
pub fn reached(state: &'static str) {
    REACHED.lock().unwrap().insert(state);
}

/// Runs `model` in the interleavings loom finds (with at most
/// LOOM_MAX_PREEMPTIONS, if that is set), then checks that they reached all of `states` and no others.
/// One at a time: scripts/loom-tests.py runs each model by itself.
pub fn explore(states: &[&str], model: impl Fn() + Sync + Send + 'static) {
    REACHED.lock().unwrap().clear();
    loom::model(model);
    let reached = REACHED.lock().unwrap().clone();
    assert_eq!(reached, states.iter().copied().collect(), "states reached");
    for state in states {
        println!("reached: {state}");
    }
}

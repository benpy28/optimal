//! Kernel tests for timer events: the boot choice follows the rules, the
//! LAPIC timer's rate agrees with the reference, every way of arming
//! (TSC-deadline, LAPIC one-shot, HPET one-shot, PIT one-shot, each
//! one-shot also in several pieces, and periodic) never fires early,
//! against the clock and against the reference read independently, and
//! cancelling works, for every source.

use core::sync::atomic::{AtomicU64, Ordering};

use optimal_apic::lapic as regs;
use optimal_time::calibrate;
use optimal_time::counter::delta;
use optimal_time::lapic as lt;
use optimal_time::select::{self, Clock, Events, Sources};

use optimal_time::hpet::Route;

use super::{
    ARMED, CHUNK_CAP, STALE, arm_at, cancel, events_now, fires, force_events, get, hpet,
    hpet_retries, hpet_route, release_unused, set_hook, stale_dropped, stale_own,
};
use crate::arch::cpu;
use crate::clock;
use crate::ktest;
use crate::time::{self, Counter, pit_start, pit_stop};

/// With interrupts off (no usable local APIC) there are no timer events,
/// and boot said so; every test here then has nothing to check.
fn no_lapic() -> bool {
    if crate::irq::controllers().is_some() {
        return false;
    }
    let t = get().expect("timer::init ran");
    assert_eq!(t.events, None);
    assert_eq!(events_now(), None);
    assert!(t.lapic.is_none());
    crate::println!("ktest: no local APIC in use; no timer events to check");
    true
}

/// Rates measured two ways agree within both bounds plus this, and the
/// reference may disagree with the clock by this much: 20 ppm.
const SLACK_PPB: u64 = 20_000;

ktest!(boot_chose_events_by_the_rules, {
    if no_lapic() {
        return;
    }
    let t = get().expect("timer::init ran");
    let tm = time::get().unwrap();
    assert!(
        t.lapic.is_some() || t.skip.lapic,
        "the LAPIC timer was not measured: {:?}",
        t.warnings
    );
    assert!(t.lapic.is_none() || !t.skip.lapic);
    let want = select::events(Sources {
        deadline_mode: t.deadline_mode && !t.skip.lapic,
        tsc_calibrated: tm.tsc_estimate().is_some() && tm.clock == Some(Clock::Tsc),
        tsc_invariant: tm.tsc_features.invariant,
        lapic_calibrated: t.lapic.is_some(),
        hpet: t.hpet.is_some(),
        pit: t.pit.is_some(),
    });
    assert_eq!(t.events, want);
    // The fallbacks are set up only when they are needed, and then only
    // the first that works: the HPET when QEMU's q35 has one.
    let lapic_events = matches!(want, Some(Events::TscDeadline | Events::LapicOneShot));
    if lapic_events {
        assert!(t.hpet.is_none() && t.pit.is_none());
    }
    if want == Some(Events::PitOneShot) {
        assert!(t.hpet.is_none());
    }
    // Not the HPET, though it was not ruled out: boot said why.
    if !lapic_events && !t.skip.hpet && tm.hpet.is_some() && t.hpet.is_none() {
        assert!(
            t.warnings
                .iter()
                .any(|w| w.starts_with("no HPET timer events: ")),
            "{:?}",
            t.warnings
        );
    }
    // Now: the boot choice, unless the watchdog fell back from the TSC,
    // which moves TSC-deadline events to one-shot.
    let now = if crate::time::watchdog::tests::fell_back().is_some()
        && want == Some(Events::TscDeadline)
        && t.lapic.is_some()
    {
        Some(Events::LapicOneShot)
    } else {
        want
    };
    assert_eq!(events_now(), now);
    // The LVT is in that mode, unmasked, on vector 0xF0.
    let l = t.lapic_regs.unwrap();
    let lvt = l.read(regs::LVT_TIMER);
    assert_eq!(lvt & 0xFF, 0xF0);
    if matches!(now, Some(Events::TscDeadline | Events::LapicOneShot)) {
        assert_eq!(lvt & lt::LVT_MASKED, 0);
    }
    let mode = match now.unwrap() {
        Events::TscDeadline => lt::Mode::TscDeadline,
        Events::LapicOneShot => lt::Mode::OneShot,
        // The LAPIC timer is not used: masked.
        Events::HpetOneShot | Events::PitOneShot => {
            assert_ne!(lvt & lt::LVT_MASKED, 0);
            lt::Mode::OneShot
        }
    };
    assert_eq!(lt::lvt_mode(lvt), Some(mode));
});

ktest!(lapic_rate_agrees_with_the_reference, {
    if no_lapic() {
        return;
    }
    if get().unwrap().skip.lapic {
        crate::println!("ktest: the LAPIC timer is skipped (notimer=lapic)");
        return;
    }
    // Measured again for up to 500 ms against the calibration reference
    // (the boot measurement was against the clock), with the timer held
    // so nothing else arms it meanwhile.
    let t = get().unwrap();
    let tm = time::get().unwrap();
    // The rate in use: boot's, carried across any refinement.
    let boot = super::rates().lapic.unwrap();
    let r = tm.reference_counter().unwrap();
    let l = t.lapic_regs.unwrap();
    let pit_b = matches!(r, Counter::Pit).then(pit_start);
    let again = {
        let mut a = ARMED.lock();
        let e = super::calibrate(l, r);
        super::set_mode(l, events_now());
        super::program(&mut a);
        e
    };
    if let Some(b) = pit_b {
        pit_stop(b);
    }
    let again = again.expect("LAPIC timer against the reference");
    // Boot's bound is against the clock; the clock is the TSC (within its
    // own bound of the reference) or the reference itself.
    let clock_ppb = match clock::kind().unwrap() {
        Clock::Tsc | Clock::TscNotInvariant => time::refine::tsc_bound_ppb(),
        _ => 0,
    };
    let allowed = lt::compose_ppb(boot.ppb, clock_ppb).saturating_add(SLACK_PPB);
    let r = calibrate::agrees(again, boot.freq, allowed);
    assert!(
        r.is_ok(),
        "{again:?} against boot's {boot:?}: {r:?} ppb apart"
    );
    crate::println!("ktest: the LAPIC timer runs at {}", time::Mhz(boot.freq));
});

/// What the hook saw: the clock's time + 1 (0 for not yet), and the
/// reference's raw reading then.
static HIT_NS: AtomicU64 = AtomicU64::new(0);
static HIT_REF: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
/// The reference as a raw reader the hook can use: 0 for none, 1 the
/// HPET, 2 the PM timer, 3 the PIT.
static REF_KIND: AtomicU64 = AtomicU64::new(0);

fn reference() -> Counter<'static> {
    time::get().unwrap().reference_counter().unwrap()
}

fn hook(now: u64) {
    if REF_KIND.load(Ordering::SeqCst) != 0 {
        HIT_REF.store(reference().raw().unwrap_or(0), Ordering::SeqCst);
    }
    HIT_NS.store(now + 1, Ordering::SeqCst);
    HITS.fetch_add(1, Ordering::SeqCst);
}

/// Spin (interrupts on) until the hook has run or about `limit_ns` of
/// TSC have passed. True if it ran.
fn wait_for_hook(limit_ns: u64) -> bool {
    let f = time::get().unwrap().tsc_estimate().unwrap().freq;
    let ticks = f.ns_to_ticks_ceil(limit_ns);
    // Under QEMU's multi-threaded TCG an HPET one-shot can go unmatched
    // while the vCPU only spins; reading the HPET's counter as it waits
    // makes QEMU bring the HPET up to date (the level-line tests saw the
    // same, crate::irq::level's tests, Dev::fire_until). Real HPETs and
    // KVM's need nothing; the read only costs time here.
    let hpet = (events_now() == Some(Events::HpetOneShot))
        .then(|| time::get().unwrap().hpet.as_ref())
        .flatten();
    let t0 = cpu::rdtsc();
    while HIT_NS.load(Ordering::SeqCst) == 0 {
        if cpu::rdtsc().wrapping_sub(t0) > ticks {
            return false;
        }
        if let Some(h) = hpet {
            h.counter();
        }
        core::hint::spin_loop();
    }
    true
}

/// Arm for each duration in the current mode and check the hook ran no
/// earlier than asked, on the clock and on the reference, and that the
/// hardware never fired before what it was armed for.
fn never_early(what: &str) {
    let r = reference();
    let rf = r.freq().unwrap();
    let bits = r.bits();
    // How far the reference may run slow against the clock.
    let clock_ppb = match clock::kind().unwrap() {
        Clock::Tsc | Clock::TscNotInvariant => time::refine::tsc_bound_ppb(),
        _ => 0,
    } + SLACK_PPB;
    let pit_b = matches!(r, Counter::Pit).then(pit_start);
    REF_KIND.store(1, Ordering::SeqCst);
    set_hook(Some(hook));
    let (_, early0) = fires();
    let mut worst_late = 0;
    // Up to 20 ms, so a PIT reference (wraps at 55 ms) is read in time.
    for &d in &[
        0u64, 1_000, 10_000, 100_000, 1_000_000, 5_000_000, 20_000_000,
    ] {
        for _ in 0..3 {
            HIT_NS.store(0, Ordering::SeqCst);
            let ref0 = r.raw().unwrap();
            let start = clock::now_ns();
            arm_at(start + d);
            assert!(
                wait_for_hook(5_000_000_000),
                "{what}: a {d} ns timer never fired"
            );
            let at = HIT_NS.load(Ordering::SeqCst) - 1;
            let ref_ns = rf.ticks_to_ns(delta(ref0, HIT_REF.load(Ordering::SeqCst), bits));
            assert!(
                at >= start + d,
                "{what}: {d} ns timer ran at +{} ns on the clock",
                at - start
            );
            // The reference was read before the clock at the start and
            // after it in the hook, so its interval contains the clock's:
            // at least d, less the bound and one reference tick.
            let allowed = d / 1_000_000 * (clock_ppb / 1000 + 1) + rf.ticks_to_ns(1) + 1;
            assert!(
                ref_ns + allowed >= d,
                "{what}: {d} ns timer ran after {ref_ns} ns of the reference"
            );
            worst_late = worst_late.max(at - start - d);
        }
        let (_, e) = fires();
        if e != early0 {
            crate::println!(
                "ktest: {what}: {} early interrupts by {d} ns timers, the last {} ns early",
                e - early0,
                super::LAST_EARLY.load(Ordering::SeqCst)
            );
        }
    }
    set_hook(None);
    REF_KIND.store(0, Ordering::SeqCst);
    if let Some(b) = pit_b {
        pit_stop(b);
    }
    let (_, early1) = fires();
    assert_eq!(
        early1,
        early0,
        "{what}: the hardware fired before it was armed for, the last time {} ns early",
        super::LAST_EARLY.load(Ordering::SeqCst)
    );
    // Lateness depends on the host (a loaded one deschedules the vCPU),
    // so it is reported, and only bounded loosely here.
    assert!(worst_late < 1_000_000_000, "{what}: {worst_late} ns late");
    crate::println!("ktest: {what}: never early, at worst {worst_late} ns late");
}

/// Force each way of arming in turn that this machine has, the HPET by
/// each of its routes, and run `f` with its name; then put the boot
/// choice back.
fn each_source(f: impl Fn(&str, Events)) -> u32 {
    // The watchdog may have moved events off the boot choice (TSC-deadline
    // mode, when the TSC proved unstable): put back what was in use.
    let was = super::events().expect("timer events on QEMU");
    let mut n = 0;
    for (e, only, what) in [
        (Events::TscDeadline, 0, "tsc-deadline"),
        (Events::LapicOneShot, 0, "lapic one-shot"),
        (Events::HpetOneShot, hpet::ONLY_FSB, "hpet one-shot by fsb"),
        (
            Events::HpetOneShot,
            hpet::ONLY_IOAPIC,
            "hpet one-shot on an i/o apic input",
        ),
        (
            Events::HpetOneShot,
            hpet::ONLY_LEGACY,
            "hpet one-shot by legacy replacement",
        ),
        (Events::PitOneShot, 0, "pit one-shot"),
    ] {
        hpet::ONLY.store(only, Ordering::SeqCst);
        match force_events(e) {
            Ok(_) => {
                if e == Events::HpetOneShot {
                    let r = hpet_route().expect("HPET events hold a comparator");
                    assert_eq!(hpet::only_bit(r), only, "{what}: {r:?}");
                }
                f(what, e);
                n += 1;
            }
            Err(why) => crate::println!("ktest: {what}: not on this machine ({why})"),
        }
    }
    restore(was);
    n
}

/// Events back to `was` (what was in use before the test), the HPET on
/// its boot route, and whatever else the tests set up given back.
fn restore(was: Events) {
    let t = get().unwrap();
    hpet::ONLY.store(
        t.hpet
            .map_or(0, |(_, named, _)| hpet::only_bit(named.route)),
        Ordering::SeqCst,
    );
    force_events(was).expect("the boot choice still works");
    hpet::ONLY.store(0, Ordering::SeqCst);
    release_unused();
    if let Some((n, named, _)) = t.hpet
        && was == Events::HpetOneShot
    {
        let a = ARMED.lock();
        let ev = a.hpet.as_ref().expect("the boot comparator");
        assert_eq!((ev.n, ev.named()), (n, named));
    }
}

/// `what` in several armings: cap each at 3 ms, so 20 ms takes seven.
fn never_early_in_pieces(what: &str) {
    CHUNK_CAP.store(3_000_000, Ordering::SeqCst);
    let (f0, _) = fires();
    let p0 = super::pieces();
    never_early(&alloc::format!("{what} in 3 ms pieces"));
    CHUNK_CAP.store(u64::MAX, Ordering::SeqCst);
    let (f1, _) = fires();
    let pieces = super::pieces() - p0;
    // 21 timers, each run from an interrupt, and the six longer than one
    // piece (5 and 20 ms) start with a piece each. Not more interrupts: a
    // piece that fires late (a loaded host deschedules the vCPU) can leave
    // the deadline already passed, and then no further piece is needed.
    assert!(f1 - f0 >= 21, "{what}: only {} interrupts", f1 - f0);
    assert!(pieces >= 6, "{what}: only {pieces} armings in pieces");
    crate::println!(
        "ktest: {what}: {} interrupts and {pieces} armings in pieces for 21 timers in 3 ms pieces",
        f1 - f0
    );
}

ktest!(every_event_mode_never_fires_early, {
    if no_lapic() {
        return;
    }
    let (r0, m0, s0, p0) = super::hpet_retries();
    let modes = each_source(|what, e| {
        never_early(what);
        if e != Events::TscDeadline {
            never_early_in_pieces(what);
        }
    });
    // At least the boot choice. Which others there are depends on the
    // machine and on notimer= (QEMU's pc machine with notimer=lapic has
    // only the PIT); the tough-conditions scenarios name each one.
    assert!(modes >= 1, "no way of arming");
    let (r1, m1, s1, p1) = super::hpet_retries();
    assert_eq!(m1, m0, "an HPET arming gave up");
    // QEMU delivers by every route its HPET offers.
    assert_eq!(p1, p0, "an HPET route failed its delivery probe");
    crate::println!(
        "ktest: {modes} ways of arming checked; {} HPET comparator retries, {} interrupts before their arming that its source showed were not its match",
        r1 - r0,
        s1 - s0
    );
});

// The PIT covers at most 54.9 ms per arming: 150 ms takes at least
// three, and is still never early. Checked against the clock only (a
// PIT reference wraps every 55 ms).
ktest!(pit_reaches_long_deadlines_in_pieces, {
    if no_lapic() {
        return;
    }
    // What is in use, which the watchdog may have moved off the boot
    // choice.
    let was = super::events().unwrap();
    if let Err(why) = force_events(Events::PitOneShot) {
        crate::println!("ktest: no PIT events here ({why})");
        restore(was);
        return;
    }
    set_hook(Some(hook));
    let (_, early0) = fires();
    let p0 = super::pieces();
    for d in [60_000_000u64, 150_000_000] {
        HIT_NS.store(0, Ordering::SeqCst);
        let start = clock::now_ns();
        arm_at(start + d);
        assert!(
            wait_for_hook(5_000_000_000),
            "a {d} ns PIT timer never fired"
        );
        let at = HIT_NS.load(Ordering::SeqCst) - 1;
        assert!(
            at >= start + d,
            "{d} ns PIT timer ran at +{} ns",
            at - start
        );
    }
    set_hook(None);
    let pieces = super::pieces() - p0;
    let (_, early1) = fires();
    restore(was);
    assert_eq!(
        early1,
        early0,
        "the PIT fired before it was armed for, last by {} ns, at {:?}",
        super::LAST_EARLY.load(Ordering::SeqCst),
        super::rates().pit
    );
    // 60 ms is two armings (one piece), 150 ms at least three (two).
    assert!(pieces >= 3, "only {pieces} armings in pieces");
    crate::println!("ktest: pit: 60 and 150 ms timers in {pieces} pieces, never early");
});

// Every one-shot source the tests set up is given back cleanly: after
// the tests above, only the boot choice holds anything.
ktest!(fallbacks_given_back, {
    if no_lapic() {
        return;
    }
    let t = get().unwrap();
    let a = ARMED.lock();
    let now = events_now();
    assert_eq!(a.hpet.is_some(), now == Some(Events::HpetOneShot));
    assert_eq!(a.pit, now == Some(Events::PitOneShot));
    assert_eq!(a.rates.hpet.is_some(), a.hpet.is_some());
    assert_eq!(a.rates.pit.is_some(), a.pit);
    drop(a);
    let h = time::get().unwrap().hpet.as_ref();
    if let Some(h) = h {
        // Legacy replacement holds comparator 1 beside comparator 0.
        let want = t.hpet.map_or(0, |(n, named, _)| match named.route {
            Route::Legacy if h.caps.comparators > 1 => 0b11,
            _ => 1u32 << n,
        });
        assert_eq!(h.claimed(), want);
        assert_eq!(
            super::hpet::legacy_in_use(),
            t.hpet
                .is_some_and(|(_, named, _)| named.route == Route::Legacy)
        );
    }
});

ktest!(cancel_and_past_deadlines, {
    if no_lapic() {
        return;
    }
    let n = each_source(|what, _| {
        cancel_and_past(what);
        crate::println!("ktest: {what}: cancel, past and replaced deadlines");
    });
    assert!(n >= 1);
});

fn cancel_and_past(what: &str) {
    set_hook(Some(hook));
    HITS.store(0, Ordering::SeqCst);
    HIT_NS.store(0, Ordering::SeqCst);
    // Cancelled before it is due: never runs. Interrupts are off from the
    // arming to the cancel, so a vCPU descheduled past the deadline in
    // between (a loaded host, loaded-host-smp4) cannot run the hook before
    // the cancel; an interrupt left pending then finds no deadline.
    let on = cpu::interrupts_disable();
    arm_at(clock::now_ns() + 5_000_000);
    cancel();
    if on {
        cpu::interrupts_enable();
    }
    assert!(!wait_for_hook(30_000_000), "{what}: a cancelled timer ran");
    // A deadline already past runs at once (QEMU may take up to LATCH_NS
    // to raise it).
    arm_at(0);
    assert!(
        wait_for_hook(LATCH_NS),
        "{what}: a past deadline did not run"
    );
    // A new deadline replaces the old one: only the second runs.
    HIT_NS.store(0, Ordering::SeqCst);
    let now = clock::now_ns();
    arm_at(now + 200_000_000);
    arm_at(now + 2_000_000);
    assert!(
        wait_for_hook(2_000_000 + LATCH_NS),
        "{what}: the replacing deadline did not run"
    );
    assert!(!wait_for_hook(0) || HITS.load(Ordering::SeqCst) == 2);
    HIT_NS.store(0, Ordering::SeqCst);
    assert!(
        !wait_for_hook(300_000_000),
        "{what}: the replaced deadline ran too"
    );
    set_hook(None);
    assert_eq!(HITS.load(Ordering::SeqCst), 2, "{what}");
}

ktest!(periodic_never_runs_fast, {
    if no_lapic() {
        return;
    }
    if get().unwrap().skip.lapic {
        crate::println!("ktest: the LAPIC timer is skipped (notimer=lapic)");
        return;
    }
    // 1 ms ticks for about 100 ms of the reference, bracketed: the ticks
    // seen between the two reference reads can be at most one more than
    // whole periods in the longer interval. A loaded host can drop ticks,
    // so only "some" is required on the low side.
    let r = reference();
    let rf = r.freq().unwrap();
    let bits = r.bits();
    let pit_b = matches!(r, Counter::Pit).then(pit_start);
    let period = 1_000_000;
    let arm = super::start_periodic(period).expect("periodic mode");
    let t = get().unwrap();
    let e = t.lapic.unwrap();
    // The shortest the period can be: its guaranteed ticks at the fastest
    // rate the bound allows (it is never under `period` ns; see
    // optimal_time::lapic::arm).
    let n0 = super::periodic_ticks();
    let a = r.raw().unwrap();
    let f = time::get().unwrap().tsc_estimate().unwrap().freq;
    let t0 = cpu::rdtsc();
    let span = if matches!(r, Counter::Pit) {
        40_000_000
    } else {
        100_000_000
    };
    while f.ticks_to_ns(cpu::rdtsc() - t0) < span {
        core::hint::spin_loop();
    }
    let c = r.raw().unwrap();
    let n1 = super::periodic_ticks();
    // The low side only needs a tick at all: wait for the first one up to
    // LATCH_NS (QEMU raises them from its timer thread, which a loaded
    // host can hold off past the span). The high side above stays on the
    // ticks seen between the two reference reads.
    let ticked = n1 > n0 || {
        let lim = f.ns_to_ticks_ceil(LATCH_NS);
        let t1 = cpu::rdtsc();
        while super::periodic_ticks() == n0 && cpu::rdtsc().wrapping_sub(t1) <= lim {
            core::hint::spin_loop();
        }
        super::periodic_ticks() > n0
    };
    super::stop_periodic();
    if let Some(b) = pit_b {
        pit_stop(b);
    }
    let ticks = n1 - n0;
    let hi_ns = rf.ticks_to_ns(delta(a, c, bits) + 1) + 1;
    // With the reference within SLACK of the clock the LAPIC was measured
    // against.
    let hi_ns = hi_ns + hi_ns / 1_000_000 * (SLACK_PPB / 1000 + 1);
    assert!(
        ticks <= hi_ns / period + 1,
        "{ticks} ticks of at least {period} ns in at most {hi_ns} ns ({arm:?}, {e:?})"
    );
    assert!(ticked, "no periodic tick in {span} ns and 1 s more");
    crate::println!("ktest: {ticks} periodic ticks in about {hi_ns} ns");
});

/// Spin (interrupts off) until the LAPIC timer's vector is pending in the
/// IRR, for at most about 1 s of TSC. True if it is. A 1-count one-shot
/// runs out at once in hardware, but QEMU's TCG raises it from its own
/// timer thread, which a loaded host can hold off for well over 10 ms
/// (the earlier limit; loaded-host-tcg-smp8, CI run 47105733274).
fn latched(l: crate::arch::apic::Lapic) -> bool {
    pending_within(l, optimal_apic::vectors::LAPIC_TIMER, LATCH_NS)
}

/// How long a test waits for QEMU to raise a timer interrupt that is
/// already due. Real timers raise it at once; QEMU's TCG raises the LAPIC
/// timer, the HPET and the PIT from its own timer thread, which a loaded
/// host can hold off for well over 10 ms (loaded-host-tcg-smp8, CI runs
/// 47105733274 and 47262028457). Every wait in these tests for a timer
/// interrupt that is due is at least this long, and returns as soon as it
/// arrives; only waits that check nothing came may be shorter.
const LATCH_NS: u64 = 1_000_000_000;

/// Spin (interrupts off) until `vector` is pending in the local APIC's
/// IRR, for at most about `limit_ns` of TSC. True if it is. With HPET
/// events, read the HPET's counter as it waits (see [`wait_for_hook`]).
fn pending_within(l: crate::arch::apic::Lapic, vector: u8, limit_ns: u64) -> bool {
    let f = time::get().unwrap().tsc_estimate().unwrap().freq;
    let ticks = f.ns_to_ticks_ceil(limit_ns);
    let hpet = (events_now() == Some(Events::HpetOneShot))
        .then(|| time::get().unwrap().hpet.as_ref())
        .flatten();
    let t0 = cpu::rdtsc();
    while !optimal_apic::is_set(&l.read_array(regs::IRR), vector) {
        if cpu::rdtsc().wrapping_sub(t0) > ticks {
            return false;
        }
        if let Some(h) = hpet {
            h.counter();
        }
        core::hint::spin_loop();
    }
    true
}

/// The vector the current HPET or PIT events arrive on: the HPET's own by
/// FSB or an I/O APIC input, ISA IRQ 0's by legacy replacement or the PIT.
fn source_vector(e: Events) -> u8 {
    let isa0 = || {
        crate::irq::controllers()
            .and_then(|c| c.plan.isa_route(0))
            .expect("ISA IRQ 0 routed")
            .entry
            .vector
    };
    match e {
        Events::PitOneShot => isa0(),
        Events::HpetOneShot => match hpet_route().expect("HPET events hold a comparator") {
            Route::Legacy => isa0(),
            Route::Fsb | Route::IoApic(_) => optimal_apic::vectors::HPET_TIMER,
        },
        _ => optimal_apic::vectors::LAPIC_TIMER,
    }
}

/// After a switch that found the old arming's interrupt pending, arm a
/// deadline 100 ms out with interrupts on, and check the stale interrupt
/// was dropped: not early, not stray, the hook only at its deadline.
/// (Only a vCPU held off for the whole 100 ms could see the stale
/// interrupt and the deadline's arrive as one, which is then the new
/// mode's own: allowed, and said.)
fn stale_is_dropped(what: &str, switch: impl FnOnce()) {
    let (f0, e0) = fires();
    let (_, _, s0, _) = hpet_retries();
    let ls0 = super::lapic_strays();
    let d0 = stale_dropped();
    HIT_NS.store(0, Ordering::SeqCst);
    set_hook(Some(hook));
    let start = clock::now_ns();
    let on = cpu::interrupts_disable();
    assert!(on, "{what}: interrupts were off");
    switch();
    assert!(
        STALE.load(Ordering::SeqCst),
        "{what}: the switch missed the pending interrupt"
    );
    arm_at(start + 100_000_000);
    cpu::interrupts_enable();
    assert!(
        wait_for_hook(5_000_000_000),
        "{what}: the deadline never fired"
    );
    set_hook(None);
    let at = HIT_NS.load(Ordering::SeqCst) - 1;
    let (f1, e1) = fires();
    let (_, _, s1, _) = hpet_retries();
    let d1 = stale_dropped();
    assert!(
        at >= start + 100_000_000,
        "{what}: hook at +{} ns",
        at - start
    );
    assert_eq!(e1, e0, "{what}: an early interrupt");
    // The stale interrupt is on the LAPIC vector. With HPET or PIT
    // events, an arming of theirs (the clock's housekeeping, the watchdog)
    // can also run out while the switch holds interrupts off, and its
    // interrupt, taken after the re-arm, is a stray on their input as
    // designed (see a_replaced_arming_that_ran_out_is_a_stray): not this.
    assert_eq!(
        super::lapic_strays(),
        ls0,
        "{what}: the stale interrupt was taken as a stray"
    );
    if s1 != s0 {
        crate::println!(
            "ktest: {what}: {} stray(s) on the event source's own input during the switch",
            s1 - s0
        );
    }
    assert!(!STALE.load(Ordering::SeqCst));
    if d1 == d0 {
        assert_eq!(
            f1 - f0,
            1,
            "{what}: not dropped, yet not one with the deadline's"
        );
        crate::println!("ktest: {what}: the stale interrupt arrived with the deadline's");
    } else {
        assert_eq!(d1, d0 + 1, "{what}");
        crate::println!("ktest: {what}: stale interrupt dropped");
    }
}

/// Interrupts off: leave an interrupt pending from a one-shot of 1 count
/// (divide by 1), as an arming that ran out just before a switch does.
pub(super) fn latch(l: crate::arch::apic::Lapic) {
    super::set_mode(l, Some(Events::LapicOneShot));
    l.write(regs::TIMER_DIVIDE, lt::dcr(0));
    l.write(regs::TIMER_INITIAL, 1);
    assert!(latched(l), "a 1-count one-shot never ran out");
}

ktest!(a_stale_timer_interrupt_never_reaches_the_new_mode, {
    if no_lapic() {
        return;
    }
    if super::rates().lapic.is_none() {
        crate::println!("ktest: the LAPIC timer's rate is unknown; nothing to latch");
        return;
    }
    let l = get().unwrap().lapic_regs.unwrap();
    // Then a switch to each way of arming (what force_events does:
    // set_mode, then program).
    let n = each_source(|what, e| {
        stale_is_dropped(what, || {
            let mut a = ARMED.lock();
            latch(l);
            super::set_mode(l, Some(e));
            super::program(&mut a);
        });
    });
    assert!(n >= 1);
    // A periodic tick latched as periodic mode stops (stop_periodic).
    stale_is_dropped("periodic to the boot choice", || {
        // An interrupt pending from before makes it refuse with
        // interrupts off: let it in and try again.
        while super::start_periodic(1_000_000).is_err() {
            cpu::interrupts_enable();
            cpu::interrupts_disable();
        }
        assert!(latched(l), "no periodic tick in 1 s");
        super::stop_periodic();
    });
    // start_periodic takes an interrupt pending from the arming it stops
    // before it arms (interrupts on), and refuses when it cannot
    // (interrupts off).
    let d0 = stale_dropped();
    let t0 = super::periodic_ticks();
    super::LATCH_AT_PERIODIC.store(true, Ordering::SeqCst);
    super::start_periodic(1_000_000).expect("periodic after taking the stale interrupt");
    assert_eq!(stale_dropped(), d0 + 1);
    super::stop_periodic();
    // At most one tick from a 1 ms period stopped at once (a loaded host
    // can hold the vCPU that long).
    assert!(super::periodic_ticks() - t0 <= 1);
    // The refusal arms the one-shot again. If that runs out before
    // interrupts are on (the clock's or the watchdog's deadline was due, by
    // chance or, the second time, made so), the two interrupts arrive as
    // one, which is then the new arming's own.
    for due in [false, true] {
        let on = cpu::interrupts_disable();
        assert!(on);
        if due {
            arm_at(clock::now_ns());
        }
        super::LATCH_AT_PERIODIC.store(true, Ordering::SeqCst);
        let (d, o) = (stale_dropped(), stale_own());
        assert!(super::start_periodic(1_000_000).is_err());
        assert!(STALE.load(Ordering::SeqCst));
        if due {
            let end = clock::now_ns() + 2_000_000;
            while clock::now_ns() < end {
                core::hint::spin_loop();
            }
        }
        cpu::interrupts_enable();
        // Taken within a few instructions of sti (QEMU's TCG checks for
        // interrupts between translated blocks, not after each instruction).
        let mut spins = 0;
        while STALE.load(Ordering::SeqCst) && spins < 100_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        assert!(!STALE.load(Ordering::SeqCst));
        let (dropped, own) = (stale_dropped() - d, stale_own() - o);
        assert_eq!(dropped + own, 1, "due {due}: {dropped} dropped, {own} own");
        // By the LAPIC timer it must be one with the deadline's.
        let lapic = matches!(
            super::events_now(),
            Some(Events::TscDeadline | Events::LapicOneShot)
        );
        assert!(!due || own == u64::from(lapic), "{own} own");
    }
    crate::println!("ktest: start_periodic took the stale interrupt first");
});

// An arming that runs out while interrupts are off and is replaced before
// its interrupt is taken: the interrupt then comes before the new arming,
// with the source showing it is not the new one's match. It is counted as
// a stray (on the source's own input), never as early, and the hook still
// runs only at its deadline. This is what a loaded host made happen
// during a_stale_timer_interrupt_never_reaches_the_new_mode in PIT mode
// (CI run 47086830210); here it is made to happen on purpose, by every
// way of arming that is not the LAPIC timer's.
ktest!(a_replaced_arming_that_ran_out_is_a_stray, {
    if no_lapic() {
        return;
    }
    let l = get().unwrap().lapic_regs.unwrap();
    let n = each_source(|what, e| {
        if matches!(e, Events::TscDeadline | Events::LapicOneShot) {
            return;
        }
        // Another timer event (the watchdog's check, a refinement poll,
        // housekeeping) that falls due while interrupts are off, or just
        // after, makes the replacing arming one for a time already past:
        // the replaced arming's interrupt is then rightly taken as that
        // event's, not as a stray, and a PIT reprogrammed in that handler
        // drops the new arming's own interrupt (CI runs 48434932157 and
        // 48440002767, "3 interrupts"). Such an attempt checks everything
        // but the stray count, and is made again; the stray must be seen
        // in one of a few attempts (the watchdog checks once a second).
        let mut attempts = 0;
        loop {
            attempts += 1;
            let (f0, e0) = fires();
            let (_, _, s0, _) = hpet_retries();
            let ls0 = super::lapic_strays();
            HIT_NS.store(0, Ordering::SeqCst);
            set_hook(Some(hook));
            let on = cpu::interrupts_disable();
            assert!(on, "{what}: interrupts were off");
            // Arm 1 ms out and wait (interrupts off) until the clock is 5 ms
            // past it, so the arming has run out by any source's rate bound.
            //
            // Then wait until its interrupt is pending before replacing it.
            // By the clock the arming has run out, but QEMU raises it from its
            // timer thread (see LATCH_NS), and reprogramming QEMU's PIT before
            // that thread got to it drops the old count's interrupt: there is
            // then no replaced arming's interrupt to see (loaded-host-tcg-smp8,
            // CI run 47262028457, "2 interrupts", both the new deadline's).
            let start = clock::now_ns();
            super::arm_at(start + 1_000_000);
            while clock::now_ns() < start + 6_000_000 {
                if events_now() == Some(Events::HpetOneShot) {
                    time::get().unwrap().hpet.as_ref().unwrap().counter();
                }
                core::hint::spin_loop();
            }
            assert!(
                pending_within(l, source_vector(e), LATCH_NS),
                "{what}: the arming 1 ms out was not pending 1 s later"
            );
            let start = clock::now_ns();
            // 50 ms leaves the stray's handler (taken just after sti, later
            // on a loaded host) well clear of any other event.
            let clear = super::other_due().is_none_or(|d| d > start + 50_000_000);
            super::arm_at(start + 100_000_000);
            cpu::interrupts_enable();
            assert!(
                wait_for_hook(5_000_000_000),
                "{what}: the deadline never fired"
            );
            set_hook(None);
            let at = HIT_NS.load(Ordering::SeqCst) - 1;
            assert!(
                at >= start + 100_000_000,
                "{what}: hook at +{} ns",
                at - start
            );
            let (f1, e1) = fires();
            let (_, _, s1, _) = hpet_retries();
            assert_eq!(
                e1,
                e0,
                "{what}: an early interrupt, by {} ns, at {:?}",
                super::LAST_EARLY.load(Ordering::SeqCst),
                super::rates()
            );
            assert_eq!(super::lapic_strays(), ls0, "{what}");
            if !clear {
                assert!(
                    attempts < 5,
                    "{what}: another timer event fell due in the window in {attempts} attempts"
                );
                crate::println!("ktest: {what}: another timer event fell due in the window; again");
                continue;
            }
            assert!(
                s1 > s0,
                "{what}: the replaced arming's interrupt was not seen as a stray ({} interrupts)",
                f1 - f0
            );
            crate::println!(
                "ktest: {what}: {} stray(s) from the replaced arming, none early",
                s1 - s0
            );
            break;
        }
    });
    assert!(n >= 1);
});

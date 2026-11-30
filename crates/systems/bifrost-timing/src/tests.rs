use super::*;
use alloc::vec::Vec;

#[test]
fn accuracy_levels_are_ordered_and_named() {
    assert!(AccuracyLevel::BusAccurate.satisfies(AccuracyLevel::CycleCounted));
    assert!(!AccuracyLevel::Functional.satisfies(AccuracyLevel::InstructionAccurate));
    for level in AccuracyLevel::ALL {
        assert_eq!(AccuracyLevel::from_name(level.name()), Some(level));
    }
    assert_eq!(AccuracyLevel::from_name("perfect"), None);
    assert_eq!(AccuracyLevel::CycleAccurate.interleave_bound(), Some(1));
    assert_eq!(AccuracyLevel::CycleCounted.interleave_bound(), None);
}

#[test]
fn clock_domains_convert_cycles_and_find_edges() {
    assert_eq!(ClockDomain::new("bad", 0), Err(ZeroDivider));
    let cpu = ClockDomain::new("cpu", 4).unwrap();
    assert_eq!(cpu.ticks(3), 12);
    assert_eq!(cpu.cycles_at(Timestamp(13)), 3);
    assert_eq!(cpu.next_edge(Timestamp(13)), Timestamp(16));
    assert_eq!(cpu.next_edge(Timestamp(16)), Timestamp(16));
    assert_eq!(cpu.hz(4_194_304), 1_048_576);
    assert_eq!(cpu.ticks(u64::MAX), u64::MAX);
}

#[test]
fn events_fire_in_time_order_then_scheduling_order() {
    let mut scheduler = Scheduler::new();
    scheduler.schedule_at(Timestamp(10), "b").unwrap();
    scheduler.schedule_at(Timestamp(5), "a").unwrap();
    scheduler.schedule_at(Timestamp(10), "c").unwrap();
    let cancelled = scheduler.schedule_in(7, "cancelled");
    assert_eq!(scheduler.cancel(cancelled), Some("cancelled"));
    assert_eq!(scheduler.cancel(cancelled), None);
    assert_eq!(scheduler.pop_due(Timestamp(4)), None);
    let mut fired = Vec::new();
    while let Some((time, event)) = scheduler.pop_due(Timestamp(100)) {
        fired.push((time.0, event));
    }
    assert_eq!(fired, [(5, "a"), (10, "b"), (10, "c")]);
    assert_eq!(scheduler.now(), Timestamp(10));
    assert!(scheduler.is_empty());
}

#[test]
fn time_never_moves_backwards_or_past_a_pending_event() {
    let mut scheduler = Scheduler::new();
    assert_eq!(scheduler.advance_to(Timestamp(20)), Timestamp(20));
    assert_eq!(
        scheduler.schedule_at(Timestamp(19), ()),
        Err(EventInPast {
            now: Timestamp(20),
            requested: Timestamp(19)
        })
    );
    assert!(scheduler.schedule_at(Timestamp(20), ()).is_ok());
    scheduler.schedule_in(10, ());
    assert_eq!(scheduler.advance_to(Timestamp(5)), Timestamp(20));
    scheduler.pop_due(Timestamp(20));
    assert_eq!(scheduler.advance_to(Timestamp(50)), Timestamp(30));
    assert_eq!(scheduler.next_time(), Some(Timestamp(30)));
}

/// Runs two counting processors to the end with the given quantum and returns the order in
/// which they observed a shared counter, which shows the interleaving.
fn interleave(quantum: u64, event_at: Option<u64>) -> Vec<(usize, u64)> {
    let interleaver = Interleaver::new(quantum);
    let mut times = [Timestamp(0), Timestamp(0)];
    let dividers = [2, 3];
    let mut scheduler = Scheduler::new();
    if let Some(at) = event_at {
        scheduler.schedule_at(Timestamp(at), ()).unwrap();
    }
    let mut log = Vec::new();
    let end = Timestamp(12);
    while let Some(slice) = interleaver.plan(&times, scheduler.next_time(), end) {
        let clock = ClockDomain::new("cpu", dividers[slice.processor]).unwrap();
        // Each processor runs whole cycles until the slice ends.
        while times[slice.processor] < slice.until {
            log.push((slice.processor, times[slice.processor].0));
            times[slice.processor] = times[slice.processor].saturating_add(clock.ticks(1));
        }
        let earliest = times.iter().copied().min().unwrap();
        scheduler.advance_to(earliest);
        while scheduler.pop_due(earliest).is_some() {
            log.push((usize::MAX, earliest.0));
        }
    }
    log
}

#[test]
fn interleaving_is_time_ordered_and_deterministic() {
    let fine = interleave(1, None);
    // With a one-tick quantum every cycle start appears in time order, lower index first.
    let mut sorted = fine.clone();
    sorted.sort_by_key(|&(processor, time)| (time, processor));
    assert_eq!(fine, sorted);
    assert_eq!(fine, interleave(1, None));
    let coarse = interleave(6, None);
    assert_eq!(&coarse[..3], &[(0, 0), (0, 2), (0, 4)]);
    assert_eq!(fine.len(), coarse.len());
}

#[test]
fn events_end_slices_and_are_delivered_once_every_processor_reaches_them() {
    let log = interleave(100, Some(5));
    let event = log.iter().position(|&(who, _)| who == usize::MAX).unwrap();
    assert_eq!(log[event], (usize::MAX, 6));
    assert!(log[..event].iter().all(|&(_, time)| time < 6));
    assert_eq!(log.iter().filter(|&&(who, _)| who == usize::MAX).count(), 1);
}

#[test]
fn planning_respects_quantum_level_and_end() {
    let end = Timestamp(10);
    assert_eq!(Interleaver::new(0).quantum(), 1);
    assert_eq!(
        Interleaver::for_level(AccuracyLevel::CycleAccurate, 64).quantum(),
        1
    );
    assert_eq!(
        Interleaver::for_level(AccuracyLevel::CycleCounted, 64).quantum(),
        64
    );
    let plan = Interleaver::new(64).plan(&[Timestamp(4), Timestamp(2)], None, end);
    assert_eq!(
        plan,
        Some(Slice {
            processor: 1,
            until: end
        })
    );
    let due = Interleaver::new(64).plan(&[Timestamp(4)], Some(Timestamp(1)), end);
    assert_eq!(due.map(|slice| slice.until), Some(Timestamp(5)));
    assert_eq!(Interleaver::new(1).plan(&[end, end], None, end), None);
    assert_eq!(Interleaver::new(1).plan(&[], None, end), None);
}

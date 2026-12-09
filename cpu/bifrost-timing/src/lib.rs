//! Time, accuracy levels and deterministic event scheduling for system emulation.
//!
//! Time is measured in ticks of one master clock per machine. Each [`ClockDomain`] runs at the
//! master rate divided by an integer, which describes the related clocks of most hardware
//! exactly: a CPU at master / 4, a video unit at master / 1, a sound unit at master / 8.
//! A [`Scheduler`] orders events by master time and then by the order they were scheduled, so
//! identical inputs replay identically. An [`Interleaver`] decides which of several processors
//! runs next and for how long, so multi-processor machines advance in time order.
#![no_std]

extern crate alloc;

use alloc::collections::BTreeMap;
use core::fmt;

/// How faithfully an execution reproduces timing. Each level includes the guarantees of the
/// levels before it.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum AccuracyLevel {
    /// Architectural results only. Instruction counts and timing are unspecified, and
    /// executors may batch, reorder or skip time between observable events.
    Functional,
    /// Instructions retire one at a time in program order, and budgets and events are
    /// observed at instruction boundaries.
    InstructionAccurate,
    /// Every instruction is charged its documented cycle cost, and time advances by that cost.
    /// Events are delivered at the first instruction boundary at or after their time.
    CycleCounted,
    /// Processors interleave at single-cycle granularity, so the effects of one processor are
    /// visible to another in the cycle in which they occur.
    CycleAccurate,
    /// Individual bus transactions, including wait states and contention, occur at their
    /// documented cycle within each instruction.
    BusAccurate,
}

impl AccuracyLevel {
    pub const ALL: [Self; 5] = [
        Self::Functional,
        Self::InstructionAccurate,
        Self::CycleCounted,
        Self::CycleAccurate,
        Self::BusAccurate,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Functional => "functional",
            Self::InstructionAccurate => "instruction-accurate",
            Self::CycleCounted => "cycle-counted",
            Self::CycleAccurate => "cycle-accurate",
            Self::BusAccurate => "bus-accurate",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.name() == name)
    }

    /// Whether an implementation providing `self` satisfies a request for `required`.
    pub fn satisfies(self, required: Self) -> bool {
        self >= required
    }

    /// The longest run, in master ticks, that an interleaver may give one processor before
    /// another observes its effects, or `None` when the level places no bound.
    pub const fn interleave_bound(self) -> Option<u64> {
        match self {
            Self::Functional | Self::InstructionAccurate | Self::CycleCounted => None,
            Self::CycleAccurate | Self::BusAccurate => Some(1),
        }
    }
}

impl fmt::Display for AccuracyLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// A point in master time.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Timestamp(pub u64);

impl Timestamp {
    pub const ZERO: Self = Self(0);

    #[must_use]
    pub const fn saturating_add(self, ticks: u64) -> Self {
        Self(self.0.saturating_add(ticks))
    }

    pub const fn ticks_since(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

/// A clock derived from the master clock by an integer divider.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ClockDomain {
    name: &'static str,
    divider: u64,
}

/// A clock divider of zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ZeroDivider;

impl fmt::Display for ZeroDivider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a clock divider must be at least 1")
    }
}

impl core::error::Error for ZeroDivider {}

impl ClockDomain {
    pub const fn new(name: &'static str, divider: u64) -> Result<Self, ZeroDivider> {
        if divider == 0 {
            return Err(ZeroDivider);
        }
        Ok(Self { name, divider })
    }

    pub const fn name(self) -> &'static str {
        self.name
    }

    pub const fn divider(self) -> u64 {
        self.divider
    }

    /// The master ticks that `cycles` of this clock take, saturating at the end of time.
    pub const fn ticks(self, cycles: u64) -> u64 {
        cycles.saturating_mul(self.divider)
    }

    /// The whole cycles of this clock completed by `time`.
    pub const fn cycles_at(self, time: Timestamp) -> u64 {
        time.0 / self.divider
    }

    /// The first edge of this clock at or after `time`.
    pub const fn next_edge(self, time: Timestamp) -> Timestamp {
        let rem = time.0 % self.divider;
        if rem == 0 {
            time
        } else {
            Timestamp(time.0.saturating_add(self.divider - rem))
        }
    }

    /// The frequency of this clock given the master frequency, in hertz, rounded down.
    pub const fn hz(self, master_hz: u64) -> u64 {
        master_hz / self.divider
    }
}

/// Identifies a scheduled event until it fires or is cancelled.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EventId {
    time: Timestamp,
    sequence: u64,
}

impl EventId {
    pub const fn time(self) -> Timestamp {
        self.time
    }
}

/// An event scheduled before the current time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventInPast {
    pub now: Timestamp,
    pub requested: Timestamp,
}

impl fmt::Display for EventInPast {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "event at tick {} is before the current tick {}",
            self.requested.0, self.now.0
        )
    }
}

impl core::error::Error for EventInPast {}

/// A deterministic queue of timed events.
///
/// Events fire in order of time and, at the same time, in the order they were scheduled.
#[derive(Clone, Debug)]
pub struct Scheduler<E> {
    now: Timestamp,
    sequence: u64,
    events: BTreeMap<EventId, E>,
}

impl<E> Default for Scheduler<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> Scheduler<E> {
    pub const fn new() -> Self {
        Self {
            now: Timestamp::ZERO,
            sequence: 0,
            events: BTreeMap::new(),
        }
    }

    pub const fn now(&self) -> Timestamp {
        self.now
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Schedules `event` at `time`, which may equal the current time but not precede it.
    pub fn schedule_at(&mut self, time: Timestamp, event: E) -> Result<EventId, EventInPast> {
        if time < self.now {
            return Err(EventInPast {
                now: self.now,
                requested: time,
            });
        }
        let id = EventId {
            time,
            sequence: self.sequence,
        };
        self.sequence += 1;
        self.events.insert(id, event);
        Ok(id)
    }

    /// Schedules `event` a number of master ticks after the current time.
    pub fn schedule_in(&mut self, ticks: u64, event: E) -> EventId {
        let time = self.now.saturating_add(ticks);
        self.schedule_at(time, event)
            .expect("a time after now is never in the past")
    }

    /// Removes a pending event and returns it, or `None` when it already fired or was cancelled.
    pub fn cancel(&mut self, id: EventId) -> Option<E> {
        self.events.remove(&id)
    }

    pub fn peek(&self) -> Option<(EventId, &E)> {
        self.events.iter().next().map(|(&id, event)| (id, event))
    }

    /// The time of the next pending event.
    pub fn next_time(&self) -> Option<Timestamp> {
        self.events.keys().next().map(|id| id.time)
    }

    /// Removes the next event due at or before `limit`, advancing the current time to it.
    pub fn pop_due(&mut self, limit: Timestamp) -> Option<(Timestamp, E)> {
        let (&id, _) = self.events.iter().next()?;
        if id.time > limit {
            return None;
        }
        let event = self.events.remove(&id)?;
        self.now = self.now.max(id.time);
        Some((id.time, event))
    }

    /// Advances the current time. Time never moves backwards, and it cannot pass a pending
    /// event, so the earliest pending event bounds the advance; the reached time is returned.
    pub fn advance_to(&mut self, time: Timestamp) -> Timestamp {
        let bound = self.next_time().map_or(time, |next| next.min(time));
        self.now = self.now.max(bound);
        self.now
    }
}

/// Why a time-bounded run stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    /// The run reached the end of its budget.
    Budget,
    /// A scheduled event is due.
    Event,
    /// The processor stopped on its own, for example on a halt or breakpoint.
    Processor,
}

/// The next slice of a multi-processor run: which processor runs and until when.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Slice {
    pub processor: usize,
    pub until: Timestamp,
}

/// Plans time-ordered slices for several processors that share a scheduler.
///
/// The processor furthest behind runs next, lowest index first on ties. Its slice ends at the
/// quantum, the next scheduled event, or the end of the run, whichever is earliest. A quantum
/// of 1 interleaves at single-tick granularity as [`AccuracyLevel::CycleAccurate`] requires.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Interleaver {
    quantum: u64,
}

impl Interleaver {
    /// A quantum of zero is treated as one tick, so every slice makes progress.
    pub const fn new(quantum: u64) -> Self {
        Self {
            quantum: if quantum == 0 { 1 } else { quantum },
        }
    }

    /// The finest interleaving that `level` allows, given the coarsest the machine accepts.
    pub const fn for_level(level: AccuracyLevel, coarsest: u64) -> Self {
        match level.interleave_bound() {
            Some(bound) if bound < coarsest => Self::new(bound),
            _ => Self::new(coarsest),
        }
    }

    pub const fn quantum(self) -> u64 {
        self.quantum
    }

    /// Plans the next slice, or returns `None` when every processor has reached `end`.
    pub fn plan(
        self,
        processors: &[Timestamp],
        next_event: Option<Timestamp>,
        end: Timestamp,
    ) -> Option<Slice> {
        let (processor, &start) = processors
            .iter()
            .enumerate()
            .filter(|(_, time)| **time < end)
            .min_by_key(|(index, time)| (**time, *index))?;
        let mut until = start.saturating_add(self.quantum).min(end);
        if let Some(event) = next_event {
            // Callers deliver due events before planning. An event that is already due still
            // leaves a slice of one tick, so a plan always makes progress.
            until = until.min(event.max(start.saturating_add(1)));
        }
        Some(Slice { processor, until })
    }
}

#[cfg(test)]
mod tests;

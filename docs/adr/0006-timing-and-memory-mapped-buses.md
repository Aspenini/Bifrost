# ADR 0006 — Timing, accuracy levels and memory-mapped buses

**Status** Accepted.

## Context

Bifröst measured execution only in instruction budgets. System emulation also needs a shared notion of time across processors and devices, a statement of how faithfully an executor reproduces timing, and guest memory in which addresses reach devices instead of pages.

## Decision

**Timing.** `bifrost-timing` is a `no_std` crate with no dependencies.

- Time is a `Timestamp` in ticks of one master clock. A `ClockDomain` divides the master clock by an integer, which describes the related clocks of most hardware exactly and keeps conversions free of rounding.
- `AccuracyLevel` names five ordered levels: functional, instruction-accurate, cycle-counted, cycle-accurate and bus-accurate. Each one documents what it guarantees and includes the guarantees of the levels before it. `satisfies` compares an implementation's level with a requirement, so a consumer can reject a combination instead of running it at the wrong level.
- `Scheduler` is a deterministic event queue. Events fire in time order and then in scheduling order, cancellation is by `EventId`, events cannot be scheduled in the past, and time cannot advance past a pending event.
- `Interleaver` plans multi-processor runs. The processor furthest behind runs next, lowest index first on ties, until its quantum, the next event or the end of the run. `Interleaver::for_level` uses a one-tick quantum for cycle-accurate and bus-accurate runs.

**Buses.** `bifrost-bus` depends on `bifrost-core` and implements `GuestMemory`.

- A `Bus` maps RAM, ROM and device regions. Overlapping regions, and RAM or ROM that is not a whole number of code pages, are rejected.
- A region can mirror its backing store across a larger window, charge wait states per access, refuse instruction fetches, and, for ROM, discard writes instead of faulting.
- Unmapped addresses either fault or float to a fixed byte. Fetches from unmapped addresses always fault.
- Accesses split at region and mirror boundaries. Writes are checked across every region before any byte changes, so a faulting write changes nothing. A device can still refuse its part after earlier parts were written, and the documentation of `Bus::write` says so.
- RAM and ROM pages report generations through `code_page`, including through mirrors, so translated code is cached and self-modifying writes are seen. Device regions are never cached.
- `Device::read` may have side effects. `Device::peek` reads without them for debuggers, and `Bus::peek` charges no wait states.
- Consumers recover their device state with `Bus::device_mut::<T>`.

## Consequences

Machines combine the scheduler, interleaver and bus without Bifröst knowing any machine. Wait states are reported to the caller rather than charged automatically, because only the machine knows which clock domain pays them.

The Cranelift backend still requires an `AddressSpace`. A machine that needs the JIT keeps RAM in an address space and reaches devices through service exits, while the bus serves interpreter-only and bus-accurate configurations. `RawInterpreter::retired_instructions` and `RawJit::retired_instructions` count the guest instructions that runs retire, including those before a service or fault exit, so a machine can pace time in instructions. Executors do not yet charge cycles per instruction. Cycle-counted execution needs per-instruction costs from the frontend, which is a later change to the frontend contract.

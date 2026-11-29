# ADR 0010 — Cycle-counted execution

**Status** Accepted. Completes the cycle-counted level of [ADR 0006](0006-timing-and-memory-mapped-buses.md). How runs reach deadlines is superseded by [ADR 0013](0013-side-exits-and-deadline-checks.md): blocks check the deadline between instructions, and `max_cycles_per_instruction` is no longer required.

## Context

Executors stopped only at instruction budgets, so a machine could not run a CPU until the next video, timer or audio event. `AccuracyLevel::CycleCounted` promises two things: every instruction advances time by its documented cost, and events are delivered at the first instruction boundary at or after their time. Many instruction costs depend on data, such as a branch that costs more when taken.

## Decision

- **The counter is guest state.** `RegisterLayout::with_cycle_counter` names a 64-bit integer register that counts clock cycles. `CustomState::cycles` reads it. Cycles live in thread state, so snapshots and save states keep them, and the JIT holds them in its frame like any other register.
- **Frontends charge costs in IR.** Each instruction adds its cost to the counter with `InstructionBuilder::charge_cycles`, or with `add_cycles` for a computed cost. Data-dependent costs are ordinary IR values chosen with `select`. `GuestFrontend::max_cycles_per_instruction` reports the largest cost any instruction can add.
- **Executors run to deadlines.** `RawInterpreter::run_until_cycle` and `RawJit::run_until_cycle` run until the counter reaches a deadline, the instruction budget is spent, or another exit occurs.
  - A run of `(deadline - now) / max_cost` instructions cannot pass the deadline, so blocks keep their full length until the final stretch, which is single-stepped. The run stops at the first instruction boundary at or after the deadline.
  - A reached deadline and a spent budget both return `ExitReason::BudgetExhausted`, and the counter tells them apart. `ExitReason` is not changed, so existing consumers need no update.
  - A frontend without costs, or a layout without a counter, makes the call fail with `ExecutionError::CyclesUnavailable`.
- **Accesses are timed.** Before every guest data access, both executors pass the cycle counter's current value to `GuestMemory::set_time`. The interpreter reads it from thread state, and compiled code from the register frame, where register writes land as they happen. A frontend that charges its cycles as an instruction progresses, rather than all at the end, therefore gives each access the cycle of its own bus cycle. Memories with devices bring them up to that cycle before the access, so register reads see current state and writes take effect at the right time. Instruction fetches are not timed.

## Alternatives considered

- **A dedicated IR cycle operation with early block exits.** It would change the IR, both backends and the verifier, and it would add a check after every instruction in compiled code.
- **Checking the deadline only between blocks.** It can overshoot by a whole block, which breaks the cycle-counted guarantee.

## Consequences

Machines schedule events with `bifrost-timing` and run each CPU to the next event time. The cost of exactness is single-stepping only within one maximum instruction cost of each deadline. Service instructions are charged by the embedder, which performs them. Accesses are timed to the cycle that the frontend has charged before each one. Contention between several bus masters is not modelled.

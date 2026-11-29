# ADR 0011 — The SM83 frontend

**Status** Accepted.

## Context

The Game Boy and Game Boy Color are the next systems for Panini. Their CPU is the Sharp SM83, an 8-bit core related to the 8080 and Z80. A Game Boy machine needs cycle-counted execution ([ADR 0010](0010-cycle-counted-execution.md)), because video, timers and audio advance with the CPU clock.

## Decision

`bifrost-arch-sm83` implements `GuestFrontend` with public Bifröst APIs only.

- **State.** `A`, `F`, `B`, `C`, `D`, `E`, `H`, `L`, `SP`, the interrupt master enable and a 64-bit T-cycle counter are custom registers. The counter is the layout's cycle counter, so all eleven fit the JIT frame.
- **Configuration.** The descriptor has DMG and CGB revisions. The `double-speed` extension is available from CGB, and the machine reads it when handling `STOP`.
- **Coverage.** All 245 defined unprefixed opcodes and all 256 `CB` opcodes are lifted, with flags, 16-bit wrapping and documented costs. `HALT`, `STOP`, `EI` and `RETI` are service exits, because they depend on the machine's interrupt controller. `return_from_interrupt` and `dispatch_interrupt` perform the CPU's side of `RETI` and of interrupt entry for the machine. The eleven undefined opcodes fault as illegal instructions.
- **Costs.** Each instruction charges its T-cycle cost as it progresses: its fetch first, then 4 T-cycles for each memory access, so `GuestMemory::set_time` reports the end of the access's M-cycle. Unconditional stack accesses are timed. Conditional calls and returns charge their taken or not-taken total without timing their stack accesses. Conditional jumps, calls and returns select their taken or not-taken cost. The largest cost is 24, a taken `CALL`.
- **Conditional stack access.** IR has no conditional stores, and the JIT compiles one block per instruction run. A not-taken `CALL cc` therefore writes its return address to `SCRATCH`, just past the 16-bit address space, and a not-taken `RET cc` reads from there. Guest-visible memory, including I/O registers with access side effects, is never touched by a branch that is not taken. Machines map a small read-write region at `SCRATCH`.
- **Tests.** Tests compare the frontend with an independent reference model on both backends:
  - every ALU form, every `CB` opcode, `DAA` for every input, increments, rotates and 16-bit arithmetic;
  - the documented cost of every opcode, taken and not taken;
  - hand-written programs for loads, the stack, calls, returns, jumps and wrapping;
  - random straight-line programs, which must produce identical state and memory on the interpreter and the JIT.

## Consequences

A Game Boy machine can run the CPU to each video or timer event with `run_until_cycle` on either backend. The machine still owns `HALT` behaviour, including the HALT bug, the one-instruction delay of `EI`, interrupt priority, `STOP` and the CGB speed switch. Accesses are timed to the end of their M-cycle. Instructions with internal delay cycles, such as `PUSH` and `CALL`, time their stack writes up to 4 T-cycles early.

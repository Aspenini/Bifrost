# ADR 0011 — The SM83 frontend

**Status** Accepted. Conditional stack access is superseded by [ADR 0013](0013-side-exits-and-deadline-checks.md).

## Context

The Game Boy and Game Boy Color are the next systems for Panini. Their CPU is the Sharp SM83, an 8-bit core related to the 8080 and Z80. A Game Boy machine needs cycle-counted execution ([ADR 0010](0010-cycle-counted-execution.md)), because video, timers and audio advance with the CPU clock.

## Decision

`bifrost-arch-sm83` implements `GuestFrontend` with public Bifröst APIs only.

- **State.** `A`, `F`, `B`, `C`, `D`, `E`, `H`, `L`, `SP`, the interrupt master enable and a 64-bit T-cycle counter are custom registers. The counter is the layout's cycle counter, so all eleven fit the JIT frame.
- **Configuration.** The descriptor has DMG and CGB revisions. The `double-speed` extension is available from CGB, and the machine reads it when handling `STOP`.
- **Coverage.** All 245 defined unprefixed opcodes and all 256 `CB` opcodes are lifted, with flags, 16-bit wrapping and documented costs. `HALT`, `STOP`, `EI` and `RETI` are service exits, because they depend on the machine's interrupt controller. `return_from_interrupt` and `dispatch_interrupt` perform the CPU's side of `RETI` and of interrupt entry for the machine. The eleven undefined opcodes fault as illegal instructions.
- **Costs.** Each instruction charges its T-cycle cost as it progresses: its fetch first, then 4 T-cycles for each memory access, so `GuestMemory::set_time` reports the end of the access's M-cycle. Stack accesses are timed, including those of conditional calls and returns, which charge 12 (`CALL cc`) or 8 (`RET cc`) T-cycles before deciding. The largest cost is 24, a taken `CALL`.
- **Conditional stack access.** A not-taken `CALL cc` or `RET cc` leaves the block with `Op::ExitIf` before touching the stack ([ADR 0013](0013-side-exits-and-deadline-checks.md)). Originally, before IR had side exits, a not-taken branch redirected its stack access to a scratch region past the 16-bit space that machines had to map.
- **Tests.** Tests compare the frontend with an independent reference model on both backends:
  - every ALU form, every `CB` opcode, `DAA` for every input, increments, rotates and 16-bit arithmetic;
  - the documented cost of every opcode, taken and not taken;
  - hand-written programs for loads, the stack, calls, returns, jumps and wrapping;
  - random straight-line programs, which must produce identical state and memory on the interpreter and the JIT.

## Consequences

A Game Boy machine can run the CPU to each video or timer event with `run_until_cycle` on either backend. The machine still owns `HALT` behaviour, including the HALT bug, the one-instruction delay of `EI`, interrupt priority, `STOP` and the CGB speed switch. Accesses are timed to the end of their M-cycle. Instructions with internal delay cycles, such as `PUSH` and `CALL`, time their stack writes up to 4 T-cycles early.

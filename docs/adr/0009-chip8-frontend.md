# ADR 0009 — The CHIP-8 frontend

**Status** Accepted.

## Context

The custom-architecture contract of [ADR 0004](0004-custom-architectures-and-execution-policy.md) and the configuration model of [ADR 0005](0005-composable-cpu-configuration.md) needed a complete consumer to prove them. CHIP-8 is small, fully documented in public sources, and its programs can be written by hand, so its tests need no third-party ROMs.

## Decision

`bifrost-arch-chip8` implements `GuestFrontend` using only public Bifröst APIs. It is an instruction-set crate like the x86-64 and AArch64 frontends and contains no machine.

- **State.** `V0`–`VF`, `I`, the stack pointer and the delay and sound timers are custom registers. The return stack is guest memory at `STACK_BASE`, outside the 4 KiB CHIP-8 range, so all twenty registers fit the JIT frame.
- **Configuration.** The descriptor has COSMAC VIP and SUPER-CHIP 1.1 revisions, a `schip` extension available from SUPER-CHIP 1.1, and six quirk options whose defaults differ by revision. This exercised per-revision option defaults, which were added to `bifrost-arch` for it. `Chip8::new` copies the resolved quirks into plain fields.
- **Lowering.** Arithmetic, flags, skips, calls, computed jumps, font addressing, BCD and register loads and stores are IR. The machine handles everything that touches devices or needs its state as `Service` exits: display operations, key tests and waits, random numbers and the SUPER-CHIP flag registers. These are `00E0`, `DXYN`, `EX9E`, `EXA1`, `FX0A`, `CXNN`, the SUPER-CHIP scroll and resolution instructions, `FX75` and `FX85`. Undefined opcodes and `0NNN` fault as illegal instructions.
- **Tests.** Tests run hand-assembled programs on the interpreter and the Cranelift JIT and require identical registers, PC, RAM and exits. They cover flag ordering, every quirk, calls and skips, BCD and fonts, timers and services, self-modifying stores and faults.

Writing the frontend exposed two gaps that were fixed in Bifröst rather than worked around:
- IR division is defined only on 64-bit integers, so the frontend widens before dividing.
- Executors discarded the instructions retired before a service exit. `retired_instructions` now reports them, which machines need to pace time.

## Consequences

Machines built on CHIP-8, such as Panini Emulator's, own display, input, timers, sound and randomness. They need no interpreter of their own. XO-CHIP, with 64 KiB addressing, audio patterns and planes, is not described yet. It would be a further revision and extension of the same descriptor.

# ADR 0013 — Side exits and deadline checks

**Status** Accepted. Amends [ADR 0010](0010-cycle-counted-execution.md) and [ADR 0011](0011-sm83-frontend.md).

## Context

Three weaknesses shared a cause: a translated block could only leave at its end.

- **No conditional effects.** IR had no way to skip part of an instruction. The SM83 frontend made a not-taken `CALL cc` write its return address to a scratch region past the 16-bit space, and every Game Boy machine had to map that region and save it in its states.
- **Fragmented timed runs.** Compiled code could not stop at a cycle deadline, so `run_until_cycle` cut runs to `(deadline - now) / max_cost` instructions and single-stepped the last stretch. Each shortened run needed its own block, and most Game Boy runs never reached the JIT ([ADR 0012](0012-tiered-jit-and-generation-keyed-caches.md)).
- **Interrupt latency.** A write that made an interrupt pending, such as to `IE` or `IF`, took effect only when the run reached its deadline, possibly hundreds of cycles later.

## Decision

- **`Op::ExitIf { condition, target }`.** When the `I1` condition holds, the block ends and the thread continues at the `GuestAddress` target. The instruction that holds the exit retires, and its later operations and the block's later instructions do not run. The interpreter returns a dispatch, and compiled code returns the new `BlockExit::SideExit { pc, next }`. Runtimes count it like a dispatch at the end of a shorter block.
- **`Op::Deadline { out }`.** It reads the run's cycle deadline as `I64`, or `u64::MAX` for an untimed run. In compiled code the deadline lives in the register frame, so it can change during the block.
- **Deadline checks.** For a frontend whose layout has a cycle counter, the runtime inserts a check after every instruction of a block it compiles, except the last: read the counter, read the deadline, and side-exit to the next instruction when the deadline is reached. Blocks are translated once at full length and every timed run uses them, so the per-limit variants and the single-stepped final stretch are gone. `max_cycles_per_instruction` is informational. Untimed runs see `u64::MAX`, and the check never fires. The interpreter can stop after any instruction, so it compares the counter with the deadline natively instead of running the inserted checks.
- **Deadline requests.** `GuestMemory::take_deadline_request` returns a cycle at which the current run should stop. Both executors poll it after each guest data access, and a request only brings the deadline closer. With a request for the current cycle, the run ends after the writing instruction.
- **The SM83 frontend uses side exits.** `CALL cc` and `RET cc` charge 12 or 8 T-cycles, side-exit when not taken, and otherwise perform timed stack accesses. `SCRATCH` is removed.

## Alternatives considered

- **Multi-block IR with branches.** It is more general, but it needs control-flow-aware verification, lowering and analysis. Side exits cover conditional effects and deadline checks with one operation, and they keep a block straight-line for later optimization passes.
- **Checking deadlines only in the interpreter.** It keeps short timed runs out of the JIT.

## Consequences

The Game Boy no longer maps or saves a scratch region, and its state version is 2. Its hardware requests a deadline at the current cycle when a write makes an interrupt pending, and at the next device event when an I/O write brings that event closer, so timer and LCD reprogramming are also exact.

Compiled timed code pays one compare and branch per instruction. In exchange, it runs whole blocks up to the deadline. On the machine that measured ADR 0012, Pokémon Blue's first ten emulated seconds went from 1.42 s to 1.04 s on the JIT, and block lookups fell from 555,000 to 227,000. The interpreter was unchanged at about 1.5 s, and the output is identical.

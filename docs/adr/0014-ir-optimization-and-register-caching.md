# ADR 0014 — IR optimization and register caching

**Status** Accepted.

## Context

Frontends lift each guest instruction on its own, so blocks repeat work. An instruction reads a register that the previous one just wrote, operands are often constants, and generic flag code computes values that nothing uses. Neither backend optimized IR. The JIT also stored every register write to the frame and loaded every read back from it.

## Decision

- **Shared constant semantics.** `bifrost_ir::eval` defines the integer semantics of `Int`, `Compare` and `Shift` on constant bits. The interpreter evaluates with it, so folded constants and interpreted results agree by construction.
- **`bifrost_ir::optimize`.** A block-local pass that:
  - folds operations on constants;
  - simplifies identities such as `x + 0`, `x & 0`, `x ^ x` and selects with a constant condition;
  - removes side exits whose condition is constant false;
  - removes pure operations whose results are unused.
  It never removes or moves register writes, memory accesses, guards, helpers or exits, so a block can still stop after any instruction with precise state. Every guest instruction keeps at least one operation, so instruction counts and retirement do not change. Both executors optimize every block they lift. Across all blocks lifted from Pokémon Blue's first 32 KiB, it removes 11% of operations.
- **Register caching in compiled code.** The Cranelift lowering keeps scalar registers in SSA values within a block. Reads after a write or read use the value, and only the last write of each register reaches the frame. Dirty registers are stored on every return from the block, which includes side exits and faults, so state stays precise. Before a state helper, they are stored, and the cache is dropped after it. Before a memory access, only the cycle counter is stored, because accesses are timed from the frame.
- **Declared register widths in compiled code.** A custom register narrower than its IR type, such as a 4-bit register held in `I8`, is masked to its declared bits when written, as the thread state does. Before this, compiled code that read such a register back within the same block saw the unmasked value, and the interpreter did not.

## Alternatives considered

- **Removing register writes in IR across instructions.** It is not sound for the interpreter, which can stop between any two instructions, and deadline checks put a side exit between instructions anyway. Holding writes back until an exit belongs in the backend, where each exit path can store what it needs.

## Consequences

The loop kernels in `benches/execution.rs` run at about the same speed: each iteration is one short block, and returning to the dispatcher dominates. Longer blocks do fewer frame accesses, and the interpreter evaluates fewer operations. Pokémon Blue's time is unchanged, because the CPU is not where it spends its time. Dispatch between blocks is the next cost to measure.

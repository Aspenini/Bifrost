# ADR 0012 — Tiered JIT and generation-keyed caches

**Status** Accepted.

## Context

Pokémon Blue on Panini's Game Boy ran about 18 times slower on the JIT than on the interpreter. Profiling showed three causes, which compounded each other:

- **Every lookup miss compiled.** The JIT cache held 256 blocks, and each miss went through Cranelift. The game's working set is larger, so it thrashed at 6,000–14,000 compiles per emulated second.
- **Deadline steps multiplied blocks.** Cycle deadlines cut runs into short instruction limits. Compiled code always runs to the end of its block, so each `(pc, limit)` pair needed its own compiled variant. The interpreter, which can stop after any instruction, reuses one complete block for every shorter limit.
- **Bank switches evicted code.** Translations were keyed by PC alone. Switching ROM banks made the cached code stale, the lookup evicted it, and switching back translated it again.

## Decision

- **Generation-keyed entries.** Translations are keyed by entry PC, lift limit and the generation of the code page at the entry. Code for different banks at the same address coexists, and switching back finds it valid. Translations of code that will not return, such as rewritten RAM, age out through the LRU instead of being evicted on lookup.
- **Tiered compilation.** `RawJit::set_tiering(Some(threshold))` interprets blocks until a complete block that fits the requested run has executed `threshold` times, and then compiles it. Runs cut short inside a block stay interpreted and reuse the interpreter's complete blocks. Compile errors still surface, when the block first becomes hot. `RawJit` compiles on first use unless tiering is set, so its existing behaviour and contract are unchanged.
- **The engine tiers.** `raw::Engine` enables tiering with a threshold of 50 executions, and the JIT cache default grows from 256 to 1,024 blocks.
- **Diagnostics.** `raw::Engine::cache_stats` reports translation reuse, so machines can show how well a guest's code caches.

## Consequences

Pokémon Blue's first ten emulated seconds took 18.6 s on the JIT and now take 1.37 s, slightly faster than the interpreter. The output is identical.

For the Game Boy, most runs still end within a few instructions of a cycle deadline and are interpreted. The JIT's gain there is limited until deadlines leave longer straight runs. The remaining time is spent in the machine's devices rather than the CPU.

Direct `RawJit` users who enable tiering trade earlier compile errors for faster startup.

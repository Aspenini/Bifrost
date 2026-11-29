# ADR 0016 — Measured dispatch and memory costs

**Status** Accepted.

## Context

Compiled blocks return to the runtime after every block, and every guest data access calls back into the runtime. Block linking and an inline fast path for memory are the usual remedies. Both are large changes that touch the cache contract and the memory contract, so the costs were measured first.

`benches/execution.rs` gained `arm64-alu-long`, which does the work of `arm64-alu` six times per loop iteration. The two kernels run the same number of blocks, and the long one runs four times the guest instructions. The difference between them is the cost of block bodies, and the rest is the cost of entering and leaving blocks.

## Findings

- **Step tracing was the per-instruction cost.** For every guest instruction, the JIT and the interpreter recorded a `TraceEvent::Step` through a virtual call, even into the unit trace sink, which discards it. That was about 1 ns per guest instruction: as much as the compiled block body.
- **Lookups used a cryptographic hash.** The translation cache indexed blocks by SipHash, and validating a block read the entry page from memory twice.
- **About 30 ns per block remains.** With the fixes below, `arm64-alu` and `arm64-alu-long` take the same time per loop iteration. Compiled ALU code is nearly free, and every iteration's cost is the dispatch: cache lookup, page validation, frame setup, the call, and storing the frame.
- **A data access costs about 17 ns.** `arm64-copy` does two accesses per iteration, and each goes through the runtime callback.

## Decision

- **`TraceSink::records_steps`.** Sinks report whether they keep step events. The default is `true`, and the unit sink returns `false`. Executors skip step events for sinks that do not record them, and always record faults.
- **A multiplicative hash for the translation cache.** Keys are integers, and guest-chosen collisions only slow that guest's own lookups.
- **The cache validates a block against the entry page it has already read.**
- **Block linking and a memory fast path are deferred.**
  - Linking would remove most of the remaining 30 ns per block, but compiled code would have to count retired instructions, honour budgets and deadlines, and validate page generations itself.
  - A fast path needs a new `GuestMemory` contract for host-backed pages, and `AddressSpace` would have to give up a new generation on every write, which it documents. Its pages may also be unmaterialized or loaned.
  - Neither helps Panini's Game Boy, whose memory is device-mapped and whose time goes to its devices.
  - Both are the next steps when a guest that is bound by its CPU or by RAM needs them.

## Consequences

JIT throughput, best of three runs before and after:

| Kernel | Before | After | Speed-up |
| --- | --- | --- | --- |
| `arm64-alu` | 42.9 µs | 33.8 µs | 1.27× |
| `arm64-alu-long` | 57.9 µs | 33.9 µs | 1.71× |
| `arm64-copy` | 81.4 µs | 62.2 µs | 1.31× |
| `arm64-fp` | 254.9 µs | 234.4 µs | 1.09× |
| `x86-alu` | 43.1 µs | 32.3 µs | 1.33× |
| `x86-copy` | 81.0 µs | 66.9 µs | 1.21× |

The interpreter is unchanged within noise. Traces that record steps cost what they did before.

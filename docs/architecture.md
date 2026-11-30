# Architecture

Consumers can select the core state, IR, memory, codegen, scheduling, or host traits directly as Cargo dependencies. The runtime profile composes capability reporting. The CLI consumes the runtime and remains outside the library dependency graph.

`bifrost-core` has no library dependencies. IR, memory, and host contracts depend on core. Codegen consumes verified IR, while the executor contract works with guest thread state. The x86-64 decoder and lifter are independent of the interpreter. The raw SDK composes the frontend and interpreter through additive runtime features. Capability reporting tracks compilation, implementation, host availability and validation independently.

## Repository layout

Crates live under `crates/` in one folder per role. The workspace includes every crate under `crates/*/*`, so a new crate joins it by being placed in its folder.

| Folder | Crates | Role |
| --- | --- | --- |
| `core` | `bifrost-core`, `bifrost-ir`, `bifrost-memory`, `bifrost-executor` | Guest state, the IR, guest memory and the executor contract |
| `guests` | `bifrost-arch`, `bifrost-arch-chip8`, `bifrost-arch-sm83`, the x86-64 and ARM64 decoders and lifters | Guest CPUs: configuration and frontends that lift to IR |
| `backends` | `bifrost-interpreter`, `bifrost-codegen`, `bifrost-codegen-clif` | Running IR: the interpreter and the Cranelift JIT |
| `hosts` | `bifrost-host` and its Linux, macOS and Windows adapters | Executable memory and other host services |
| `os` | `bifrost-os-*`, `bifrost-loader*`, `bifrost-vfs`, `bifrost-sysops`, `bifrost-abi`, `bifrost-bridge` | Guest operating systems, executable loaders and native calls |
| `systems` | `bifrost-timing`, `bifrost-bus`, `bifrost-graphics`, `bifrost-shader`, `bifrost-cache` | Pieces for emulated machines |
| `runtime` | `bifrost-runtime`, `bifrost-ffi` | The embedding API and its C interface |
| `testkit` | `bifrost-testkit` | Shared test fixtures |

## Raw execution pipeline

1. **Decode.** `bifrost-decoder-x86` wraps iced-x86 for the documented subset. `bifrost-decoder-arm64` decodes A64 words by instruction class: system, SIMD, floating point, integer, memory and branch.
2. **Lift.** Each lifter turns one decoded instruction into a single-block IR function. `lift_block_limited` joins fall-through instructions into one straight-line block with `BlockBuilder`. The ARM64 lifter is split by the same classes, and its `Builder` emits the shared operation patterns.
3. **Verify.** `IrFunction::verify` checks types, guards, PC order and exits, and returns an immutable view that backends accept.
4. **Execute.** `bifrost-interpreter` evaluates verified blocks one guest instruction at a time. `bifrost-codegen-clif` lowers a block to host code with a frame of guest registers, one runtime callback for memory and helpers, and a map from host offsets to guest PCs.
5. **Dispatch.** `bifrost-runtime::raw` caches verified or compiled blocks per executor and checks the generation of every code page before reuse. It runs blocks within the instruction budget and translates service exits and helper failures into typed results.

Instructions that IR does not express directly take one of two forms. An `Op::Helper` runs frontend code on the thread's registers inside the block, as the ARM64 floating-point and CRC32 instructions do through `Arm64Helpers`. An `Exit::Service` ends the block before an instruction that the embedder handles, such as an ARM64 supervisor call, counter read or pointer-authentication request.

## Custom architectures

A crate outside Bifröst adds an architecture by implementing `bifrost_ir::GuestFrontend`. It declares a `RegisterLayout` through `GuestTarget::custom`, lifts instructions with `InstructionBuilder` and `lift_straight_line`, and its threads hold `CpuState::Custom`. `RawInterpreter::with_frontend` and `RawJit::with_frontend` run it with the same block cache, budgets, faults and service exits as the built-in guests. `ExecutionPolicy` and `raw::strategy_availability` select a backend explicitly and reject unavailable ones. See [ADR 0004](adr/0004-custom-architectures-and-execution-policy.md).

A frontend describes the family's revisions, extensions and quirks with a `bifrost_arch::ArchitectureDescriptor` and resolves the consumer's `CpuConfig` once, when it is constructed. See [ADR 0005](adr/0005-composable-cpu-configuration.md).

`bifrost-arch-chip8` is a complete custom frontend built this way. It runs on both backends and leaves display, input and timers to the embedding machine. See [ADR 0009](adr/0009-chip8-frontend.md).

`bifrost-arch-sm83` lifts the Game Boy's SM83 with per-instruction cycle costs for cycle-counted machines. See [ADR 0011](adr/0011-sm83-frontend.md).

## Systems

`bifrost-timing` gives machines a master timebase, accuracy levels, a deterministic event scheduler and a time-ordered interleaver for several processors. `bifrost-bus` maps RAM, ROM and devices into guest memory for the interpreter. See [ADR 0006](adr/0006-timing-and-memory-mapped-buses.md).

Frontends that count cycles charge each instruction's cost to a cycle counter register, and `run_until_cycle` stops a CPU at the first instruction boundary at or after a deadline, on the interpreter and the JIT. See [ADR 0010](adr/0010-cycle-counted-execution.md).

Translations are keyed by the generation of their entry page, so code in switched banks stays cached. Machines run a tiered JIT through `raw::Engine`, which interprets blocks until they are hot. See [ADR 0012](adr/0012-tiered-jit-and-generation-keyed-caches.md).

`Op::ExitIf` ends a block early, so frontends express conditional effects and compiled blocks check cycle deadlines between instructions. Guest memory can end a run after a write that makes an interrupt due. See [ADR 0013](adr/0013-side-exits-and-deadline-checks.md).

Both executors run `bifrost_ir::optimize` on every block, and compiled code keeps registers in SSA values within a block. See [ADR 0014](adr/0014-ir-optimization-and-register-caching.md). The built-in instruction sets run as frontends, like custom ones ([ADR 0015](adr/0015-built-in-isas-as-frontends.md)). [ADR 0016](adr/0016-measured-dispatch-and-memory-costs.md) records what dispatch and memory accesses cost.

`bifrost-sysops` expresses host services as typed operations that a `HostAdapter` performs: the sandboxed `StdHost`, the deterministic `VirtualHost`, or a `Replay` of a recorded `Journal`. See [ADR 0007](adr/0007-system-operations-and-host-adapters.md).

`bifrost-graphics`, `bifrost-shader` and `bifrost-cache` give machines optional video output, a guest shader IR with a WGSL backend, and artifact caches keyed by everything that determines an artifact. See [ADR 0008](adr/0008-graphics-shaders-and-caching.md).

The process runner and the ABI bridge intercept syscalls, import thunks and native entries between blocks. See [ADR 0003](adr/0003-blocks-helpers-and-service-exits.md).

See [ADR 0001](adr/0001-public-traits.md) for contract decisions, [ADR 0002](adr/0002-cranelift-block-abi.md) for the JIT frame and memory callback, and [IR v1](ir-spec.md) for the current verifier rules.

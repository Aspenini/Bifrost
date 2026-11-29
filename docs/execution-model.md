# Execution model

## Preparing executable sessions

Rust embedders can reuse a `RuntimeProfile` to call `prepare_linux` or `prepare_windows` explicitly. Preparation selects the backend, validates image metadata, resolves PE imports, and maps a private guest address space. It returns a `PreparedProcess` before the first guest instruction. Loaded bytes are copied into guest memory, so the caller may release the source image after preparation.

Call `PreparedProcess::run` with a trace sink. The session retains its selected backend and thread snapshots after exit, fault, or budget exhaustion. A prepared session runs once. The `run_linux` and `run_windows` convenience functions use the same session API.

### Cooperative Linux threads

Before running a Linux process, a Rust embedder can call `add_linux_thread(entry, argument)` to attach a thread in the same guest address space. The entry must be executable and receive its one integer argument in RDI. It starts with its own empty guarded stack and must terminate through a syscall. The process supports up to 64 threads including the initial thread. The CLI and C API use the initial thread only.

The runtime visits runnable threads in registration order, giving each up to 64 guest instructions or service boundaries per turn. Syscalls and import thunks are dispatched between blocks. Linux `sched_yield` ends the turn early. All threads share one instruction budget, address space, JIT cache, and Linux provider. `gettid` returns the active thread's synthetic ID. `exit` retires the current thread. When every thread retires, the session returns the initial thread's status. `exit_group` returns its own status and stops the other threads. A fault or budget exhaustion stops the entire session. The `threads()` method exposes the resulting statuses and CPU states.

This mode serializes guest execution on one host thread. Guest-created threads, futexes, TLS setup, and signal delivery remain future extensions. The Windows guest provider continues to run one guest thread.

`CpuState::encode_snapshot` and `CpuState::decode_snapshot` preserve modeled x86-64 and ARM64 registers, including vector register bits. Version 1 starts with `BFRS`, a version byte, an ISA byte (1 for x86-64 or 2 for ARM64), and two reserved zero bytes. The payload contains the fields of the corresponding CPU state in declaration order, with no padding and all numeric fields in little-endian order. The decoder requires the exact payload size. These snapshots cover CPU registers. Memory, provider state, and scheduling are separate.

## Raw execution

### Choosing an API

- **`raw::Engine`** is the primary API for machines. It takes an `ExecutionPolicy`, falls back to the next strategy when the first cannot start, keeps translations between runs while the machine owns its memory, tiers the JIT, and runs to cycle deadlines.
- **`RawInterpreter` and `RawJit`** are the building blocks under it. Use them when a run needs a trace sink, borrowed memory or direct control of caching and tiering.
- **`ExecMode`** is shorthand for a policy: `ExecutionPolicy::from(mode)`. `RuntimeProfile::select_execution` resolves it through the same policy resolution as the engine.
- **The process runner** runs hosted Linux ELF and Windows PE programs and steps blocks itself, so it can intercept system calls between them.

Every executor runs a `GuestFrontend`. The built-in instruction sets are `raw::X86_64Frontend` and `raw::Arm64Frontend` ([ADR 0015](adr/0015-built-in-isas-as-frontends.md)).

### Running code

The raw SDK runs the documented [x86-64](x86-64-subset.md) and [ARM64](arm64-subset.md) scalar subsets. Enable the required guest feature and either `interp` or `jit-cranelift`. Both `bifrost_runtime::raw::RawInterpreter` and `bifrost_runtime::raw::RawJit` select the frontend from a bare `GuestTarget`. The caller owns guest memory and thread state, supplies the entry PC and optional trace sink, and sets the instruction budget. The `x86` module also supplies convenience constructors for older callers.

The runtime lifts straight-line blocks of up to 32 instructions from executable guest pages, verifies them, then interprets the IR or runs the corresponding host code. A block ends after a branch, call, return, fault or service instruction, after an ARM64 ISB, before an instruction that cannot be fetched or lifted, and at the remaining instruction budget. `run` repeats until a guest fault, a service exit, a typed error, or exhaustion of the instruction budget, and it stops after exactly the budgeted number of instructions. `step` runs one instruction and returns the next guest PC. A fault or error inside a block reports the PC of the instruction that stopped, with the effects of earlier instructions committed. Both backends record one trace step per instruction for sinks whose `records_steps` is true. The next fetch after the last instruction in a buffer follows guest memory permissions.

An AArch64 `SVC` returns `ExitReason::Arm64SupervisorCall` with the instruction address and 16-bit immediate on both backends. The runtime records the instruction in the trace and preserves the register state and pending fault. The caller applies its own ABI and advances the guest PC to resume.

The supported AArch64 pointer-authentication instructions return `ExitReason::Arm64PointerAuth` with their decoded operands and instruction address. The caller provides the guest pointer-authentication policy and updates CPU state before resuming. Both backends pass the request out before modifying registers.

The standalone `bifrost-interpreter` executes verified IR directly. Each step covers the consecutive operations at one PC within a block, with the terminator included if it has that PC. Block parameters transfer as raw typed bits and budget exits preserve the frame. An instruction frontend puts faulting checks and accesses before architectural writes to give precise restart state.

`RuntimeProfile::select_execution` resolves `Auto` to JIT when the bare scalar target and system executable-memory policy permit it, then to the interpreter if enabled. `RuntimeProfile::strategy_availability` reports the same decision for any policy. JIT publication errors remain typed during execution. The system publishers target Windows and Linux on x86-64 and ARM64. See [ADR 0002](adr/0002-cranelift-block-abi.md) for memory and exit handling.

Both executors keep a least-recently-used translation cache. The JIT and the interpreter each hold up to 1024 blocks per executor by default. A lookup uses the guest PC, the block's instruction limit, and the generation of every code page the block touches, as reported by `GuestMemoryRead::code_page`. The JIT also checks the address-space identity, and a replaced address space clears its cache. Guest ISA, feature profile, compiler version and lowering options are fixed by the executor instance. A changed, protected or unmapped code page causes the affected block to be discarded before it can run. Exclusive access to guest memory covers both the generation check and execution. A memory implementation that does not report page generations is translated on every visit. Use `set_cache_capacity(0)` to run without caching and `cache_stats()` to observe reuse. See [ADR 0003](adr/0003-blocks-helpers-and-service-exits.md).

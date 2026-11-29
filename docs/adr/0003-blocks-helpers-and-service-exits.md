# ADR 0003 — Straight-line blocks, IR helpers and service exits

**Status** Accepted. Replaces the single-instruction block rule of [ADR 0002](0002-cranelift-block-abi.md).

## Context

The raw executors lifted, verified and dispatched one guest instruction at a time. Each JIT block covered one instruction, so every instruction returned to the dispatcher for a cache lookup and a page-generation check. The interpreter had no cache and lifted every instruction again on every visit. ARM64 floating-point arithmetic, CRC32, supervisor calls, counter reads and pointer authentication left the lifter as `LiftError` values. The runtime then ran the instruction or produced the exit itself, so the JIT never compiled these instructions and the IR did not describe them.

## Decision

**Blocks.** `InstructionLifter::lift_block_limited` lifts a straight-line run of at most 32 instructions, joined by `bifrost_ir::BlockBuilder`. A block ends after an instruction whose exit is not a constant fall-through, before an instruction that cannot be fetched or lifted, at the limit, and after an ARM64 ISB. Only a failure at the first instruction is reported as an error. Each instruction keeps at least one operation at its PC, so `IrBlock::instruction_pcs` counts guest instructions.

**Precise state.** Both backends commit each instruction's register writes before the next one runs, and a frontend still orders faulting checks before writes. A fault, service exit or helper failure inside a block reports and sets the PC of the instruction that stopped it. Cranelift stores that PC in a frame slot on the cold exit path only. Source locations map host offsets to guest instructions. The JIT records one trace step per executed instruction, so traces match the interpreter.

**Budgets.** `run` passes the remaining instruction budget to each block. The interpreter can stop after any instruction, so it reuses complete blocks under any limit. The JIT reuses a complete block when it fits the remaining budget and otherwise compiles a shorter block under its own cache key. `step` runs exactly one instruction on both backends.

**IR helpers.** `Op::Helper { helper, data }` calls a frontend-supplied `StateHelpers` implementation on the current thread's registers. The ARM64 lifter emits helper 1 with the instruction word as data for floating-point arithmetic, comparisons, conversions and CRC32, and `bifrost_lifter_arm64::Arm64Helpers` implements it with the existing exact rounding code. The interpreter calls the helper directly. The JIT calls it through the existing runtime callback and synchronizes the frame around the call. A failure is a typed `HelperFailure`, and the runtime maps an unsupported FPCR to `ExecutionError::UnsupportedArm64Fpcr`.

**Service exits.** `Exit::Service { code, data }` ends a block before an instruction that the runtime handles, and leaves the PC at that instruction. The verifier rejects operations at a service exit's PC. The runtime maps ARM64 service requests to `Arm64SupervisorCall`, `Arm64ReadCounter` and `Arm64PointerAuth`, so instructions before a supervisor call run in the same block.

**Translation cache.** `GuestMemoryRead::code_page` reports a page and a generation that changes with its bytes, permissions or mapping. Both executors share an LRU cache keyed by entry PC and instruction limit. An entry records every page its span touches and is discarded when any of them changes. The interpreter keeps up to 1024 verified blocks and the JIT keeps 256 published blocks by default. A memory implementation without page generations translates on every visit.

**Interception.** The process runner and the ABI bridge check for syscalls, import thunks and native entries only between blocks. Those addresses are reached by control transfers, which end blocks, and an x86-64 `SYSCALL` cannot be lifted, so blocks stop before it.

## Consequences

Protection changes happen between blocks. [ADR 0004](0004-custom-architectures-and-execution-policy.md) adds writable and executable pages and ends a block after its first store when any of its pages is writable, so a block still cannot overwrite its own later instructions.

Floating-point instructions now run inside compiled blocks, but they pay for frame synchronization and decode the instruction word again on every call. Native lowering of the common operations remains future work.

The `LiftError` variants that carried ARM64 floating-point, CRC32, supervisor-call, counter and pointer-authentication instructions are removed. `ExitReason::Service` and `StepOutcome::Service` expose untranslated requests, and `BridgeBackend::run_block` has a default implementation that runs one instruction.

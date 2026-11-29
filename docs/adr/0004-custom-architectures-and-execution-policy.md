# ADR 0004 — Custom architectures, execution policy and writable code

**Status** Accepted. Amends the writable-code consequence of [ADR 0003](0003-blocks-helpers-and-service-exits.md).

## Context

Bifröst ran two built-in instruction sets. `GuestIsa`, `CpuState`, the IR `Register` model and the raw executors' lifter selection named x86-64 and AArch64 directly, so a consumer could not run another architecture without editing Bifröst. Consumers chose a backend by constructing `RawInterpreter` or `RawJit`, and nothing stated which strategies a build and host could provide. Guest pages could not be writable and executable, which excludes most vintage machines, where code and data share RAM.

## Decision

**Architecture identity and state.** `GuestIsa::Custom(ArchitectureId)` names an architecture defined outside the built-in set. Its `RegisterLayout` lists the registers in order, each an integer of 1 to 64 or 128 bits, a 64-bit address, or a 64- or 128-bit vector, with an optional stack pointer. `GuestTarget::custom` creates the bare target that carries the layout, and `GuestTarget::new` rejects custom architectures. `CpuState::Custom(CustomState)` stores the PC and register bits and masks every write to the declared width. Custom snapshots use version 3, record the architecture name and register count, and decode only against the matching layout.

**IR.** `Register::Custom(i)` refers to layout entry `i`. Its IR type is the smallest integer type that holds the width, or `GuestAddress` or a vector type, and the verifier types register accesses through the target. Writes keep only the declared bits, so a 12-bit register uses `I16` values and wraps at 12 bits.

**Frontends.** `bifrost_ir::GuestFrontend` is the extension point. A frontend supplies its target, lifts a straight-line block under the `lift_block_limited` contract, and may supply helpers. `FrontendError` separates fetch failures and guest-visible faults, which the runtime reports as guest faults, from frontend defects. `InstructionBuilder` and `lift_straight_line` give frontends the value numbering, guarded accesses, exits and block joining that the built-in lifters use. Frontends resolve their CPU configuration when constructed, so lifting reads no configuration flags.

**Backends.** `RawInterpreter::with_frontend` and `RawJit::with_frontend` run a frontend's architecture. The raw module needs only a backend feature, so a consumer of a custom architecture does not compile the built-in decoders. The Cranelift backend places custom integer and address registers of up to 64 bits, among the first 32 layout entries, in the general frame slots. Blocks that use other custom registers fail to compile with `CompileError` instead of running another way.

**Detaching.** Executors borrow guest memory, so an embedder that owns its memory would otherwise rebuild them, and their caches, for every run. `RawInterpreter::detach` and `RawJit::detach` release the borrows and keep translations, the JIT's compiler and the retired count. `attach` resumes over the same memory. Translations are kept only when the architecture and `GuestFrontend::translation_key` match, and for the JIT also the address space, so a reconfigured frontend never runs another configuration's code. `translation_key` defaults to 0. `raw::Engine` packages this for machines: it resolves an `ExecutionPolicy`, tries the plan's fallbacks when an executor cannot be created, and attaches and detaches the executor around each run, optionally to a cycle deadline.

**Execution policy.** `ExecutionPolicy` is an ordered list of `ExecutionStrategy` values with a `FallbackPolicy`. `Forbid` requires the first strategy. `NextAvailable` uses the first available strategy and keeps the remaining available ones as fallbacks. `bifrost_runtime::raw::strategy_availability` reports what this build and host provide for a target, with a reason for each unavailable strategy. AOT and native execution report themselves unavailable until they exist. `ExecMode` converts to the equivalent policy.

**Writable code.** `Protection::ReadWriteExecute` allows reads, writes and fetches. `CodePage::writable` reports whether guest writes can reach a code page. When any page of a lifted block is writable, the runtime ends the block after its first instruction that writes memory, so a store cannot change an instruction the block has already lifted. The next block entry checks page generations as before. Blocks on read-only code are unchanged.

## Consequences

`Protection` and `CodePage` are not `non_exhaustive`, so adding `ReadWriteExecute` and `CodePage::writable` breaks exhaustive matches and struct literals in consumers. Migration: map `ReadWriteExecute` wherever protections are translated (TwinNX reports it as Horizon permission 7), and set `writable` in `GuestMemoryRead::code_page` implementations to whether guest writes can change the page. `GuestIsa` and `CpuState` are `non_exhaustive`, so their new variants need no consumer changes.

Blocks over writable code are shorter after each store, which costs a dispatch per store on those pages only. Custom architectures with more than 32 frame-sized registers, or with vector registers, run on the interpreter until the JIT frame grows.

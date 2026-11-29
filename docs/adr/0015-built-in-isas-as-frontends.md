# ADR 0015 — Built-in instruction sets as frontends

**Status** Accepted. Amends [ADR 0004](0004-custom-architectures-and-execution-policy.md).

## Context

The raw executors held an optional `GuestFrontend`. Without one, they lifted with the built-in x86-64 or AArch64 lifter, chose helpers by ISA, and every lift, helper and cycle-counter lookup branched on which case applied. Built-in instruction sets could not be used where a frontend was expected, such as `raw::Engine`, and the two paths could drift apart.

## Decision

- **`X86_64Frontend` and `Arm64Frontend`.** `bifrost_runtime::raw` wraps the built-in lifters as public `GuestFrontend`s, behind the `guest-x86_64` and `guest-aarch64` features. `Arm64Frontend` supplies the AArch64 state helpers.
- **One execution path.** `RawInterpreter` and `RawJit` always hold a frontend. `new` takes a shared built-in frontend for the validated target, and `with_frontend` takes the caller's. Lifting, helpers, cycle counting, translation keys and optimization no longer depend on which kind it is.
- **Error compatibility.** The built-in lifters report errors that are not guest faults as `FrontendError::Other`, and the executors turn them back into `ExecutionError::Lift` and `ExecutionError::Arm64Lift`, so existing callers see the same errors. Guest faults, such as an undefined opcode or an unmapped fetch, are reported as before.

Typed exits for AArch64 services, such as `ExitReason::Arm64SupervisorCall`, are still chosen by ISA. They are part of the executor's public exit type, not of lifting.

## Consequences

Built-in instruction sets can run anywhere a frontend is accepted, including `raw::Engine`, with tiering and cycle deadlines. Executors carry no `Option` on their hot paths, and custom frontends get exactly the treatment the built-in ones do.

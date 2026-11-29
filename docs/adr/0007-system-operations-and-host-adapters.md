# ADR 0007 — System operations and host adapters

**Status** Accepted.

## Context

Guest environments need clocks, sleeping, environment values, randomness, console output and files. Bifröst's OS crates reach the host directly, `bifrost-host` only describes the host and its JIT memory, and `bifrost-vfs` only serves read-only mounts. Nothing let a consumer state which host services a guest may use, run the same guest without a host, or reproduce a run.

## Decision

`bifrost-sysops` is a `no_std` crate with no dependencies. Its `std` feature, on by default, adds the host adapter.

- **Operations.** `Operation` is a typed request: monotonic and wall clocks, sleep, environment lookup, random bytes, console output, and file open, read, write, seek, close, metadata, directory listing and removal. `Outcome` and `SysError` are its typed results. Paths are `GuestPath` values: absolute, normalized, and free of `..`, NUL, `\` and `:`.
- **Capabilities.** Each operation belongs to a `Facility`. `HostAdapter::facilities` reports the set an adapter provides, `HostAdapter::require` rejects a requirement before a guest runs, and an operation of a missing facility returns `SysError::Unsupported`.
- **`VirtualHost`** keeps files, clocks, environment and a SplitMix64 generator in memory. Time moves only through sleep and `advance`, so identical operations produce identical outcomes.
- **`StdHost`** maps operations onto the host inside a sandbox root. It joins paths component by component and refuses Windows device names. It also checks every resolved path after following links, so `..` and links cannot leave the root. Environment variables are visible only when allowlisted. Its random bytes are unpredictable but not cryptographic.
- **`Journal`** records any adapter's operations and results. **`Replay`** answers them again in order without a host and reports `SysError::Divergence` at the first mismatch.

## Consequences

Machines and OS personalities can depend on one interface and choose a real, virtual or replayed host at construction. Existing OS crates still reach the host directly. Moving them onto `HostAdapter` is a later, separate change, so this one breaks no consumer. `StdHost` does not create missing directories, does not lock files, and treats only regular files as openable.

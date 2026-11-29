# ADR 0005 — Composable CPU configuration

**Status** Accepted.

## Context

Architecture families vary by revision, optional extensions, implementation quirks, byte order and address width. Bifröst described a CPU only as a `GuestIsa` plus a set of built-in `CpuFeature` flags, which suits the two built-in subsets but cannot describe a custom family's revisions or quirks. Frontends that check flags while decoding pay for the check on every instruction and can disagree about which combinations are valid.

## Decision

`bifrost-arch` is a `no_std` crate with no dependencies.

**Descriptors.** An `ArchitectureDescriptor` lists revisions oldest first, extensions, typed options, permitted byte orders and permitted address widths. Each revision enables a default set of extensions and may override option defaults, for behaviour that changed between hardware generations. An extension can require other extensions, conflict with others, and name the revision that introduced it. Options are booleans, bounded integers or named choices, each with a default. The first revision, byte order and address width are the defaults. `DescriptorBuilder::build` rejects duplicate or malformed names, references to unknown extensions or revisions, defaults outside their option's kind, and revisions whose own defaults do not resolve.

**Configurations.** A `CpuConfig` names an architecture and optionally a revision, extensions to enable or disable relative to that revision's defaults, option values, a byte order and an address width. It has a line-based text form, `CpuConfig::to_text` and `CpuConfig::from_text`, whose parse errors name the line.

**Resolution.** Options take the descriptor default, then the revision's override, then the configuration's value. `ArchitectureDescriptor::resolve` validates the whole configuration and returns an immutable `ResolvedCpu`, or a `ConfigError` naming the first invalid request. It never adjusts a request. Disabling a prerequisite does not disable its dependants, enabling an extension does not enable its prerequisites, and out-of-range options are not clamped. `ResolvedCpu::to_config` writes every non-default choice back out.

**Fingerprints.** `ResolvedCpu::canonical` writes the resolved CPU as versioned text, with extensions and options in name order. `ResolvedCpu::fingerprint` is the 64-bit FNV-1a hash of that text. It is the same on every host and run, so translation caches can key on it.

**Specialization.** Frontends resolve their configuration when they are constructed and copy the answers into plain fields or select specialized decode tables. Lifting and execution read no configuration. Bifröst core types do not depend on `bifrost-arch`, so the built-in x86-64 and AArch64 targets keep using `CpuFeature`.

## Consequences

Consumers describe families without changing Bifröst, and invalid combinations fail before any code runs. The descriptor names are part of each family's compatibility contract: renaming an extension or option, or changing a default, changes the fingerprint of configurations that relied on it. The canonical text starts with a version line so the format can change without colliding with older fingerprints.

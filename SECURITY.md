# Security

Report suspected vulnerabilities privately to the project maintainer. Include the affected version, the input structure, and steps needed to reproduce the issue. Omit sensitive host or guest data from the report. A public advisory or project-specific reporting address will be documented once the repository has a configured private reporting channel.

Unsafe Rust covers executable memory publication, generated-code entry, checked memory and ABI callbacks, native reference fixtures, and the native i386 Windows worker. The interpreter and JIT check guest spans, alignment, permissions, and instruction budgets. The JIT publishes immutable executable pages. The ABI bridge forwards explicit typed bindings from trusted native libraries. The i386 worker loads guest code and trusted preload DLLs in its own process, without an instruction interpreter. Hosting guest code in a worker or embedder process does not establish a security sandbox.

Workspace tests apply deterministic mutations and truncations to the self-authored ELF, PE, and Mach-O fixtures and check that inspection handles them without panicking.

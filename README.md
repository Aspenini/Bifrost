# Bifröst

**Run Beyond Boundaries**

Bifröst is a library-first Rust framework for userspace binary translation and OS compatibility. The raw-code SDK runs [i386 and x86-64](cpu/bifrost-lifter-x86/src/lib.rs) and [ARM64](cpu/bifrost-lifter-arm64/src/lib.rs) instruction subsets over caller-owned guest memory. The interpreter supports all three. The Cranelift JIT supports x86-64 and ARM64 guests.

## Run the fixtures

Install Rust via rustup. The workspace selects its pinned toolchain automatically.

```sh
cargo run --locked -p bifrost-example-execute-raw-x86
cargo run --locked -p bifrost-example-execute-raw-x86 --features jit-cranelift
cargo run --locked -p bifrost-example-execute-raw-arm64 --features jit-cranelift
cargo run --locked -p bifrost-example-host-function-bridge --features jit-cranelift
cargo run --locked -p bifrost-example-verify-ir
cargo run --locked -p bifrost-cli -- inspect tests/fixtures/linux/hello.elf
cargo run --locked -p bifrost-cli -- run tests/fixtures/linux/hello.elf
cargo run --locked -p bifrost-cli -- run --api portable tests/fixtures/windows/hello.exe
cargo run --locked -p bifrost-cli --features "bifrost-runtime/guest-x86_64,bifrost-runtime/guest-aarch64,bifrost-runtime/interp,bifrost-runtime/jit-cranelift" -- capabilities
cargo run --locked -p bifrost-cli -- strategies
cargo test --locked -p bifrost-runtime --features linux-elf --test process i386_
```

The raw-code examples print `RAX = 42, RIP = 0x1018` for x86-64 and `X0 = 43, PC = 0x1034` for ARM64. Both use the same runtime API, and both support JIT execution on Windows x86-64 and Linux x86-64/ARM64. The verification example prints a hand-authored IR fixture.

| Crate | API |
| --- | --- |
| `bifrost-core` | Guest and host identities, CPU state, fault and trace types, capability records |
| `bifrost-memory` | Sparse guest pages, guarded reads, writes and fetches, page generations |
| `bifrost-ir` | Typed IR, verifier and printer |
| `bifrost-decoder-x86`, `bifrost-lifter-x86` | i386 and x86-64 frontends with normalized operands and scalar instruction semantics |
| `bifrost-decoder-arm64`, `bifrost-lifter-arm64` | ARM64 scalar frontend, NZCV and ordered data accesses |
| `bifrost-interpreter` | Bounded evaluation of verified IR |
| `bifrost-codegen-clif` | Native lowering, guest-PC maps and checked exits |
| `bifrost-runtime` | Capability discovery and shared raw execution API |
| `bifrost-linux-i386` | Native i386 ELF loader, Linux library services, and preload ABI for 32-bit Windows workers |
| `bifrost-abi`, `bifrost-bridge` | Four guest call descriptors, typed native bindings and synchronous callbacks |
| `bifrost-testkit` | Deterministic IR, x86-64 and ARM64 fixtures |
| `bifrost-arch` | Architecture descriptors, CPU configurations, resolution and fingerprints |
| `bifrost-timing` | Accuracy levels, clock domains, deterministic event scheduling and multi-processor interleaving |
| `bifrost-bus` | Memory-mapped RAM, ROM and device regions with mirroring, wait states and code-page generations |
| `bifrost-sysops` | Typed system operations, host facility discovery, sandboxed and virtual hosts, record and replay |
| `bifrost-graphics` | Framebuffers, pixel formats, validated graphics commands, a software backend, PPM and PNG export |
| `bifrost-shader` | Typed SSA shader IR, validator, reference evaluator and WGSL backend |
| `bifrost-cache` | Cache keys with full key material, memory and directory stores, versioned invalidation |
| `bifrost-arch-chip8` | CHIP-8 and SUPER-CHIP 1.1 guest frontend with configurable quirks and a disassembler |
| `bifrost-arch-sm83` | Sharp SM83 (Game Boy, Game Boy Color) frontend with documented T-cycle costs and a disassembler |

## API documentation

The [Rust runtime](os/bifrost-runtime/src/lib.rs) documents feature flags and backend selection. The [raw execution API](os/bifrost-runtime/src/raw.rs) covers instruction execution, and the [process API](os/bifrost-runtime/src/process.rs) covers executable images and guest OS services. The [C SDK](os/bifrost-ffi/src/lib.rs) includes setup and linking examples.

```sh
cargo doc --locked --workspace --all-features --no-deps
```

For runtime diagnostics, use `bifrost doctor` for available backends, `bifrost version --verbose` for build details, or `bifrost trace tests/fixtures/linux/hello.elf --output hello.jsonl` for guest instruction and fault records in a new file.

## Verify the workspace

See [CONTRIBUTING.md](CONTRIBUTING.md) for the local checks and [SECURITY.md](SECURITY.md) for vulnerability reporting.

Bifröst's crates default to [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). The native `bifrost-linux-i386` crate uses MIT.

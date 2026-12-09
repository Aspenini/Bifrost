# Contributing

Use the pinned Rust toolchain from rustup. The x86-64 decoder uses iced-x86 (MIT), with only the decoder and standard-library features enabled. Cargo.lock pins its dependencies.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
cargo test --locked --workspace --all-features
cargo doc --locked --workspace --all-features --no-deps
cargo check --locked -p bifrost-runtime --no-default-features
cargo run --locked -p xtask -- check-deps
cargo run --locked -p bifrost-example-verify-ir
cargo run --locked -p bifrost-example-execute-raw-x86
cargo run --locked -p bifrost-example-execute-raw-x86 --features jit-cranelift
cargo run --locked -p bifrost-example-execute-raw-arm64 --features jit-cranelift
cargo run --locked -p bifrost-example-host-function-bridge --features jit-cranelift
cargo run --locked -p bifrost-cli -- capabilities
```

`cargo test --locked -p bifrost-differential` compares both guest ISAs through the same interpreter and JIT APIs. Guest arithmetic and branches use independent Rust expectations for cross-ISA comparisons and fixed assembly for matching-ISA comparisons.

The `fuzz-smoke` test in `bifrost-differential` runs the fuzz properties over fixed pseudo-random inputs. Set `BIFROST_FUZZ_CASES` to run more cases. Coverage-guided fuzzing of the same properties needs cargo-fuzz and a nightly toolchain.

```sh
cargo install --locked --version 0.13.2 cargo-fuzz
cargo +nightly fuzz run arm64_backends -- -max_total_time=300
```

`cargo bench --locked -p bifrost-runtime --all-features` reports guest instruction throughput for loop, copy and floating-point kernels on both backends. Pass a kernel or backend name after `--` to filter.

On an x86-64 Linux development host with the GNU ARM64 cross-toolchain, ARM64 sysroot and QEMU user-mode runner installed, run the ARM64 differential and JIT tests with the pinned cross target.

```sh
rustup target add aarch64-unknown-linux-gnu
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER='qemu-aarch64 -L /usr/aarch64-linux-gnu'
cargo test --locked --target aarch64-unknown-linux-gnu --release -p bifrost-differential
cargo test --locked --target aarch64-unknown-linux-gnu -p bifrost-runtime --all-features --test arm64 --test blocks --test jit --test jit_cache
cargo test --locked --target aarch64-unknown-linux-gnu -p bifrost-example-host-function-bridge --all-features
```

Scope changes to a crate or a narrow feature. Document cross-crate contracts in the Rustdoc for the APIs that implement them and update the dependency allowlist with any new edge. Add a deterministic fixture for every newly claimed guest-visible behavior, covering accepted and rejected inputs. Checked-in fixture bytes and IR are hand-authored for Bifröst.

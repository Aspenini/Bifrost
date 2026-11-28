# Fuzz targets

These [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets run the properties in
[`tests/differential/properties.rs`](../tests/differential/properties.rs) under libFuzzer.
The `fuzz-smoke` test in `bifrost-differential` runs the same properties over fixed
pseudo-random inputs on the pinned stable toolchain.

| Target | Property |
| --- | --- |
| `arm64_backends` | Raw or template-built A64 blocks give the same guest state, memory, trace and exits on the interpreter and the JIT, and lifted IR always verifies. |
| `x86_backends` | The same comparison for x86-64 code. |
| `images` | ELF, PE and Mach-O inspection rejects malformed images without panicking. |

```sh
cargo install --locked --version 0.13.2 cargo-fuzz
cargo +nightly fuzz run arm64_backends -- -max_total_time=300
```

The JIT comparison runs on x86-64 and ARM64 hosts with Linux or Windows. Elsewhere the
backend targets check the interpreter alone.

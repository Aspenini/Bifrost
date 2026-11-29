# ADR 0008 — Graphics, shader IR and artifact caching

**Status** Accepted.

## Context

System emulators need somewhere to put video output, a way to translate guest GPU programs, and somewhere to keep expensive derived artifacts between runs. Bifröst had none of these. They must stay optional, so a consumer that runs headless userspace code compiles none of them.

## Decision

The three crates are `no_std` and have no dependencies. Each is a separate Cargo dependency.

**`bifrost-graphics`.**
- `Framebuffer` holds tightly packed pixels in one of six `PixelFormat`s and supports conversion, fills, blits and integer scaling.
- A machine's video hardware acts as a graphics frontend: it records a `CommandList` of image creation and destruction, uploads, clears, fills, blits and presents.
- `CommandList::validate` checks every command against the images that exist, tracking creations and destructions within the list. A `GraphicsBackend` executes only the resulting `ValidatedCommands`.
- `SoftwareBackend` executes commands on the CPU.
- `encode::ppm` and `encode::png` write presented frames. PNG output uses stored deflate blocks, so the crate needs no compression library.

**`bifrost-shader`.**
- A `Module` is one straight-line SSA function over `f32`, `i32` and `bool` scalars and two- to four-lane vectors, with inputs, uniforms and outputs. Control flow is expressed with `Select`, which covers fixed-function combiners and early programmable stages.
- `Module::validate` checks definitions, interface indices and types once.
- `evaluate` is the reference interpreter. It defines the semantics, including WGSL's integer division by zero, wrapping integer arithmetic and saturating float-to-integer conversion.
- `wgsl::WgslBackend` writes a WGSL fragment shader.
- Guest decoders implement `ShaderFrontend`, and host APIs implement `ShaderBackend`.

**`bifrost-cache`.**
- A `CacheKey` holds a namespace, a format version and named parts. Its material is length-prefixed, so it is unambiguous, and its 64-bit FNV-1a digest is stable.
- Stores index entries by digest and compare the full material on lookup, so a collision is a miss and never a wrong artifact. Changing any part, including the format version, invalidates old entries, and `clear_namespace` deletes them.
- `MemoryStore` has an optional byte budget and evicts the oldest entries first.
- `DirectoryStore`, behind the `std` feature, writes one checksummed file per entry through a temporary file and a rename. It deletes corrupt files and counts hits, misses, collisions and corruption.

## Alternatives considered

**naga** (version 30, MIT or Apache-2.0) parses and writes WGSL, SPIR-V, GLSL, HLSL and MSL. It is the natural choice for a future multi-API backend. It was not adopted as a dependency now for three reasons:
- It is large, and its IR describes host shading languages rather than guest GPU programs.
- Its dependency tree includes `unicode-ident`, whose Unicode-3.0 license is not in `deny.toml`'s allowlist.
- The guest-facing IR still has to exist to express register-level guest semantics.

During development, the emitted WGSL for a module that uses every operation was parsed and validated with naga 30, outside the repository. A later naga backend can consume `ValidatedModule` without changing frontends.

## Consequences

Machines produce frames and shader translations through Bifröst interfaces without Bifröst knowing any GPU. The shader IR has no loops, textures or derivatives yet. Those need control flow and resource bindings in the IR, which is a later, versioned change. There is no GPU graphics backend yet, and frames are presented by the software backend.

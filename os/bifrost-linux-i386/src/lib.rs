//! Native Linux ELF32 compatibility for dedicated 32-bit Windows workers.
//!
//! The worker loads i386 ELF images, resolves supplied shared libraries and builtin imports,
//! and exposes the versioned preload interface. It executes guest instructions directly on
//! the i386 host execution path. The embedding application provides files and capture paths.
//!
//! The native compatibility implementation originated in Banana-Pepper's MIT-licensed Water
//! backend. The preload ABI remains available on all build targets for adapter crates.

pub mod extension;

#[cfg(all(windows, target_arch = "x86"))]
mod host;
#[cfg(all(windows, target_arch = "x86"))]
#[allow(unsafe_code)]
mod windows;

#[cfg(all(windows, target_arch = "x86"))]
pub use host::{Host, HostFile, NativeOptions, OpenOptions};
#[cfg(all(windows, target_arch = "x86"))]
pub use windows::launch;

//! Embedding and capability discovery for guest CPU execution and executable images.
//!
//! A raw session executes instructions over memory and CPU state supplied by the caller. A
//! process session loads a supported executable into its own guest address space and handles
//! guest OS calls at instruction boundaries. [`RuntimeProfile`] reports supported execution
//! strategies and whether a capability was compiled, implemented, available on this host,
//! and validated.
//!
//! # Cargo features
//!
//! | Task | Features |
//! | --- | --- |
//! | Raw i386 | `guest-x86_32` and `interp` |
//! | Raw x86-64 or ARM64 | `guest-x86_64` or `guest-aarch64`, plus `interp` or `jit-cranelift` |
//! | Custom instruction set | `interp` or `jit-cranelift` with a caller-supplied [`ir::GuestFrontend`] |
//! | Linux ELF, including the portable i386 linker | `linux-elf` |
//! | Fixed-base Windows PE | `windows-pe` |
//! | Mach-O metadata inspection | `macho-inspect` |
//! | Standalone x86-64 Darwin fixture | `macos-standalone` |
//! | Typed native calls and synchronous callbacks | `abi-bridge` |
//!
//! The built-in JIT publisher needs a Windows or Linux x86-64 or ARM64 host with executable
//! mappings enabled. Use an explicit [`core::ExecutionPolicy`] to require a strategy or to
//! allow a fallback. Image features include the interpreter and their supported CPU frontends.

use bifrost_core::{
    Capability, CapabilityProvider, CapabilityRegistry, ExecMode, ExecutableMemoryPolicy,
    ExecutionPolicy, ExecutionStrategy, GuestIsa, GuestTarget, HostTarget, StrategyAvailability,
    SupportLevel,
};
use std::fmt;

pub use bifrost_core as core;
pub use bifrost_ir as ir;
#[cfg(feature = "macho-inspect")]
pub use bifrost_loader_macho as macho;
pub use bifrost_memory as memory;
#[cfg(any(
    feature = "linux-elf",
    feature = "windows-pe",
    feature = "macos-standalone"
))]
pub mod process;
#[cfg(feature = "abi-bridge")]
pub use {bifrost_abi as abi, bifrost_bridge as bridge};

fn bridge_host_available() -> bool {
    #[cfg(feature = "abi-bridge")]
    {
        bifrost_abi::AbiDescriptor::native().is_some()
    }
    #[cfg(not(feature = "abi-bridge"))]
    {
        false
    }
}

/// Raw execution needs a backend. Built-in guests are optional, because a [`raw::GuestFrontend`]
/// can supply the architecture.
#[cfg(any(feature = "interp", feature = "jit-cranelift"))]
pub mod raw;

#[cfg(all(
    feature = "guest-x86_64",
    any(feature = "interp", feature = "jit-cranelift")
))]
pub mod x86;

fn guest_compiled(isa: GuestIsa) -> bool {
    (cfg!(feature = "guest-x86_32") && isa == GuestIsa::X86_32)
        || (cfg!(feature = "guest-x86_64") && isa == GuestIsa::X86_64)
        || (cfg!(feature = "guest-aarch64") && isa == GuestIsa::AArch64)
}

#[cfg(any(feature = "interp", feature = "jit-cranelift"))]
fn supports_raw_profile(target: &GuestTarget) -> bool {
    guest_compiled(target.isa())
        && target.os() == bifrost_core::GuestOs::None
        && target.features().iter().len() == 0
}

const JIT_HOST: bool = cfg!(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
));

fn probe_jit() -> bool {
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_host::jit::JitMemoryManager;
        #[cfg(target_os = "linux")]
        use bifrost_host_linux::jit::LinuxJitMemory as SystemMemory;
        #[cfg(target_os = "windows")]
        use bifrost_host_windows::jit::WindowsJitMemory as SystemMemory;

        bifrost_codegen_clif::Compiler::new().is_ok() && SystemMemory.publish(&[0; 4]).is_ok()
    }
    #[cfg(not(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    )))]
    {
        false
    }
}

fn probe_page_size() -> Option<usize> {
    #[cfg(all(feature = "host-macos", target_os = "macos"))]
    return bifrost_host_macos::page_size();
    #[cfg(all(
        feature = "host-linux",
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    return bifrost_host_linux::page_size();
    #[cfg(all(
        feature = "host-windows",
        target_os = "windows",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    return bifrost_host_windows::page_size();
    #[allow(unreachable_code)]
    None
}

#[derive(Clone, Debug)]
pub struct RuntimeProfile {
    host: HostTarget,
    jit_ready: bool,
    capabilities: CapabilityRegistry,
}

impl Default for RuntimeProfile {
    fn default() -> Self {
        let jit_available = probe_jit();
        let jit_ready = jit_available;
        let mut host = HostTarget::current();
        host.page_size = probe_page_size();
        if JIT_HOST {
            host.executable_memory = if jit_available {
                ExecutableMemoryPolicy::WriteThenExecute
            } else {
                ExecutableMemoryPolicy::Denied
            };
        }
        let mut capabilities = CapabilityRegistry::default();
        for (id, detail) in [
            (
                "cpu-state",
                "i386, x86-64 and AArch64 state and profile validation",
            ),
            ("guest-memory", "sparse owned pages and checked access"),
            ("ir-v1", "typed scalar IR and structural verification"),
        ] {
            let record = Capability::implemented(id, true, SupportLevel::Partial, detail)
                .expect("starter components have an implemented support level");
            capabilities
                .register(record)
                .expect("unique built-in capability");
        }
        for (id, feature, enabled, detail) in [
            (
                "decode-x86_64",
                "enable guest-x86_64",
                cfg!(feature = "guest-x86_64"),
                "64-bit decoding with normalized operands for the scalar subset",
            ),
            (
                "lift-x86_64",
                "enable guest-x86_64",
                cfg!(feature = "guest-x86_64"),
                "scalar arithmetic, flags, memory and direct control flow",
            ),
            (
                "decode-aarch64",
                "enable guest-aarch64",
                cfg!(feature = "guest-aarch64"),
                "fixed-width little-endian A64 scalar decoding",
            ),
            (
                "lift-aarch64",
                "enable guest-aarch64",
                cfg!(feature = "guest-aarch64"),
                "scalar arithmetic, NZCV, branches and ordered memory",
            ),
            (
                "interpreter",
                "enable interp",
                cfg!(feature = "interp"),
                "bounded evaluation of verified scalar IR",
            ),
        ] {
            let record = if enabled {
                Capability::implemented(id, true, SupportLevel::Partial, detail)
                    .expect("implemented support level")
            } else {
                Capability::planned(id, false, feature)
            };
            capabilities
                .register(record)
                .expect("unique optional capability");
        }
        for (id, isa) in [
            ("raw-x86_32", GuestIsa::X86_32),
            ("raw-x86_64", GuestIsa::X86_64),
            ("raw-aarch64", GuestIsa::AArch64),
        ] {
            let has_jit = isa != GuestIsa::X86_32 && cfg!(feature = "jit-cranelift");
            let raw = if guest_compiled(isa) && (cfg!(feature = "interp") || has_jit) {
                Capability::implemented(
                    id,
                    cfg!(feature = "interp") || (has_jit && jit_ready),
                    SupportLevel::Partial,
                    "bare scalar guest execution",
                )
                .expect("implemented support level")
            } else {
                Capability::planned(id, false, "enable the guest and an execution backend")
            };
            capabilities
                .register(raw)
                .expect("unique raw execution capability");
        }
        let jit = if cfg!(feature = "jit-cranelift") {
            Capability::implemented(
                "jit-cranelift",
                jit_available,
                SupportLevel::Partial,
                "scalar blocks with checked guest memory",
            )
            .expect("implemented support level")
        } else {
            Capability::planned("jit-cranelift", false, "enable jit-cranelift")
        };
        capabilities.register(jit).expect("unique JIT capability");
        let bridge = if cfg!(feature = "abi-bridge") {
            Capability::implemented(
                "abi-bridge",
                bridge_host_available(),
                SupportLevel::Partial,
                "registered fixed-signature native calls and synchronous callbacks",
            )
            .expect("implemented support level")
        } else {
            Capability::planned("abi-bridge", false, "enable abi-bridge")
        };
        capabilities
            .register(bridge)
            .expect("unique bridge capability");
        for (id, feature, available, detail) in [
            (
                "loader-elf",
                "enable loader-elf",
                cfg!(feature = "loader-elf"),
                "i386 ELF loading and linking, and static x86-64 ELF loading",
            ),
            (
                "os-linux",
                "enable os-linux",
                cfg!(feature = "os-linux"),
                "Linux i386 and x86-64 syscall subsets",
            ),
            (
                "linux-elf",
                "enable linux-elf",
                cfg!(feature = "linux-elf"),
                "i386 Linux ELF execution through the interpreter, and static x86-64 ELF execution",
            ),
            (
                "loader-pe",
                "enable loader-pe",
                cfg!(feature = "loader-pe"),
                "fixed-base x86-64 PE loading",
            ),
            (
                "os-windows",
                "enable os-windows",
                cfg!(feature = "os-windows"),
                "limited x86-64 Windows APIs",
            ),
            (
                "windows-pe",
                "enable windows-pe",
                cfg!(feature = "windows-pe"),
                "limited x86-64 executable profile",
            ),
        ] {
            let record = if available {
                Capability::implemented(id, true, SupportLevel::Partial, detail)
                    .expect("implemented support")
            } else {
                Capability::planned(id, false, feature)
            };
            capabilities
                .register(record)
                .expect("unique Linux capability");
        }
        for (id, enabled, os) in [
            (
                "host-windows",
                cfg!(feature = "host-windows"),
                bifrost_core::HostOs::Windows,
            ),
            (
                "host-linux",
                cfg!(feature = "host-linux"),
                bifrost_core::HostOs::Linux,
            ),
            (
                "host-macos",
                cfg!(feature = "host-macos"),
                bifrost_core::HostOs::MacOs,
            ),
        ] {
            let record = if enabled {
                Capability::implemented(
                    id,
                    host.os == os && host.page_size.is_some(),
                    SupportLevel::Partial,
                    "host page-size probe",
                )
                .expect("implemented support level")
            } else {
                Capability::planned(id, false, "enable the matching host feature")
            };
            capabilities
                .register(record)
                .expect("unique host capability");
        }
        for id in ["native-execution", "c-abi"] {
            capabilities
                .register(Capability::planned(
                    id,
                    false,
                    "component unavailable in this build",
                ))
                .expect("unique built-in capability");
        }
        for (id, enabled, detail) in [
            (
                "macho-inspect",
                cfg!(feature = "macho-inspect"),
                "thin and universal Mach-O metadata inspection",
            ),
            (
                "macos-standalone",
                cfg!(feature = "macos-standalone"),
                "fixed-address x86-64 Mach-O with portable Darwin console services",
            ),
        ] {
            let capability = if enabled {
                Capability::implemented(id, true, SupportLevel::Experimental, detail)
                    .expect("implemented support")
            } else {
                Capability::planned(id, false, "enable the matching feature")
            };
            capabilities
                .register(capability)
                .expect("unique Mach-O capability");
        }
        Self {
            host,
            jit_ready,
            capabilities,
        }
    }
}

impl RuntimeProfile {
    pub const fn host(&self) -> HostTarget {
        self.host
    }

    /// Validate an execution request before any code is started.
    pub fn validate_execution(
        &self,
        guest: GuestTarget,
        mode: ExecMode,
    ) -> Result<(), UnsupportedExecutionMode> {
        self.select_execution(guest, mode).map(|_| ())
    }

    /// Resolves `mode` to the backend that runs a built-in guest profile.
    ///
    /// The runtime converts `mode` to an [`ExecutionPolicy`]. `Auto` picks the JIT when
    /// it is available, then falls back to the interpreter.
    pub fn select_execution(
        &self,
        guest: GuestTarget,
        mode: ExecMode,
    ) -> Result<ExecMode, UnsupportedExecutionMode> {
        let availability = self.strategy_availability(&guest, false);
        match ExecutionPolicy::from(mode).resolve(&availability) {
            Ok(plan) if plan.primary == ExecutionStrategy::Jit => Ok(ExecMode::Jit),
            Ok(plan) if plan.primary == ExecutionStrategy::Interpreter => Ok(ExecMode::Interpreter),
            _ => Err(UnsupportedExecutionMode {
                mode,
                guest,
                host: self.host,
            }),
        }
    }

    /// Reports which strategies can run `guest` with this build on this host.
    ///
    /// Set `frontend` when the caller supplies a custom [`ir::GuestFrontend`]. JIT
    /// availability also depends on the startup executable-memory probe.
    pub fn strategy_availability(
        &self,
        guest: &GuestTarget,
        frontend: bool,
    ) -> StrategyAvailability {
        #[cfg(any(feature = "interp", feature = "jit-cranelift"))]
        let mut availability = raw::strategy_availability(guest, frontend);
        #[cfg(not(any(feature = "interp", feature = "jit-cranelift")))]
        let mut availability = {
            let _ = (guest, frontend);
            StrategyAvailability::default()
        };
        if !self.jit_ready && availability.check(ExecutionStrategy::Jit).is_ok() {
            availability.unavailable(ExecutionStrategy::Jit, "the host refused executable memory");
        }
        availability
    }
}

impl CapabilityProvider for RuntimeProfile {
    fn capabilities(&self) -> &CapabilityRegistry {
        &self.capabilities
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnsupportedExecutionMode {
    pub mode: ExecMode,
    pub guest: GuestTarget,
    pub host: HostTarget,
}

impl fmt::Display for UnsupportedExecutionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} execution unavailable for {:?}/{:?} on {:?}/{:?}",
            self.mode,
            self.guest.os(),
            self.guest.isa(),
            self.host.os,
            self.host.isa
        )
    }
}

impl std::error::Error for UnsupportedExecutionMode {}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_core::{AbiId, CpuFeature, GuestOs};

    #[test]
    fn features_report_interpreter_and_raw_guest_support() {
        let profile = RuntimeProfile::default();
        let interp = profile.capabilities().get("interpreter").unwrap();
        assert_eq!(interp.compiled(), cfg!(feature = "interp"));
        assert_eq!(interp.host_available(), cfg!(feature = "interp"));
        for (id, isa) in [
            ("raw-x86_64", GuestIsa::X86_64),
            ("raw-aarch64", GuestIsa::AArch64),
        ] {
            let available = profile.capabilities().get(id).unwrap().host_available();
            assert_eq!(
                available,
                guest_compiled(isa) && (cfg!(feature = "interp") || profile.jit_ready)
            );
        }
        assert!(
            profile
                .capabilities()
                .get("ir-v1")
                .unwrap()
                .host_available()
        );
    }

    #[test]
    fn validates_only_the_enabled_bare_scalar_target() {
        let profile = RuntimeProfile::default();
        let guest = GuestTarget::new(
            GuestIsa::X86_64,
            GuestOs::None,
            AbiId::Bare,
            Default::default(),
        )
        .unwrap();
        for mode in [
            ExecMode::Auto,
            ExecMode::Native,
            ExecMode::Jit,
            ExecMode::Interpreter,
        ] {
            let result = profile.select_execution(guest.clone(), mode).ok();
            let expected = match mode {
                ExecMode::Auto | ExecMode::Jit
                    if profile.jit_ready && guest_compiled(guest.isa()) =>
                {
                    Some(ExecMode::Jit)
                }
                ExecMode::Auto | ExecMode::Interpreter
                    if cfg!(feature = "interp") && guest_compiled(guest.isa()) =>
                {
                    Some(ExecMode::Interpreter)
                }
                _ => None,
            };
            assert_eq!(result, expected);
        }
        let linux = GuestTarget::new(
            GuestIsa::X86_64,
            GuestOs::Linux,
            AbiId::LinuxSysvAmd64,
            Default::default(),
        )
        .unwrap();
        let sse = GuestTarget::new(
            GuestIsa::X86_64,
            GuestOs::None,
            AbiId::Bare,
            [CpuFeature::Sse2].into_iter().collect(),
        )
        .unwrap();
        for guest in [linux, sse] {
            assert!(profile.validate_execution(guest, ExecMode::Auto).is_err());
        }
    }
}

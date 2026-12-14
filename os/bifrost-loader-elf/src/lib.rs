//! x86 ELF images for the Linux process profiles.
//!
//! [`parse`] accepts little-endian x86-64 `ET_EXEC` images and a limited static PIE profile
//! (`ET_DYN` with `DF_1_PIE`), as well as little-endian i386 `ET_EXEC` images. See [`i386`]
//! for the portable i386 dynamic linker. Mappings use segment permissions and zero-fill BSS.
//! The startup stack is 16-byte aligned and contains arguments, environment entries, and auxv.
//!
//! Static PIE uses a fixed guest load bias and supports symbol-free `R_X86_64_RELATIVE`
//! relocations into aligned slots in writable segments. Relocation values must refer to the
//! loaded image. Complete RELRO pages are sealed after relocation. The profile excludes
//! interpreters, shared-library dependencies, TLS, text relocations, and symbol resolution.
pub mod i386;
mod pie;
mod stack;

pub use stack::{InitialStack, StackAuxv};

use bifrost_core::{
    CpuState, GuestAddress, GuestIsa, GuestMemory, Protection, X86_32State, X86State,
};
use bifrost_loader::{
    Format, Image, LoadError, Metadata, PAGE, Segment, slice, u16_at, u32_at, u64_at,
};
use bifrost_memory::AddressSpace;

const STACK64: u64 = 0x7fff_ffff_0000;
const STACK32: u64 = 0xbfff_0000;
const STACK_SIZE: u64 = 64 * PAGE;

pub struct Elf<'a> {
    pub image: Image<'a>,
    bytes: &'a [u8],
    phdr: Option<u64>,
    phnum: u16,
    phentsize: u64,
    pie: Option<pie::Rebase>,
    dynamic_i386: bool,
}

pub fn parse(bytes: &[u8]) -> Result<Elf<'_>, LoadError> {
    parse_image(bytes, false)
}

fn parse_image(bytes: &[u8], shared_i386: bool) -> Result<Elf<'_>, LoadError> {
    let is_32 = match slice(bytes, 0, 7)? {
        b"\x7fELF\x01\x01\x01" => true,
        b"\x7fELF\x02\x01\x01" => false,
        _ => {
            return Err(LoadError::Unsupported(
                "requires little-endian ELF32 or ELF64",
            ));
        }
    };
    if !matches!(slice(bytes, 7, 1)?[0], 0 | 3) {
        return Err(LoadError::Unsupported("ELF OS ABI"));
    }
    let kind = u16_at(bytes, 16)?;
    let machine = u16_at(bytes, 18)?;
    let (isa, ehsize, phentsize, sizes_at, entry, phoff) = match (is_32, machine, kind, shared_i386)
    {
        (true, 3, 2, false) | (true, 3, 3, true) => (
            GuestIsa::X86_32,
            52,
            32,
            40,
            u64::from(u32_at(bytes, 24)?),
            u64::from(u32_at(bytes, 28)?),
        ),
        (false, 62, 2 | 3, false) => (
            GuestIsa::X86_64,
            64,
            56,
            52,
            u64_at(bytes, 24)?,
            u64_at(bytes, 32)?,
        ),
        _ => {
            return Err(LoadError::Unsupported("ELF executable type or machine"));
        }
    };
    if u32_at(bytes, 20)? != 1
        || u64::from(u16_at(bytes, sizes_at)?) != ehsize
        || u64::from(u16_at(bytes, sizes_at + 2)?) != phentsize
    {
        return Err(LoadError::Invalid("ELF header sizes or version"));
    }
    let bias = if !is_32 && kind == 3 {
        pie::LOAD_BIAS
    } else {
        0
    };
    let rebase = |address: u64| {
        address
            .checked_add(bias)
            .ok_or(LoadError::Invalid("ELF virtual address"))
    };
    let metadata = Metadata {
        format: Format::Elf,
        isa,
        entry: GuestAddress(rebase(entry)?),
    };
    let phnum = u16_at(bytes, sizes_at + 4)?;
    if !(1..=128).contains(&phnum) || phoff < ehsize {
        return Err(LoadError::Invalid("program header table"));
    }
    let phbytes = u64::from(phnum) * phentsize;
    let headers = slice(bytes, phoff, phbytes)?;
    let mut segments = Vec::new();
    let mut phdr = None;
    let mut dynamic = None;
    let mut relro = None;
    let mut dynamic_i386 = false;
    let mut interpreter_i386 = false;
    for header in headers.chunks_exact(phentsize as usize) {
        let kind = u32_at(header, 0)?;
        let flags = u32_at(header, if is_32 { 24 } else { 4 })?;
        match kind {
            2 if is_32 => {
                if std::mem::replace(&mut dynamic_i386, true) {
                    return Err(LoadError::Invalid("duplicate ELF32 dynamic segment"));
                }
                continue;
            }
            3 if is_32 && !shared_i386 => {
                if std::mem::replace(&mut interpreter_i386, true) {
                    return Err(LoadError::Invalid("duplicate ELF32 interpreter segment"));
                }
                let path = slice(
                    bytes,
                    u64::from(u32_at(header, 4)?),
                    u64::from(u32_at(header, 16)?),
                )?;
                if path != b"/lib/ld-linux.so.2\0" && path != b"/lib32/ld-linux.so.2\0" {
                    return Err(LoadError::Unsupported("ELF32 interpreter path"));
                }
                continue;
            }
            2 if bias != 0 => {
                let offset = u64_at(header, 8)?;
                let addr = rebase(u64_at(header, 16)?)?;
                let size = u64_at(header, 32)?;
                if size != u64_at(header, 40)?
                    || dynamic
                        .replace((addr, slice(bytes, offset, size)?))
                        .is_some()
                {
                    return Err(LoadError::Invalid("ELF dynamic segment"));
                }
                continue;
            }
            0x6474_e552 if bias != 0 => {
                if relro
                    .replace((rebase(u64_at(header, 16)?)?, u64_at(header, 40)?))
                    .is_some()
                {
                    return Err(LoadError::Invalid("duplicate ELF RELRO segment"));
                }
                continue;
            }
            2 | 3 | 7 => {
                return Err(LoadError::Unsupported(
                    "ELF dynamic linking, interpreter or TLS",
                ));
            }
            0x6474_e551 if flags & 1 != 0 => {
                return Err(LoadError::Unsupported("executable guest stack"));
            }
            1 => {}
            _ => continue,
        }
        let (offset, address, filesz, size, alignment) = if is_32 {
            let field = |offset| u32_at(header, offset).map(u64::from);
            (field(4)?, field(8)?, field(16)?, field(20)?, field(28)?)
        } else {
            (
                u64_at(header, 8)?,
                rebase(u64_at(header, 16)?)?,
                u64_at(header, 32)?,
                u64_at(header, 40)?,
                u64_at(header, 48)?,
            )
        };
        if filesz > size
            || offset % PAGE != address % PAGE
            || (shared_i386 && alignment > PAGE)
            || (alignment > 1
                && (!alignment.is_power_of_two() || offset % alignment != address % alignment))
        {
            return Err(LoadError::Invalid("loadable segment size or alignment"));
        }
        let protection = match flags {
            0 => Protection::None,
            1 => Protection::Execute,
            2 => Protection::Write,
            4 => Protection::Read,
            5 => Protection::ReadExecute,
            6 => Protection::ReadWrite,
            _ => return Err(LoadError::Unsupported("ELF segment permissions")),
        };
        let data = slice(bytes, offset, filesz)?;
        if size == 0 {
            continue;
        }
        if let Some(start) = phoff.checked_sub(offset)
            && start.checked_add(phbytes).is_some_and(|end| end <= filesz)
            && matches!(
                protection,
                Protection::Read | Protection::ReadWrite | Protection::ReadExecute
            )
        {
            phdr = address.checked_add(start);
        }
        segments.push(Segment {
            address: GuestAddress(address),
            size,
            data,
            protection,
        });
    }
    let image = Image { metadata, segments };
    if (shared_i386 || interpreter_i386) && !dynamic_i386 {
        return Err(LoadError::Invalid(
            "ELF32 object requires a dynamic segment",
        ));
    }
    let pie = if bias != 0 {
        let (address, dynamic) =
            dynamic.ok_or(LoadError::Unsupported("ELF PIE requires a dynamic table"))?;
        Some(pie::Rebase::parse(&image, address, dynamic, relro)?)
    } else {
        None
    };
    Ok(Elf {
        image,
        bytes,
        phdr,
        phnum,
        phentsize,
        pie,
        dynamic_i386,
    })
}

impl Elf<'_> {
    /// Whether this executable needs the portable i386 linker before entry.
    pub const fn is_dynamic_i386(&self) -> bool {
        self.dynamic_i386
    }

    pub fn start(
        &self,
        args: &[&[u8]],
        environment: &[&[u8]],
    ) -> Result<(AddressSpace, X86State), LoadError> {
        self.start_with_auxv(args, environment, StackAuxv::default())
    }

    /// Starts an x86-64 image with launcher-supplied data on its initial guest stack.
    pub fn start_with_auxv(
        &self,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
    ) -> Result<(AddressSpace, X86State), LoadError> {
        if self.image.metadata.isa != GuestIsa::X86_64 {
            return Err(LoadError::Unsupported("use start_process for ELF32"));
        }
        let (memory, state) = self.start_process(args, environment, auxv)?;
        let CpuState::X86_64(state) = state else {
            unreachable!("checked ELF64 image")
        };
        Ok((memory, *state))
    }

    /// Maps the image and constructs the initial CPU state and ABI-width startup stack.
    pub fn start_process(
        &self,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
    ) -> Result<(AddressSpace, CpuState), LoadError> {
        if self.dynamic_i386 {
            return Err(LoadError::Unsupported(
                "ELF32 executable requires the i386 linker",
            ));
        }
        self.map_process(args, environment, auxv)
    }

    fn map_process(
        &self,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
    ) -> Result<(AddressSpace, CpuState), LoadError> {
        if args.len().saturating_add(environment.len()) > 4096 {
            return Err(LoadError::Unsupported("too many process arguments"));
        }
        if auxv
            .entries
            .iter()
            .any(|&(key, _)| matches!(key, 3..=6 | 9))
        {
            return Err(LoadError::Invalid("duplicate image auxiliary entry"));
        }
        let mut entries = Vec::new();
        if let Some(phdr) = self.phdr {
            entries.extend([(3, phdr), (4, self.phentsize), (5, u64::from(self.phnum))]);
        }
        entries.extend([(6, PAGE), (9, self.image.metadata.entry.0)]);
        entries.extend_from_slice(auxv.entries);
        let is_32 = self.image.metadata.isa == GuestIsa::X86_32;
        let top = if is_32 { STACK32 } else { STACK64 };
        let base = top - STACK_SIZE;
        let auxv = StackAuxv {
            entries: &entries,
            ..auxv
        };
        let stack = if is_32 {
            InitialStack::elf32(base..top, args, environment, auxv)?
        } else {
            InitialStack::elf64(base..top, args, environment, auxv)?
        };
        let mut memory = self.image.map()?;
        if let Some(pie) = &self.pie {
            pie.apply(&mut memory)?;
        }
        memory.map_guarded_stack(GuestAddress(base - PAGE), STACK_SIZE)?;
        memory.write(stack.address, &stack.bytes)?;
        let state = if is_32 {
            let mut state = X86_32State {
                eip: self.image.metadata.entry.0 as u32,
                ..X86_32State::default()
            };
            state.gpr[4] = stack.address.0 as u32;
            CpuState::X86_32(Box::new(state))
        } else {
            let mut state = X86State {
                rip: self.image.metadata.entry,
                ..X86State::default()
            };
            state.gpr[4] = stack.address.0;
            CpuState::X86_64(Box::new(state))
        };
        Ok((memory, state))
    }
}

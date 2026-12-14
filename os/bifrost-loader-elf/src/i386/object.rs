use super::{LinkError, MAX_FILE_BYTES, MAX_OBJECTS, MAX_PATH_BYTES, read_word};
use bifrost_core::{GuestAddress, GuestMemory, GuestMemoryRead, Protection};
use bifrost_loader::{Image, PAGE, slice};
use goblin::elf::{Elf, dynamic::*, program_header::*, sym::*};
use std::{collections::BTreeMap, ops::Range};

const MAX_RELOCATIONS: usize = 65536;
const MAX_SYMBOLS: usize = 65536;
const MAX_SYMBOL_NAME: usize = 1024;
const MAX_INITIALIZERS: u64 = 4096;

#[derive(Clone, Copy)]
pub(super) struct Definition {
    pub address: u32,
    pub size: u32,
    pub absolute: bool,
}

pub(super) struct Reference {
    pub name: String,
    pub local: Option<Definition>,
    pub weak: bool,
    pub size: u32,
}

pub(super) struct Fixup {
    pub kind: u8,
    pub address: u32,
    pub symbol: Option<Reference>,
}

pub(super) struct Plan {
    pub bias: u32,
    pub needed: Vec<String>,
    pub fixups: Vec<Fixup>,
    pub init: Option<u32>,
    pub init_array: Option<(u32, u64)>,
    pub relro: Option<Range<u64>>,
}

pub(super) struct Object {
    pub path: String,
    pub soname: Option<String>,
    pub search: Vec<String>,
    pub exports: BTreeMap<String, Definition>,
    pub dependencies: Vec<usize>,
}

impl Object {
    pub fn parse(
        path: String,
        bytes: &[u8],
        image: &Image<'_>,
        bias: u32,
    ) -> Result<(Self, Plan), LinkError> {
        if bytes.len() > MAX_FILE_BYTES {
            return Err(LinkError::invalid("ELF32 file exceeds the size limit"));
        }
        let elf = Elf::parse(bytes).map_err(|error| LinkError::invalid(error.to_string()))?;
        let dynamic = elf
            .dynamic
            .as_ref()
            .ok_or_else(|| LinkError::invalid("missing dynamic table"))?;
        if dynamic
            .dyns
            .last()
            .is_none_or(|entry| entry.d_tag != DT_NULL)
        {
            return Err(LinkError::invalid("unterminated ELF32 dynamic table"));
        }
        if dynamic
            .dyns
            .iter()
            .any(|entry| matches!(entry.d_tag, DT_VERSYM | DT_VERDEF | DT_VERNEED))
        {
            return Err(LinkError::invalid("unsupported ELF32 symbol versioning"));
        }
        if dynamic.dyns.iter().any(|entry| {
            matches!(entry.d_tag, DT_TEXTREL | DT_SYMBOLIC | DT_PREINIT_ARRAY | DT_PREINIT_ARRAYSZ
                | 35..=37 | 0x6000_000f..=0x6000_0012)
                || (entry.d_tag == DT_FLAGS && entry.d_val & (DF_TEXTREL | DF_SYMBOLIC) != 0)
        }) || !elf.dynrelas.is_empty()
            || dynamic.info.pltrel == DT_RELA
        {
            return Err(LinkError::invalid(
                "unsupported ELF32 dynamic tags or relocation encoding",
            ));
        }
        let paths = if elf.runpaths.is_empty() {
            &elf.rpaths
        } else {
            &elf.runpaths
        };
        let search: Vec<_> = paths
            .iter()
            .flat_map(|entry| entry.split(':'))
            .take(MAX_OBJECTS + 1)
            .collect();
        if search.len() > MAX_OBJECTS
            || search
                .iter()
                .any(|directory| directory.len() > MAX_PATH_BYTES)
        {
            return Err(LinkError::invalid(
                "ELF32 library search path exceeds the limit",
            ));
        }
        let search = search.into_iter().map(str::to_owned).collect();
        let needed = dynamic
            .dyns
            .iter()
            .filter(|entry| entry.d_tag == DT_NEEDED)
            .map(|entry| {
                elf.dynstrtab
                    .get_at(entry.d_val as usize)
                    .filter(|name| !name.is_empty() && name.len() <= MAX_PATH_BYTES)
                    .map(str::to_owned)
                    .ok_or_else(|| LinkError::invalid("invalid DT_NEEDED library name"))
            })
            .take(MAX_OBJECTS + 1)
            .collect::<Result<Vec<_>, _>>()?;
        if needed.len() > MAX_OBJECTS || elf.dynsyms.len() > MAX_SYMBOLS {
            return Err(LinkError::invalid(
                "too many ELF32 libraries or dynamic symbols",
            ));
        }

        let mut exports = BTreeMap::new();
        for symbol in elf.dynsyms.iter() {
            if symbol.st_shndx != 0
                && matches!(symbol.st_bind(), STB_GLOBAL | STB_WEAK)
                && matches!(symbol.st_visibility(), STV_DEFAULT | STV_PROTECTED)
                && matches!(symbol.st_type(), STT_NOTYPE | STT_FUNC | STT_OBJECT)
            {
                let name = symbol_name(&elf, symbol.st_name)?;
                exports
                    .entry(name.to_owned())
                    .or_insert(definition(image, bias, symbol)?);
            }
        }

        if elf.dynrels.len() + elf.pltrelocs.len() > MAX_RELOCATIONS {
            return Err(LinkError::invalid("too many ELF32 relocations"));
        }
        let mut fixups = Vec::new();
        for reloc in elf.dynrels.iter().chain(elf.pltrelocs.iter()) {
            let kind = match reloc.r_type {
                0 => continue, // R_386_NONE
                kind @ (1 | 2 | 5 | 6 | 7 | 8) => kind as u8,
                kind => {
                    return Err(LinkError::invalid(format!(
                        "unsupported i386 relocation {kind}"
                    )));
                }
            };
            let symbol = if reloc.r_sym == 0 {
                None
            } else {
                if kind == 8 {
                    return Err(LinkError::invalid("R_386_RELATIVE contains a symbol"));
                }
                let symbol = elf
                    .dynsyms
                    .get(reloc.r_sym)
                    .ok_or_else(|| LinkError::invalid("invalid relocation symbol index"))?;
                if !matches!(
                    symbol.st_type(),
                    STT_NOTYPE | STT_FUNC | STT_OBJECT | STT_SECTION
                ) || !matches!(symbol.st_bind(), STB_LOCAL | STB_WEAK | STB_GLOBAL)
                {
                    return Err(LinkError::invalid(
                        "unsupported ELF32 symbol type or binding",
                    ));
                }
                let name = symbol_name(&elf, symbol.st_name)?;
                let local = (symbol.st_shndx != 0
                    && (symbol.st_bind() == STB_LOCAL || symbol.st_visibility() != STV_DEFAULT))
                    .then(|| definition(image, bias, symbol))
                    .transpose()?;
                Some(Reference {
                    name: name.to_owned(),
                    local,
                    weak: symbol.st_bind() == STB_WEAK,
                    size: symbol.st_size as u32,
                })
            };
            let width = if kind == 5 {
                symbol
                    .as_ref()
                    .map(|sym| u64::from(sym.size))
                    .filter(|&size| size != 0)
                    .ok_or_else(|| LinkError::invalid("invalid R_386_COPY size"))?
            } else {
                4
            };
            if !in_segment(image, reloc.r_offset, width, |flags| {
                flags == Protection::ReadWrite
            }) {
                return Err(LinkError::invalid(
                    "ELF32 relocation outside writable object data",
                ));
            }
            fixups.push(Fixup {
                kind,
                address: rebase(bias, reloc.r_offset)?,
                symbol,
            });
        }

        let entry = |tag| {
            dynamic
                .dyns
                .iter()
                .find(|entry| entry.d_tag == tag)
                .map_or(0, |entry| entry.d_val)
        };
        let init = (entry(DT_INIT) != 0)
            .then(|| {
                let address = entry(DT_INIT);
                if !in_segment(image, address, 1, executable) {
                    return Err(LinkError::invalid("DT_INIT outside executable object code"));
                }
                rebase(bias, address)
            })
            .transpose()?;
        let init_array = match (entry(DT_INIT_ARRAY), entry(DT_INIT_ARRAYSZ)) {
            (0, 0) => None,
            (address, size)
                if address != 0
                    && size != 0
                    && size.is_multiple_of(4)
                    && size / 4 <= MAX_INITIALIZERS
                    && in_segment(image, address, size, readable) =>
            {
                Some((rebase(bias, address)?, size / 4))
            }
            _ => return Err(LinkError::invalid("invalid ELF32 initializer array")),
        };
        let mut relro = None;
        for header in &elf.program_headers {
            let address = header.p_vaddr;
            if header.p_type == PT_DYNAMIC {
                let data = slice(bytes, header.p_offset, header.p_filesz)?;
                if header.p_memsz != header.p_filesz
                    || data.is_empty()
                    || !data.len().is_multiple_of(8)
                    || !image.segments.iter().any(|segment| {
                        address
                            .checked_sub(segment.address.0)
                            .and_then(|offset| slice(segment.data, offset, header.p_filesz).ok())
                            .is_some_and(|view| std::ptr::eq(view, data))
                    })
                {
                    return Err(LinkError::invalid(
                        "ELF32 dynamic table is outside its load segment",
                    ));
                }
            }
            if header.p_type == PT_GNU_RELRO {
                let start = address & !(PAGE - 1);
                let end = (address + header.p_memsz) & !(PAGE - 1);
                if end > start {
                    if relro.is_some()
                        || !image.segments.iter().any(|segment| {
                            segment.protection == Protection::ReadWrite
                                && start >= (segment.address.0 & !(PAGE - 1))
                                && end <= (segment.address.0 + segment.size).next_multiple_of(PAGE)
                        })
                    {
                        return Err(LinkError::invalid(
                            "ELF32 RELRO outside writable object pages",
                        ));
                    }
                    relro = Some(u64::from(bias) + start..u64::from(bias) + end);
                }
            }
        }
        Ok((
            Self {
                path,
                soname: elf
                    .soname
                    .filter(|name| name.len() <= MAX_PATH_BYTES)
                    .map(str::to_owned),
                search,
                exports,
                dependencies: Vec::new(),
            },
            Plan {
                bias,
                needed,
                fixups,
                init,
                init_array,
                relro,
            },
        ))
    }

    pub fn matches(&self, name: &str) -> bool {
        self.path == name
            || (!name.contains('/')
                && (self.soname.as_deref() == Some(name)
                    || self.path.rsplit('/').next() == Some(name)))
    }
}

impl Plan {
    pub fn initializers(&self, memory: &dyn GuestMemoryRead) -> Result<Vec<u32>, LinkError> {
        let mut functions: Vec<_> = self.init.into_iter().collect();
        if let Some((address, count)) = self.init_array {
            for index in 0..count {
                let address = read_word(memory, GuestAddress(u64::from(address) + index * 4))?;
                if !matches!(address, 0 | u32::MAX) {
                    memory.fetch(GuestAddress(u64::from(address)), &mut [0])?;
                    functions.push(address);
                }
            }
        }
        Ok(functions)
    }

    pub fn seal_relro(&self, memory: &mut dyn GuestMemory) -> Result<(), LinkError> {
        if let Some(range) = &self.relro {
            super::mappings(memory)?.protect(
                GuestAddress(range.start),
                range.end - range.start,
                Protection::Read,
            )?;
        }
        Ok(())
    }
}

fn definition(image: &Image<'_>, bias: u32, symbol: Sym) -> Result<Definition, LinkError> {
    let absolute = symbol.st_shndx == 0xfff1; // SHN_ABS
    let address = if absolute {
        symbol.st_value as u32
    } else if in_segment(image, symbol.st_value, symbol.st_size, |_| true) {
        rebase(bias, symbol.st_value)?
    } else {
        return Err(LinkError::invalid("ELF32 symbol outside its object"));
    };
    Ok(Definition {
        address,
        size: symbol.st_size as u32,
        absolute,
    })
}

fn symbol_name<'a>(elf: &Elf<'a>, offset: usize) -> Result<&'a str, LinkError> {
    elf.dynstrtab
        .get_at(offset)
        .filter(|name| name.len() <= MAX_SYMBOL_NAME)
        .ok_or_else(|| LinkError::invalid("invalid ELF32 symbol name"))
}

fn in_segment(
    image: &Image<'_>,
    address: u64,
    width: u64,
    permits: impl Fn(Protection) -> bool,
) -> bool {
    image.segments.iter().any(|segment| {
        permits(segment.protection)
            && address >= segment.address.0
            && address
                .checked_add(width)
                .is_some_and(|end| end <= segment.address.0 + segment.size)
    })
}

fn readable(p: Protection) -> bool {
    matches!(
        p,
        Protection::Read | Protection::ReadWrite | Protection::ReadExecute
    )
}

fn executable(p: Protection) -> bool {
    matches!(p, Protection::Execute | Protection::ReadExecute)
}

fn rebase(bias: u32, address: u64) -> Result<u32, LinkError> {
    u32::try_from(u64::from(bias) + address)
        .map_err(|_| LinkError::invalid("ELF32 address exceeds 32 bits"))
}

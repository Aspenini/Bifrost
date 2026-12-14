//! Portable dynamic linking for fixed-address i386 executables and their ELF32 shared objects.
//!
//! Libraries come from the caller's guest filesystem. The linker eagerly binds ordinary REL
//! relocations, applies RELRO, and returns initializers in dependency order for the caller to run
//! as guest code. Each process owns its namespace. The profile supports unversioned symbols and
//! flat i386 user segments. It rejects TLS, text relocations, and ELF32 PIE executables.

mod object;

use super::{Elf, StackAuxv, parse_image};
use bifrost_core::{
    CpuState, GuestAddress, GuestMappings, GuestMemory, GuestMemoryRead, MemoryError, Protection,
};
use bifrost_loader::{LoadError, PAGE};
use bifrost_memory::AddressSpace;
use object::{Definition, Fixup, Object, Plan};
use std::{fmt, io};

pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_OBJECTS: usize = 32;
const MAX_PATH_BYTES: usize = 4096;
const LIBRARIES: std::ops::Range<u64> = 0x2000_0000..0xa000_0000;
const GLOBAL_HANDLE: u32 = 1;
const BUILTIN_HANDLE: u32 = u32::MAX;

#[derive(Debug)]
pub struct LinkError(String);

impl LinkError {
    fn invalid(detail: impl Into<String>) -> Self {
        Self(detail.into())
    }
    fn at(self, path: &str) -> Self {
        Self(format!("{path}: {}", self.0))
    }
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LinkError {}

impl From<LoadError> for LinkError {
    fn from(error: LoadError) -> Self {
        Self(error.to_string())
    }
}

impl From<MemoryError> for LinkError {
    fn from(error: MemoryError) -> Self {
        Self(error.to_string())
    }
}

/// Guest addresses and sonames supplied by the process runtime for builtin libraries.
#[derive(Clone, Copy)]
pub struct Builtins {
    pub libraries: &'static [&'static str],
    pub symbol: fn(&str) -> Option<u32>,
}

pub struct LinkedProgram {
    pub memory: AddressSpace,
    pub cpu: CpuState,
    pub linker: Linker,
    /// Call each address once in order before entering the executable.
    pub initializers: Vec<u32>,
}

pub struct OpenedLibrary {
    pub handle: u32,
    /// Call these guest functions before returning this handle to the caller.
    pub initializers: Vec<u32>,
}

/// Process-local modules and symbol scopes used for both startup and `dlopen`.
pub struct Linker {
    objects: Vec<Object>,
    global: Vec<usize>,
    builtins: Builtins,
}

#[derive(Default)]
struct Pending {
    plans: Vec<Plan>,
    mappings: Vec<(GuestAddress, u64)>,
}

impl Linker {
    /// Maps the executable and its transitive dependencies without running any guest code.
    /// `AT_EXECFN`, or an absolute guest `argv[0]`, supplies the executable's `$ORIGIN`.
    pub fn start(
        elf: &Elf<'_>,
        args: &[&[u8]],
        environment: &[&[u8]],
        auxv: StackAuxv<'_>,
        builtins: Builtins,
        files: impl Fn(&str) -> io::Result<Vec<u8>>,
    ) -> Result<LinkedProgram, LinkError> {
        if !elf.dynamic_i386 {
            return Err(LinkError::invalid("expected a dynamic i386 executable"));
        }
        let path = auxv
            .executable
            .or_else(|| args.first().copied())
            .and_then(|name| std::str::from_utf8(name).ok())
            .filter(|name| name.len() <= MAX_PATH_BYTES && name.starts_with('/'))
            .unwrap_or("/program");
        let (mut memory, cpu) = elf.map_process(args, environment, auxv)?;
        let (program, plan) = Object::parse(path.to_owned(), elf.bytes, &elf.image, 0)
            .map_err(|error| error.at(path))?;
        let mut linker = Self {
            objects: vec![program],
            global: Vec::new(),
            builtins,
        };
        let mut pending = Pending {
            plans: vec![plan],
            ..Pending::default()
        };
        linker.load_dependencies(0, &mut pending, &mut memory, &files)?;
        let scope = linker.scope(0);
        let initializers = linker.finish(0, 0, &scope, &pending.plans, &mut memory)?;
        linker.global = scope;
        Ok(LinkedProgram {
            memory,
            cpu,
            linker,
            initializers,
        })
    }

    /// Loads a named library, or opens the global scope with `None`.
    /// Pass the address space returned with this linker. Failed loads leave existing modules
    /// and symbol scopes intact. Relative search directories are ignored. A library name
    /// without slashes is searched through the program's RUNPATH or RPATH, then `/lib` and
    /// `/usr/lib`, in the guest namespace.
    pub fn open(
        &mut self,
        name: Option<&str>,
        global: bool,
        memory: &mut dyn GuestMemory,
        files: impl Fn(&str) -> io::Result<Vec<u8>>,
    ) -> Result<OpenedLibrary, LinkError> {
        let Some(name) = name else {
            return Ok(OpenedLibrary {
                handle: GLOBAL_HANDLE,
                initializers: Vec::new(),
            });
        };
        if self.builtins.libraries.contains(&name) {
            return Ok(OpenedLibrary {
                handle: BUILTIN_HANDLE,
                initializers: Vec::new(),
            });
        }
        let first = self.objects.len();
        let mut pending = Pending::default();
        let result = (|| {
            let root = self.load_library(name, 0, &mut pending, memory, &files)?;
            self.load_dependencies(first, &mut pending, memory, &files)?;
            let scope = self.scope(root);
            let initializers = self.finish(root, first, &scope, &pending.plans, memory)?;
            if global {
                for index in scope {
                    if !self.global.contains(&index) {
                        self.global.push(index);
                    }
                }
            }
            Ok(OpenedLibrary {
                handle: root as u32 + 1,
                initializers,
            })
        })();
        if result.is_err() {
            self.objects.truncate(first);
            for (address, size) in pending.mappings.into_iter().rev() {
                mappings(memory)?.unmap(address, size)?;
            }
        }
        result
    }

    /// Resolves an unversioned symbol in an open handle and its dependencies.
    /// Handle zero and the program handle select the global scope.
    pub fn symbol(&self, handle: u32, name: &str) -> Option<u32> {
        if handle == BUILTIN_HANDLE {
            return (self.builtins.symbol)(name);
        }
        if handle <= GLOBAL_HANDLE {
            return self
                .global_symbol(name)
                .map(|symbol| symbol.address)
                .or_else(|| (self.builtins.symbol)(name));
        }
        let index = (handle - 1) as usize;
        self.objects.get(index)?;
        self.scope(index)
            .into_iter()
            .find_map(|index| self.objects[index].exports.get(name))
            .map(|symbol| symbol.address)
    }

    fn load_dependencies(
        &mut self,
        first: usize,
        pending: &mut Pending,
        memory: &mut dyn GuestMemory,
        files: &impl Fn(&str) -> io::Result<Vec<u8>>,
    ) -> Result<(), LinkError> {
        let mut parent = first;
        while let Some(plan) = pending.plans.get_mut(parent - first) {
            let needed = std::mem::take(&mut plan.needed);
            for name in needed {
                if !self.builtins.libraries.contains(&name.as_str()) {
                    let index = self.load_library(&name, parent, pending, memory, files)?;
                    self.objects[parent].dependencies.push(index);
                }
            }
            parent += 1;
        }
        Ok(())
    }

    fn load_library(
        &mut self,
        name: &str,
        parent: usize,
        pending: &mut Pending,
        memory: &mut dyn GuestMemory,
        files: &impl Fn(&str) -> io::Result<Vec<u8>>,
    ) -> Result<usize, LinkError> {
        if let Some(index) = self.objects.iter().position(|object| object.matches(name)) {
            return Ok(index);
        }
        let (path, bytes) = find(name, &self.objects[parent], files)?;
        if let Some(index) = self.objects.iter().position(|object| object.path == path) {
            return Ok(index);
        }
        let index = self.objects.len();
        if index >= MAX_OBJECTS {
            return Err(LinkError::invalid("too many loaded ELF32 objects"));
        }
        let (object, plan) =
            map_library(&path, &bytes, pending, memory).map_err(|error| error.at(&path))?;
        self.objects.push(object);
        pending.plans.push(plan);
        Ok(index)
    }

    fn scope(&self, root: usize) -> Vec<usize> {
        let mut order = vec![root];
        let mut index = 0;
        while let Some(&object) = order.get(index) {
            index += 1;
            for &dependency in &self.objects[object].dependencies {
                if !order.contains(&dependency) {
                    order.push(dependency);
                }
            }
        }
        order
    }

    fn global_symbol(&self, name: &str) -> Option<Definition> {
        self.global
            .iter()
            .find_map(|&index| self.objects[index].exports.get(name).copied())
    }

    fn finish(
        &self,
        root: usize,
        first: usize,
        scope: &[usize],
        plans: &[Plan],
        memory: &mut dyn GuestMemory,
    ) -> Result<Vec<u32>, LinkError> {
        // Apply shared-library relocations first so R_386_COPY reads fully relocated data.
        for (index, plan) in plans.iter().enumerate().rev() {
            let index = first + index;
            for fixup in &plan.fixups {
                self.relocate(index, plan.bias, fixup, scope, memory)
                    .map_err(|error| error.at(&self.objects[index].path))?;
            }
            plan.seal_relro(memory)?;
        }

        let mut order = Vec::new();
        self.init_order(root, first, &mut [false; MAX_OBJECTS], &mut order);
        let mut functions = Vec::new();
        for index in order {
            functions.extend(plans[index - first].initializers(memory)?);
        }
        Ok(functions)
    }

    fn init_order(
        &self,
        object: usize,
        first: usize,
        seen: &mut [bool; MAX_OBJECTS],
        order: &mut Vec<usize>,
    ) {
        if object < first || std::mem::replace(&mut seen[object], true) {
            return;
        }
        for &dependency in &self.objects[object].dependencies {
            self.init_order(dependency, first, seen, order);
        }
        order.push(object);
    }

    fn relocate(
        &self,
        object: usize,
        bias: u32,
        fixup: &Fixup,
        scope: &[usize],
        memory: &mut dyn GuestMemory,
    ) -> Result<(), LinkError> {
        let at = GuestAddress(u64::from(fixup.address));
        let symbol = if let Some(symbol) = &fixup.symbol {
            let definition = if fixup.kind == 5 {
                if object != 0 {
                    return Err(LinkError::invalid(
                        "R_386_COPY requires the main executable",
                    ));
                }
                scope
                    .iter()
                    .copied()
                    .filter(|&index| index != 0)
                    .find_map(|index| {
                        self.objects[index]
                            .exports
                            .get(&symbol.name)
                            .filter(|entry| !entry.absolute)
                            .copied()
                    })
            } else {
                symbol
                    .local
                    .or_else(|| self.global_symbol(&symbol.name))
                    .or_else(|| {
                        scope.iter().find_map(|&index| {
                            self.objects[index].exports.get(&symbol.name).copied()
                        })
                    })
                    .or_else(|| {
                        (self.builtins.symbol)(&symbol.name).map(|address| Definition {
                            address,
                            size: 0,
                            absolute: false,
                        })
                    })
            };
            if definition.is_none() && !symbol.weak {
                return Err(LinkError::invalid(format!(
                    "unresolved ELF32 symbol {}",
                    symbol.name
                )));
            }
            if fixup.kind == 5 {
                if let Some(definition) = definition {
                    if definition.size < symbol.size || symbol.size as usize > MAX_FILE_BYTES {
                        return Err(LinkError::invalid(
                            "R_386_COPY source is too small or exceeds the copy limit",
                        ));
                    }
                    let mut data = vec![0; symbol.size as usize];
                    memory.read(GuestAddress(u64::from(definition.address)), &mut data)?;
                    memory.write(at, &data)?;
                }
                return Ok(());
            }
            definition.map_or(0, |definition| definition.address)
        } else {
            0
        };
        let value = match fixup.kind {
            1 => symbol.wrapping_add(read_word(memory, at)?), // R_386_32
            2 => symbol
                .wrapping_add(read_word(memory, at)?)
                .wrapping_sub(fixup.address), // R_386_PC32
            6 | 7 => symbol,                                  // R_386_GLOB_DAT and R_386_JMP_SLOT
            8 => bias
                .checked_add(read_word(memory, at)?)
                .ok_or_else(|| LinkError::invalid("R_386_RELATIVE address exceeds 32 bits"))?,
            _ => unreachable!("supported relocations are checked while parsing"),
        };
        memory.write(at, &value.to_le_bytes())?;
        Ok(())
    }
}

fn find(
    name: &str,
    parent: &Object,
    files: &impl Fn(&str) -> io::Result<Vec<u8>>,
) -> Result<(String, Vec<u8>), LinkError> {
    if name.is_empty() || name.len() > MAX_PATH_BYTES {
        return Err(LinkError::invalid("invalid ELF32 library name"));
    }
    let origin = parent
        .path
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    let paths = if name.contains('/') {
        vec![name.to_owned()]
    } else {
        parent
            .search
            .iter()
            .map(|directory| {
                directory
                    .replace("${ORIGIN}", origin)
                    .replace("$ORIGIN", origin)
            })
            .filter(|directory| directory.starts_with('/'))
            .chain(["/lib".to_owned(), "/usr/lib".to_owned()])
            .map(|directory| format!("{}/{name}", directory.trim_end_matches('/')))
            .collect()
    };
    for path in paths {
        if path.len() > MAX_PATH_BYTES {
            continue;
        }
        match files(&path) {
            Ok(bytes) if bytes.len() <= MAX_FILE_BYTES => return Ok((path, bytes)),
            Ok(_) => return Err(LinkError::invalid("ELF32 file exceeds the size limit").at(&path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(LinkError::invalid(error.to_string()).at(&path)),
        }
    }
    Err(LinkError::invalid(format!("cannot find ELF32 shared object {name}")).at(&parent.path))
}

fn map_library(
    path: &str,
    bytes: &[u8],
    pending: &mut Pending,
    memory: &mut dyn GuestMemory,
) -> Result<(Object, Plan), LinkError> {
    let elf = parse_image(bytes, true)?;
    let image = &elf.image;
    let mut pages: Vec<_> = image
        .segments
        .iter()
        .map(|segment| {
            let start = segment.address.0 & !(PAGE - 1);
            let end = (segment.address.0 + segment.size).next_multiple_of(PAGE);
            (start, end, segment)
        })
        .collect();
    pages.sort_unstable_by_key(|page| page.0);
    let (Some(&(start, _, _)), Some(&(_, end, _))) = (pages.first(), pages.last()) else {
        return Err(LinkError::invalid(
            "ELF32 shared object has no loadable segments",
        ));
    };
    if pages.windows(2).any(|pair| pair[0].1 > pair[1].0)
        || end > LIBRARIES.end
        || end - start > MAX_FILE_BYTES as u64
    {
        return Err(LinkError::invalid(
            "unsupported ELF32 shared-object mapping extent",
        ));
    }
    let size = end - start;
    let target = start.max(LIBRARIES.start)..LIBRARIES.end;
    let address = mappings(memory)?.map_in_range(target, size, Protection::ReadWrite)?;
    pending.mappings.push((address, size));
    let bias = (address.0 - start) as u32;
    let (object, plan) = Object::parse(path.to_owned(), bytes, image, bias)?;
    for segment in &image.segments {
        memory.write(
            GuestAddress(u64::from(bias) + segment.address.0),
            segment.data,
        )?;
    }
    let mappings = mappings(memory)?;
    mappings.protect(address, size, Protection::None)?;
    for (start, end, segment) in pages {
        mappings.protect(
            GuestAddress(u64::from(bias) + start),
            end - start,
            segment.protection,
        )?;
    }
    Ok((object, plan))
}

fn mappings(memory: &mut dyn GuestMemory) -> Result<&mut dyn GuestMappings, LinkError> {
    memory
        .mappings()
        .ok_or_else(|| LinkError::invalid("ELF32 linking requires guest page mappings"))
}

fn read_word(memory: &dyn GuestMemoryRead, address: GuestAddress) -> Result<u32, MemoryError> {
    let mut word = [0; 4];
    memory.read(address, &mut word)?;
    Ok(u32::from_le_bytes(word))
}

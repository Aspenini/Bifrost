//! Guest cdecl services and constructor continuations for the portable Linux i386 linker.

use super::{FileAccess, FileProvider, LinuxStartup, OpenOptions, RunError};
use bifrost_core::{CpuState, GuestAddress, GuestMemory, GuestMemoryRead, Protection, X86_32State};
use bifrost_loader::{LoadError, PAGE};
use bifrost_loader_elf::{
    Elf,
    i386::{Builtins, LinkedProgram, Linker, MAX_FILE_BYTES},
};
use bifrost_memory::AddressSpace;
use std::io;

// Code relocation slots point into an inaccessible guest page. Only these named entry PCs
// are intercepted by the dispatcher. The following page holds the last dlerror string.
const SERVICES: u32 = 0xafff_0000;
const DLOPEN: u32 = SERVICES;
const DLSYM: u32 = SERVICES + 4;
const DLERROR: u32 = SERVICES + 8;
const INITIALIZER_RETURN: u32 = SERVICES + 12;
const ERROR_STRING: u32 = SERVICES + PAGE as u32;
const RTLD_GLOBAL: u32 = 0x100;
const RTLD_MODE: u32 = 3;

pub(super) struct Dynamic {
    linker: Linker,
    startup: Option<Vec<u32>>,
    calls: Vec<Constructors>,
    error: Option<String>,
}

struct Constructors {
    resume: X86_32State,
    pending: std::vec::IntoIter<u32>,
}

impl Dynamic {
    pub(super) fn prepare(
        elf: &Elf<'_>,
        startup: LinuxStartup<'_>,
        files: &dyn FileProvider,
    ) -> Result<(AddressSpace, CpuState, Self), RunError> {
        let builtins = Builtins {
            libraries: &["libdl.so.2"],
            symbol: |name| match name {
                "dlopen" => Some(DLOPEN),
                "dlsym" => Some(DLSYM),
                "dlerror" => Some(DLERROR),
                _ => None,
            },
        };
        let LinkedProgram {
            mut memory,
            cpu,
            linker,
            initializers,
        } = Linker::start(
            elf,
            startup.args,
            startup.environment,
            startup.auxv,
            builtins,
            |path| read_library(files, path),
        )
        .map_err(RunError::Linker)?;
        memory
            .map(guest(SERVICES), PAGE, Protection::Guard)
            .map_err(LoadError::from)?;
        memory
            .map(guest(ERROR_STRING), PAGE, Protection::ReadWrite)
            .map_err(LoadError::from)?;
        Ok((
            memory,
            cpu,
            Self {
                linker,
                startup: Some(initializers),
                calls: Vec::new(),
                error: None,
            },
        ))
    }

    /// Handles a linker call or arranges the next guest constructor. Nested `dlopen` calls
    /// suspend their own caller until their constructors return, sharing the process budget.
    pub(super) fn dispatch(
        &mut self,
        cpu: &mut X86_32State,
        memory: &mut dyn GuestMemory,
        files: &dyn FileProvider,
    ) -> Result<bool, RunError> {
        if let Some(startup) = self.startup.take()
            && !startup.is_empty()
        {
            self.schedule(cpu, startup, memory)?;
            return Ok(true);
        }
        if cpu.eip == INITIALIZER_RETURN && !self.calls.is_empty() {
            self.advance(cpu, memory)?;
            return Ok(true);
        }

        let esp = u64::from(cpu.gpr[4]);
        let mut initializers = Vec::new();
        let result = match cpu.eip {
            DLOPEN => {
                let [name, flags] = arguments(memory, esp)?;
                let name = if name == 0 {
                    Ok(None)
                } else {
                    read_string(memory, name).map(Some)
                };
                if !matches!(flags & RTLD_MODE, 1 | 2) || flags & !(RTLD_MODE | RTLD_GLOBAL) != 0 {
                    self.fail("unsupported dlopen flags")
                } else {
                    match name.and_then(|name| {
                        self.linker
                            .open(name.as_deref(), flags & RTLD_GLOBAL != 0, memory, |path| {
                                read_library(files, path)
                            })
                            .map_err(|error| error.to_string())
                    }) {
                        Ok(library) => {
                            initializers = library.initializers;
                            library.handle
                        }
                        Err(error) => self.fail(error),
                    }
                }
            }
            DLSYM => {
                let [handle, name] = arguments(memory, esp)?;
                match read_string(memory, name) {
                    Ok(name) => self
                        .linker
                        .symbol(handle, &name)
                        .unwrap_or_else(|| self.fail(format!("undefined symbol: {name}"))),
                    Err(error) => self.fail(error),
                }
            }
            DLERROR => {
                if let Some(message) = self.error.take() {
                    let mut bytes = message.into_bytes();
                    bytes.truncate(PAGE as usize - 1);
                    bytes.push(0);
                    memory
                        .write(guest(ERROR_STRING), &bytes)
                        .map_err(LoadError::from)?;
                    ERROR_STRING
                } else {
                    0
                }
            }
            _ => return Ok(false),
        };
        cpu.eip = word(memory, esp)?;
        cpu.gpr[4] = cpu.gpr[4].wrapping_add(4);
        cpu.gpr[0] = result;
        if !initializers.is_empty() {
            self.schedule(cpu, initializers, memory)?;
        }
        Ok(true)
    }

    fn fail(&mut self, message: impl Into<String>) -> u32 {
        self.error = Some(message.into());
        0
    }

    fn schedule(
        &mut self,
        cpu: &mut X86_32State,
        initializers: Vec<u32>,
        memory: &mut dyn GuestMemory,
    ) -> Result<(), RunError> {
        self.calls.push(Constructors {
            resume: cpu.clone(),
            pending: initializers.into_iter(),
        });
        self.advance(cpu, memory)
    }

    fn advance(
        &mut self,
        cpu: &mut X86_32State,
        memory: &mut dyn GuestMemory,
    ) -> Result<(), RunError> {
        let frame = self
            .calls
            .last_mut()
            .expect("a constructor continuation is active");
        *cpu = frame.resume.clone();
        if let Some(entry) = frame.pending.next() {
            let stack = (cpu.gpr[4] & !15)
                .checked_sub(4)
                .ok_or(LoadError::Invalid("i386 constructor stack"))?;
            memory
                .write(guest(stack), &INITIALIZER_RETURN.to_le_bytes())
                .map_err(LoadError::from)?;
            cpu.gpr[4] = stack;
            cpu.eip = entry;
        } else {
            self.calls.pop();
        }
        Ok(())
    }
}

fn guest(value: u32) -> GuestAddress {
    GuestAddress(u64::from(value))
}

fn arguments(memory: &dyn GuestMemoryRead, esp: u64) -> Result<[u32; 2], LoadError> {
    Ok([word(memory, esp + 4)?, word(memory, esp + 8)?])
}

fn word(memory: &dyn GuestMemoryRead, address: u64) -> Result<u32, LoadError> {
    if address + 4 > u64::from(u32::MAX) + 1 {
        return Err(LoadError::Invalid("i386 dynamic service stack"));
    }
    let mut bytes = [0; 4];
    memory.read(GuestAddress(address), &mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_string(memory: &dyn GuestMemoryRead, address: u32) -> Result<String, String> {
    if address == 0 {
        return Err("null ELF32 name".into());
    }
    let mut name = Vec::new();
    for offset in 0..PAGE as u32 {
        let address = address
            .checked_add(offset)
            .ok_or("invalid ELF32 name address")?;
        let mut byte = [0];
        memory
            .read(guest(address), &mut byte)
            .map_err(|error| error.to_string())?;
        if byte[0] == 0 {
            return String::from_utf8(name).map_err(|_| "invalid UTF-8 ELF32 name".into());
        }
        name.push(byte[0]);
    }
    Err("unterminated ELF32 name".into())
}

fn read_library(files: &dyn FileProvider, path: &str) -> io::Result<Vec<u8>> {
    let file = files.open_file(
        path.as_bytes(),
        OpenOptions {
            access: FileAccess::Read,
            create: false,
            exclusive: false,
            truncate: false,
            append: false,
            mode: 0,
        },
    )?;
    let length = usize::try_from(file.length()?)
        .ok()
        .filter(|&length| length <= MAX_FILE_BYTES)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "ELF32 file exceeds the size limit",
            )
        })?;
    let mut bytes = vec![0; length];
    let mut offset = 0;
    while offset < length {
        let count = file.read_at(offset as u64, &mut bytes[offset..])?;
        if count == 0 || count > length - offset {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        offset += count;
    }
    Ok(bytes)
}

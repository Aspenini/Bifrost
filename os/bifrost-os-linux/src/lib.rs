//! Bounded Linux x86 syscall provider with explicit standard streams.
//!
//! The x86-64 and i386 profiles share file and stream services. The x86-64 profile also provides
//! `openat` (with `AT_FDCWD`), `lseek`, and anonymous memory mappings. See
//! [`Linux::i386_syscall`] for the i386 ABI and supported calls. [`Vfs`] serves read-only mounts.
//! [`Linux::with_files`] accepts a caller-owned [`FileProvider`] for streamed and writable files.
//! A process address space also supports private anonymous `mmap`, whole-allocation `mprotect`
//! and `munmap`, and a bounded `brk` heap. File data is copied through checked guest memory.
//! Unsupported syscalls report their number and guest PC by default.
mod mappings;

use bifrost_core::{
    GuestAddress, GuestIsa, GuestMemory, GuestThreadId, X86State, validate_guest_access,
};
pub use bifrost_vfs::{FileAccess, FileProvider, OpenFile, OpenOptions, Vfs};
use std::{collections::BTreeMap, fmt, io, io::Write, num::NonZeroU8};

const EFAULT: i64 = -14;
const EBADF: i64 = -9;
const EINVAL: i64 = -22;
const ENOENT: i64 = -2;
const EACCES: i64 = -13;
const EIO: i64 = -5;
const EMFILE: i64 = -24;
const ESPIPE: i64 = -29;
const EOVERFLOW: i64 = -75;
const ENOSYS: i64 = -38;
const MAX_IO: u64 = 65536;

pub struct Io<'a> {
    pub input: &'a [u8],
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsupportedSyscall {
    pub number: u64,
    pub pc: GuestAddress,
}

/// How the process handles calls outside the implemented Linux profile.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UnknownSyscalls {
    /// Return a diagnostic identifying the call and its guest PC.
    #[default]
    Error,
    /// Return Linux `-ENOSYS` to allow the guest to handle the missing service.
    Enosys,
}
impl fmt::Display for UnsupportedSyscall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unsupported Linux syscall {} at {:#x}",
            self.number, self.pc.0
        )
    }
}
impl std::error::Error for UnsupportedSyscall {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyscallExit {
    Continue,
    Exit(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadSyscall {
    Continue,
    Yield,
    ExitThread(u8),
    ExitGroup(u8),
}
struct File<'a> {
    handle: Box<dyn OpenFile + 'a>,
    options: OpenOptions,
    offset: i64,
}

pub struct Linux<'a> {
    io: Io<'a>,
    provider: &'a dyn FileProvider,
    files: BTreeMap<u64, File<'a>>,
    input_offset: i64,
    closed_standard: [bool; 3],
    mappings: mappings::AnonymousMappings,
    unknown_syscalls: UnknownSyscalls,
}

impl<'a> Linux<'a> {
    pub fn new(io: Io<'a>, vfs: &'a Vfs) -> Self {
        Self::with_files(io, vfs)
    }

    /// Creates a Linux provider with file handles supplied by the containing application.
    pub fn with_files(io: Io<'a>, provider: &'a dyn FileProvider) -> Self {
        Self {
            io,
            provider,
            files: BTreeMap::new(),
            input_offset: 0,
            closed_standard: [false; 3],
            mappings: mappings::AnonymousMappings::default(),
            unknown_syscalls: UnknownSyscalls::default(),
        }
    }

    /// Sets the policy for unsupported syscalls before this service is attached to a process.
    pub fn with_unknown_syscalls(mut self, policy: UnknownSyscalls) -> Self {
        self.unknown_syscalls = policy;
        self
    }

    /// Exposes the same guest filesystem to the image linker and Linux file syscalls.
    pub fn file_provider(&self) -> &dyn FileProvider {
        self.provider
    }

    /// Handles an already fetched two-byte SYSCALL at the current guest PC.
    pub fn syscall(
        &mut self,
        cpu: &mut X86State,
        memory: &mut dyn GuestMemory,
    ) -> Result<SyscallExit, UnsupportedSyscall> {
        Ok(match self.thread_syscall(cpu, GuestThreadId(1), memory)? {
            ThreadSyscall::Continue | ThreadSyscall::Yield => SyscallExit::Continue,
            ThreadSyscall::ExitThread(status) | ThreadSyscall::ExitGroup(status) => {
                SyscallExit::Exit(status)
            }
        })
    }

    /// Handles a syscall for a thread in a cooperatively scheduled guest process.
    pub fn thread_syscall(
        &mut self,
        cpu: &mut X86State,
        thread: GuestThreadId,
        memory: &mut dyn GuestMemory,
    ) -> Result<ThreadSyscall, UnsupportedSyscall> {
        let [number, arg0, arg1, arg2] = [cpu.gpr[0], cpu.gpr[7], cpu.gpr[6], cpu.gpr[2]];
        let result = match number {
            0 => self.read(arg0, GuestAddress(arg1), arg2, memory),
            1 => self.write(arg0, GuestAddress(arg1), arg2, memory),
            2 => self.open(GuestAddress(arg0), arg1, arg2, memory),
            3 => self.close(arg0),
            8 => self.seek(arg0, arg1 as i64, arg2),
            9..=12 => self.mappings.dispatch(
                number,
                [arg0, arg1, arg2, cpu.gpr[10], cpu.gpr[8], cpu.gpr[9]],
                memory.mappings(),
            ),
            24 => 0, // sched_yield
            39 => 1, // Synthetic process ID.
            60 => return Ok(ThreadSyscall::ExitThread(arg0 as u8)),
            186 => thread.0 as i64,
            231 => return Ok(ThreadSyscall::ExitGroup(arg0 as u8)),
            257 if arg0 as i64 == -100 => self.open(GuestAddress(arg1), arg2, cpu.gpr[10], memory),
            257 => EINVAL,
            _ => self.unsupported(number, cpu.rip)?,
        };
        let next = cpu.rip.0.wrapping_add(2);
        cpu.gpr[0] = result as u64;
        cpu.gpr[1] = next; // RCX
        cpu.gpr[11] = cpu.rflags;
        cpu.rip = GuestAddress(next);
        if number == 24 {
            Ok(ThreadSyscall::Yield)
        } else {
            Ok(ThreadSyscall::Continue)
        }
    }

    /// Handles an already fetched Linux i386 `int 0x80`. The initial profile covers
    /// read, write, open, close, process/thread IDs, yield, and exit. Return values
    /// are written to EAX and the other guest registers and flags are preserved.
    pub fn i386_syscall(
        &mut self,
        cpu: &mut bifrost_core::X86_32State,
        thread: GuestThreadId,
        memory: &mut dyn GuestMemory,
    ) -> Result<ThreadSyscall, UnsupportedSyscall> {
        let [number, arg0, arg1, arg2] =
            [cpu.gpr[0], cpu.gpr[3], cpu.gpr[1], cpu.gpr[2]].map(u64::from);
        let buffer_end = arg1 + arg2;
        let result = match number {
            1 => return Ok(ThreadSyscall::ExitThread(arg0 as u8)),
            3 | 4 if buffer_end > u64::from(u32::MAX) + 1 => EFAULT,
            3 => self.read(arg0, GuestAddress(arg1), arg2, memory),
            4 => self.write(arg0, GuestAddress(arg1), arg2, memory),
            5 => self.open(GuestAddress(arg0), arg1, arg2, memory),
            6 => self.close(arg0),
            20 => 1,  // Synthetic process ID.
            158 => 0, // sched_yield
            224 => thread.0 as i64,
            252 => return Ok(ThreadSyscall::ExitGroup(arg0 as u8)),
            _ => self.unsupported(number, GuestAddress(u64::from(cpu.eip)))?,
        };
        cpu.gpr[0] = result as u32;
        cpu.eip = cpu.eip.wrapping_add(2);
        if number == 158 {
            Ok(ThreadSyscall::Yield)
        } else {
            Ok(ThreadSyscall::Continue)
        }
    }

    fn unsupported(&self, number: u64, pc: GuestAddress) -> Result<i64, UnsupportedSyscall> {
        match self.unknown_syscalls {
            UnknownSyscalls::Enosys => Ok(ENOSYS),
            _ => Err(UnsupportedSyscall { number, pc }),
        }
    }

    fn write(
        &mut self,
        fd: u64,
        address: GuestAddress,
        count: u64,
        memory: &dyn GuestMemory,
    ) -> i64 {
        if let Some(out) = match fd {
            1 if !self.closed_standard[1] => Some(&mut self.io.stdout),
            2 if !self.closed_standard[2] => Some(&mut self.io.stderr),
            _ => None,
        } {
            return match guest_bytes(memory, address, count) {
                Ok(bytes) => out.write(&bytes).map_or(EIO, |count| count as i64),
                Err(error) => error,
            };
        }

        let Some(file) = self
            .files
            .get_mut(&fd)
            .filter(|file| file.options.access.writable())
        else {
            return EBADF;
        };
        let bytes = match guest_bytes(memory, address, count) {
            Ok(bytes) => bytes,
            Err(error) => return error,
        };
        if bytes.is_empty() {
            return 0;
        }
        let offset = file.offset as u64;
        let written = if file.options.append {
            file.handle.append(&bytes)
        } else if file.offset.checked_add(bytes.len() as i64).is_some() {
            file.handle
                .write_at(offset, &bytes)
                .map(|count| (offset, count))
        } else {
            return EOVERFLOW;
        };
        let (start, written) = match written {
            Ok((start, written)) if written <= bytes.len() => (start, written),
            Ok(_) => return EIO,
            Err(error) => return file_errno(error),
        };
        let Some(position) = start
            .checked_add(written as u64)
            .and_then(|end| i64::try_from(end).ok())
        else {
            return EOVERFLOW;
        };
        file.offset = position;
        written as i64
    }

    fn read(
        &mut self,
        fd: u64,
        address: GuestAddress,
        count: u64,
        memory: &mut dyn GuestMemory,
    ) -> i64 {
        let count = count.min(MAX_IO) as usize;
        if fd == 0 && !self.closed_standard[0] {
            let start = self.input_offset as usize;
            let len = (self.io.input.len() - start).min(count);
            let result = copy_to_guest(memory, address, &self.io.input[start..start + len]);
            if result >= 0 {
                self.input_offset += result;
            }
            return result;
        }
        let Some(file) = self
            .files
            .get_mut(&fd)
            .filter(|file| file.options.access.readable())
        else {
            return EBADF;
        };
        let mut bytes = vec![0; count];
        let len = match file.handle.read_at(file.offset as u64, &mut bytes) {
            Ok(len) if len <= bytes.len() => len,
            Ok(_) => return EIO,
            Err(error) => return file_errno(error),
        };
        let Some(position) = file.offset.checked_add(len as i64) else {
            return EOVERFLOW;
        };
        let result = copy_to_guest(memory, address, &bytes[..len]);
        if result >= 0 {
            file.offset = position;
        }
        result
    }

    fn seek(&mut self, fd: u64, offset: i64, origin: u64) -> i64 {
        if fd < 3 {
            return if self.closed_standard[fd as usize] {
                EBADF
            } else {
                ESPIPE
            };
        }
        let Some(file) = self.files.get_mut(&fd) else {
            return EBADF;
        };
        let base = match origin {
            0 => 0,
            1 => file.offset,
            2 => match file.handle.length() {
                Ok(len) => match i64::try_from(len) {
                    Ok(len) => len,
                    Err(_) => return EOVERFLOW,
                },
                Err(error) => return file_errno(error),
            },
            _ => return EINVAL,
        };
        let Some(position) = base.checked_add(offset) else {
            return EOVERFLOW;
        };
        if position < 0 {
            return EINVAL;
        }
        file.offset = position;
        position
    }

    fn close(&mut self, fd: u64) -> i64 {
        if let Some(closed) = self.closed_standard.get_mut(fd as usize).filter(|_| fd < 3) {
            if *closed {
                return EBADF;
            }
            *closed = true;
            return 0;
        }
        if self.files.remove(&fd).is_some() {
            0
        } else {
            EBADF
        }
    }

    fn open(
        &mut self,
        address: GuestAddress,
        flags: u64,
        mode: u64,
        memory: &dyn GuestMemory,
    ) -> i64 {
        const CREATE: u64 = 0x40;
        const EXCLUSIVE: u64 = 0x80;
        const TRUNCATE: u64 = 0x200;
        const APPEND: u64 = 0x400;
        const LARGEFILE: u64 = 0x8000;
        const CLOEXEC: u64 = 0x80000;
        if flags & !(3 | CREATE | EXCLUSIVE | TRUNCATE | APPEND | LARGEFILE | CLOEXEC) != 0 {
            return EINVAL;
        }
        let access = match flags & 3 {
            0 => FileAccess::Read,
            1 => FileAccess::Write,
            2 => FileAccess::ReadWrite,
            _ => return EINVAL,
        };
        let options = OpenOptions {
            access,
            create: flags & CREATE != 0,
            exclusive: flags & EXCLUSIVE != 0,
            truncate: flags & TRUNCATE != 0,
            append: flags & APPEND != 0,
            mode: if flags & CREATE == 0 {
                0
            } else {
                (mode & 0o7777) as u32
            },
        };
        let mut path = Vec::new();
        for i in 0..4096 {
            let mut byte = [0];
            let Some(address) = address.checked_add(i) else {
                return EFAULT;
            };
            if !address.is_canonical_48() || memory.read(address, &mut byte).is_err() {
                return EFAULT;
            }
            if byte[0] == 0 {
                let Some(fd) = (3..1024).find(|id| !self.files.contains_key(id)) else {
                    return EMFILE;
                };
                let handle = match self.provider.open_file(&path, options) {
                    Ok(handle) => handle,
                    Err(error) => return file_errno(error),
                };
                self.files.insert(
                    fd,
                    File {
                        handle,
                        options,
                        offset: 0,
                    },
                );
                return fd as i64;
            }
            path.push(byte[0]);
        }
        EINVAL
    }
}

fn guest_bytes(
    memory: &dyn GuestMemory,
    address: GuestAddress,
    count: u64,
) -> Result<Vec<u8>, i64> {
    let mut bytes = vec![0; count.min(MAX_IO) as usize];
    if !valid_span(address, bytes.len()) || memory.read(address, &mut bytes).is_err() {
        return Err(EFAULT);
    }
    Ok(bytes)
}

fn copy_to_guest(memory: &mut dyn GuestMemory, address: GuestAddress, bytes: &[u8]) -> i64 {
    if !valid_span(address, bytes.len()) || memory.write(address, bytes).is_err() {
        return EFAULT;
    }
    bytes.len() as i64
}

fn file_errno(error: io::Error) -> i64 {
    match error.kind() {
        io::ErrorKind::NotFound => ENOENT,
        io::ErrorKind::PermissionDenied => EACCES,
        io::ErrorKind::InvalidInput => EINVAL,
        io::ErrorKind::AlreadyExists => -17, // EEXIST
        io::ErrorKind::NotADirectory => -20, // ENOTDIR
        io::ErrorKind::IsADirectory => -21,  // EISDIR
        io::ErrorKind::Unsupported => -95,   // EOPNOTSUPP
        _ => EIO,
    }
}

fn valid_span(address: GuestAddress, len: usize) -> bool {
    let Some(last) = address.checked_add(len.saturating_sub(1) as u64) else {
        return false;
    };
    len == 0
        || (validate_guest_access(GuestIsa::X86_64, address, NonZeroU8::MIN, NonZeroU8::MIN)
            .is_ok()
            && last.is_canonical_48()
            && ((last.0 ^ address.0) >> 47) == 0)
}

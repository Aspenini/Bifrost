//! Host-independent system operations.
//!
//! Guest environments request clocks, sleeping, environment values, random bytes, console
//! output and files as typed [`Operation`] values. A [`HostAdapter`] performs them and
//! reports which [`Facility`] groups it supports, so a consumer can discover what a host
//! offers before running a guest and reject requests it cannot satisfy.
//!
//! Adapters:
//!
//! - [`VirtualHost`] keeps files, clocks, environment and randomness in memory and is fully
//!   deterministic, for tests and reproducible runs.
//! - `StdHost`, with the `std` feature, maps operations onto the host operating system inside
//!   a sandbox root, with an explicit environment allowlist.
//! - [`Journal`] records the operations of any adapter, and [`Replay`] answers them again
//!   without a host, failing on the first divergence.
#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

use alloc::{collections::VecDeque, string::String, vec::Vec};
use core::fmt;

#[cfg(feature = "std")]
mod std_host;
mod virtual_host;

#[cfg(feature = "std")]
pub use std_host::StdHost;
pub use virtual_host::VirtualHost;

/// A group of related operations that an adapter supports or not as a whole.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Facility {
    MonotonicClock,
    WallClock,
    Sleep,
    Environment,
    Random,
    Console,
    /// Opening, reading and inspecting files.
    FileRead,
    /// Creating, writing and removing files.
    FileWrite,
}

impl Facility {
    pub const ALL: [Self; 8] = [
        Self::MonotonicClock,
        Self::WallClock,
        Self::Sleep,
        Self::Environment,
        Self::Random,
        Self::Console,
        Self::FileRead,
        Self::FileWrite,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::MonotonicClock => "monotonic-clock",
            Self::WallClock => "wall-clock",
            Self::Sleep => "sleep",
            Self::Environment => "environment",
            Self::Random => "random",
            Self::Console => "console",
            Self::FileRead => "file-read",
            Self::FileWrite => "file-write",
        }
    }

    const fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// The set of facilities an adapter supports.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Facilities(u16);

impl Facilities {
    pub const NONE: Self = Self(0);

    pub const fn all() -> Self {
        let mut bits = 0;
        let mut index = 0;
        while index < Facility::ALL.len() {
            bits |= Facility::ALL[index].bit();
            index += 1;
        }
        Self(bits)
    }

    #[must_use]
    pub const fn with(self, facility: Facility) -> Self {
        Self(self.0 | facility.bit())
    }

    #[must_use]
    pub const fn without(self, facility: Facility) -> Self {
        Self(self.0 & !facility.bit())
    }

    pub const fn contains(self, facility: Facility) -> bool {
        self.0 & facility.bit() != 0
    }

    pub fn iter(self) -> impl Iterator<Item = Facility> {
        Facility::ALL
            .into_iter()
            .filter(move |facility| self.contains(*facility))
    }
}

impl FromIterator<Facility> for Facilities {
    fn from_iter<T: IntoIterator<Item = Facility>>(iter: T) -> Self {
        iter.into_iter().fold(Self::NONE, Self::with)
    }
}

/// An absolute guest path: `/`-separated components with no `.`, `..` or empty components.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GuestPath(String);

impl GuestPath {
    /// Normalizes `path`. Repeated separators and `.` are removed. `..`, NUL, relative paths,
    /// paths longer than 4096 bytes and paths that name the root are rejected.
    pub fn new(path: &str) -> Result<Self, SysError> {
        if !path.starts_with('/') || path.len() > 4096 || path.contains('\0') {
            return Err(SysError::InvalidPath);
        }
        let mut out = String::new();
        for component in path.split('/') {
            match component {
                "" | "." => continue,
                ".." => return Err(SysError::InvalidPath),
                // Separators of other hosts must not split a component there.
                _ if component.contains('\\') || component.contains(':') => {
                    return Err(SysError::InvalidPath);
                }
                _ => {}
            }
            out.push('/');
            out.push_str(component);
        }
        if out.is_empty() {
            return Err(SysError::InvalidPath);
        }
        Ok(Self(out))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The components after the leading separator.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.0[1..].split('/')
    }
}

impl fmt::Display for GuestPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// An open file.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Handle(pub u32);

/// How a file is opened.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum OpenMode {
    Read,
    /// Creates the file or truncates an existing one.
    Create,
    /// Creates the file if needed and writes at its end.
    Append,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SeekFrom {
    Start(u64),
    End(i64),
    Current(i64),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Metadata {
    pub len: u64,
    pub directory: bool,
}

/// A request to the host.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Operation {
    /// Nanoseconds since an arbitrary fixed point that never moves backwards.
    MonotonicNanos,
    /// Nanoseconds since 1970-01-01 00:00 UTC.
    WallClockNanos,
    Sleep {
        nanos: u64,
    },
    Environment {
        name: String,
    },
    Random {
        len: usize,
    },
    Console {
        stream: Stream,
        bytes: Vec<u8>,
    },
    Open {
        path: GuestPath,
        mode: OpenMode,
    },
    Read {
        handle: Handle,
        len: usize,
    },
    Write {
        handle: Handle,
        bytes: Vec<u8>,
    },
    Seek {
        handle: Handle,
        from: SeekFrom,
    },
    Close {
        handle: Handle,
    },
    Metadata {
        path: GuestPath,
    },
    /// The names of a directory's entries, sorted.
    ReadDirectory {
        path: GuestPath,
    },
    Remove {
        path: GuestPath,
    },
}

impl Operation {
    pub const fn facility(&self) -> Facility {
        match self {
            Self::MonotonicNanos => Facility::MonotonicClock,
            Self::WallClockNanos => Facility::WallClock,
            Self::Sleep { .. } => Facility::Sleep,
            Self::Environment { .. } => Facility::Environment,
            Self::Random { .. } => Facility::Random,
            Self::Console { .. } => Facility::Console,
            Self::Open {
                mode: OpenMode::Read,
                ..
            }
            | Self::Read { .. }
            | Self::Seek { .. }
            | Self::Close { .. }
            | Self::Metadata { .. }
            | Self::ReadDirectory { .. } => Facility::FileRead,
            Self::Open { .. } | Self::Write { .. } | Self::Remove { .. } => Facility::FileWrite,
        }
    }
}

/// The result of a successful operation.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Outcome {
    Done,
    Nanos(u64),
    Text(Option<String>),
    Bytes(Vec<u8>),
    Count(usize),
    Position(u64),
    Handle(Handle),
    Metadata(Metadata),
    Names(Vec<String>),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum SysError {
    /// The adapter does not provide the facility.
    Unsupported(Facility),
    InvalidPath,
    InvalidHandle,
    NotFound,
    PermissionDenied,
    /// A host error without a portable classification.
    Host(String),
    /// A replayed run asked for something other than what was recorded.
    Divergence {
        expected: Option<Operation>,
        found: Operation,
    },
}

impl fmt::Display for SysError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(facility) => {
                write!(formatter, "the host does not provide {}", facility.name())
            }
            Self::InvalidPath => formatter.write_str("invalid guest path"),
            Self::InvalidHandle => formatter.write_str("invalid file handle"),
            Self::NotFound => formatter.write_str("no such file"),
            Self::PermissionDenied => formatter.write_str("permission denied"),
            Self::Host(message) => write!(formatter, "host error: {message}"),
            Self::Divergence { expected, found } => {
                write!(formatter, "replay expected {expected:?}, found {found:?}")
            }
        }
    }
}

impl core::error::Error for SysError {}

/// Performs system operations for a guest environment.
pub trait HostAdapter {
    /// The facilities this adapter provides. Operations of any other facility return
    /// [`SysError::Unsupported`].
    fn facilities(&self) -> Facilities;

    fn perform(&mut self, operation: Operation) -> Result<Outcome, SysError>;

    /// Rejects `required` facilities that the adapter lacks, before a guest runs.
    fn require(&self, required: Facilities) -> Result<(), SysError> {
        let available = self.facilities();
        match required
            .iter()
            .find(|facility| !available.contains(*facility))
        {
            Some(missing) => Err(SysError::Unsupported(missing)),
            None => Ok(()),
        }
    }
}

impl<H: HostAdapter + ?Sized> HostAdapter for &mut H {
    fn facilities(&self) -> Facilities {
        (**self).facilities()
    }

    fn perform(&mut self, operation: Operation) -> Result<Outcome, SysError> {
        (**self).perform(operation)
    }
}

/// One recorded operation and its result.
pub type Entry = (Operation, Result<Outcome, SysError>);

/// Records every operation an adapter performs.
#[derive(Debug)]
pub struct Journal<H> {
    host: H,
    entries: Vec<Entry>,
}

impl<H: HostAdapter> Journal<H> {
    pub const fn new(host: H) -> Self {
        Self {
            host,
            entries: Vec::new(),
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn into_parts(self) -> (H, Vec<Entry>) {
        (self.host, self.entries)
    }
}

impl<H: HostAdapter> HostAdapter for Journal<H> {
    fn facilities(&self) -> Facilities {
        self.host.facilities()
    }

    fn perform(&mut self, operation: Operation) -> Result<Outcome, SysError> {
        let result = self.host.perform(operation.clone());
        self.entries.push((operation, result.clone()));
        result
    }
}

/// Answers operations from a journal, in order, without a host.
#[derive(Debug)]
pub struct Replay {
    facilities: Facilities,
    entries: VecDeque<Entry>,
}

impl Replay {
    pub fn new(facilities: Facilities, entries: Vec<Entry>) -> Self {
        Self {
            facilities,
            entries: entries.into(),
        }
    }

    /// Recorded operations that the replayed run has not yet asked for.
    pub fn remaining(&self) -> usize {
        self.entries.len()
    }
}

impl HostAdapter for Replay {
    fn facilities(&self) -> Facilities {
        self.facilities
    }

    fn perform(&mut self, operation: Operation) -> Result<Outcome, SysError> {
        match self.entries.front() {
            Some((expected, _)) if *expected == operation => self
                .entries
                .pop_front()
                .map_or_else(|| unreachable!(), |(_, result)| result),
            expected => Err(SysError::Divergence {
                expected: expected.map(|(operation, _)| operation.clone()),
                found: operation,
            }),
        }
    }
}

#[cfg(test)]
mod tests;

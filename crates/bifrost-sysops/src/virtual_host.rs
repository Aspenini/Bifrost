//! A deterministic in-memory host.

use crate::{
    Facilities, Facility, GuestPath, Handle, HostAdapter, Metadata, OpenMode, Operation, Outcome,
    SeekFrom, Stream, SysError,
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::{String, ToString},
    vec::Vec,
};

#[derive(Clone, Debug)]
struct OpenFile {
    path: GuestPath,
    position: u64,
    mode: OpenMode,
}

/// A host whose files, clocks, environment and randomness live in memory.
///
/// Time moves only through [`Operation::Sleep`] and [`VirtualHost::advance`], and random bytes
/// come from a seeded generator, so the same operations always produce the same outcomes.
#[derive(Clone, Debug)]
pub struct VirtualHost {
    facilities: Facilities,
    monotonic: u64,
    wall_offset: u64,
    environment: BTreeMap<String, String>,
    random: u64,
    files: BTreeMap<GuestPath, Vec<u8>>,
    open: BTreeMap<Handle, OpenFile>,
    next_handle: u32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl VirtualHost {
    /// A host providing every facility, with no files, an empty environment, both clocks at
    /// zero and randomness from `seed`.
    pub const fn new(seed: u64) -> Self {
        Self {
            facilities: Facilities::all(),
            monotonic: 0,
            wall_offset: 0,
            environment: BTreeMap::new(),
            random: seed,
            files: BTreeMap::new(),
            open: BTreeMap::new(),
            next_handle: 3,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    /// Withholds a facility, so its operations report [`SysError::Unsupported`].
    #[must_use]
    pub const fn without(mut self, facility: Facility) -> Self {
        self.facilities = self.facilities.without(facility);
        self
    }

    #[must_use]
    pub fn with_file(mut self, path: GuestPath, bytes: Vec<u8>) -> Self {
        self.files.insert(path, bytes);
        self
    }

    #[must_use]
    pub fn with_environment(mut self, name: &str, value: &str) -> Self {
        self.environment.insert(name.to_string(), value.to_string());
        self
    }

    /// Sets the wall clock, in nanoseconds since the Unix epoch.
    #[must_use]
    pub const fn with_wall_clock(mut self, nanos: u64) -> Self {
        self.wall_offset = nanos.saturating_sub(self.monotonic);
        self
    }

    /// Moves both clocks forward.
    pub const fn advance(&mut self, nanos: u64) {
        self.monotonic = self.monotonic.saturating_add(nanos);
    }

    pub fn file(&self, path: &GuestPath) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    pub fn stdout(&self) -> &[u8] {
        &self.stdout
    }

    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }

    /// SplitMix64, which is small, fast and fully determined by its seed.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn is_directory(&self, path: &GuestPath) -> bool {
        let prefix = alloc::format!("{}/", path.as_str());
        self.files
            .range(path.clone()..)
            .any(|(file, _)| file.as_str().starts_with(&prefix))
    }

    fn handle(&mut self, handle: Handle) -> Result<(&mut OpenFile, &mut Vec<u8>), SysError> {
        let file = self.open.get_mut(&handle).ok_or(SysError::InvalidHandle)?;
        let bytes = self.files.get_mut(&file.path).ok_or(SysError::NotFound)?;
        Ok((file, bytes))
    }
}

impl HostAdapter for VirtualHost {
    fn facilities(&self) -> Facilities {
        self.facilities
    }

    fn perform(&mut self, operation: Operation) -> Result<Outcome, SysError> {
        let facility = operation.facility();
        if !self.facilities.contains(facility) {
            return Err(SysError::Unsupported(facility));
        }
        match operation {
            Operation::MonotonicNanos => Ok(Outcome::Nanos(self.monotonic)),
            Operation::WallClockNanos => Ok(Outcome::Nanos(
                self.wall_offset.saturating_add(self.monotonic),
            )),
            Operation::Sleep { nanos } => {
                self.advance(nanos);
                Ok(Outcome::Done)
            }
            Operation::Environment { name } => {
                Ok(Outcome::Text(self.environment.get(&name).cloned()))
            }
            Operation::Random { len } => {
                let mut bytes = Vec::with_capacity(len);
                while bytes.len() < len {
                    let word = self.next_random().to_le_bytes();
                    let take = (len - bytes.len()).min(8);
                    bytes.extend_from_slice(&word[..take]);
                }
                Ok(Outcome::Bytes(bytes))
            }
            Operation::Console { stream, bytes } => {
                let count = bytes.len();
                match stream {
                    Stream::Stdout => self.stdout.extend(bytes),
                    Stream::Stderr => self.stderr.extend(bytes),
                }
                Ok(Outcome::Count(count))
            }
            Operation::Open { path, mode } => {
                if self.is_directory(&path) {
                    return Err(SysError::PermissionDenied);
                }
                match mode {
                    OpenMode::Read if !self.files.contains_key(&path) => {
                        return Err(SysError::NotFound);
                    }
                    OpenMode::Read => {}
                    OpenMode::Create => {
                        self.files.insert(path.clone(), Vec::new());
                    }
                    OpenMode::Append => {
                        self.files.entry(path.clone()).or_default();
                    }
                }
                let handle = Handle(self.next_handle);
                self.next_handle = self
                    .next_handle
                    .checked_add(1)
                    .ok_or_else(|| SysError::Host("out of handles".to_string()))?;
                self.open.insert(
                    handle,
                    OpenFile {
                        path,
                        position: 0,
                        mode,
                    },
                );
                Ok(Outcome::Handle(handle))
            }
            Operation::Read { handle, len } => {
                let (file, bytes) = self.handle(handle)?;
                if file.mode != OpenMode::Read {
                    return Err(SysError::PermissionDenied);
                }
                let start = usize::try_from(file.position)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let end = start.saturating_add(len).min(bytes.len());
                file.position = end as u64;
                Ok(Outcome::Bytes(bytes[start..end].to_vec()))
            }
            Operation::Write {
                handle,
                bytes: data,
            } => {
                let (file, bytes) = self.handle(handle)?;
                if file.mode == OpenMode::Read {
                    return Err(SysError::PermissionDenied);
                }
                if file.mode == OpenMode::Append {
                    file.position = bytes.len() as u64;
                }
                let start = usize::try_from(file.position)
                    .map_err(|_| SysError::Host("file too large".to_string()))?;
                let end = start + data.len();
                if bytes.len() < end {
                    bytes.resize(end, 0);
                }
                bytes[start..end].copy_from_slice(&data);
                file.position = end as u64;
                Ok(Outcome::Count(data.len()))
            }
            Operation::Seek { handle, from } => {
                let (file, bytes) = self.handle(handle)?;
                let target = match from {
                    SeekFrom::Start(offset) => Some(offset),
                    SeekFrom::End(delta) => (bytes.len() as u64).checked_add_signed(delta),
                    SeekFrom::Current(delta) => file.position.checked_add_signed(delta),
                };
                file.position = target.ok_or(SysError::InvalidHandle)?;
                Ok(Outcome::Position(file.position))
            }
            Operation::Close { handle } => self
                .open
                .remove(&handle)
                .map(|_| Outcome::Done)
                .ok_or(SysError::InvalidHandle),
            Operation::Metadata { path } => {
                if let Some(bytes) = self.files.get(&path) {
                    Ok(Outcome::Metadata(Metadata {
                        len: bytes.len() as u64,
                        directory: false,
                    }))
                } else if self.is_directory(&path) {
                    Ok(Outcome::Metadata(Metadata {
                        len: 0,
                        directory: true,
                    }))
                } else {
                    Err(SysError::NotFound)
                }
            }
            Operation::ReadDirectory { path } => {
                if !self.is_directory(&path) {
                    return Err(SysError::NotFound);
                }
                let prefix = alloc::format!("{}/", path.as_str());
                let names: BTreeSet<String> = self
                    .files
                    .keys()
                    .filter_map(|file| file.as_str().strip_prefix(&prefix))
                    .filter_map(|rest| rest.split('/').next())
                    .map(ToString::to_string)
                    .collect();
                Ok(Outcome::Names(names.into_iter().collect()))
            }
            Operation::Remove { path } => self
                .files
                .remove(&path)
                .map(|_| Outcome::Done)
                .ok_or(SysError::NotFound),
        }
    }
}

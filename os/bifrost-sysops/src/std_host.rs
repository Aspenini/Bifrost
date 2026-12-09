//! The host operating system, inside a sandbox.

use crate::{
    Facilities, Facility, GuestPath, Handle, HostAdapter, Metadata, OpenMode, Operation, Outcome,
    SeekFrom, Stream, SysError,
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::{String, ToString},
    vec,
    vec::Vec,
};
use std::{
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, Hasher, RandomState},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Performs operations on the host operating system.
///
/// Files resolve only inside the sandbox root. Paths are joined component by component,
/// Windows device names are refused, and every resolved path is checked after following
/// links, so neither `..` nor a link can reach outside the root. Environment values are
/// visible only for names allowed with [`StdHost::allow_environment`]. Random bytes come from
/// the standard library's randomly keyed hasher; they are unpredictable between runs but not
/// suitable for cryptography.
#[derive(Debug)]
pub struct StdHost {
    root: PathBuf,
    facilities: Facilities,
    start: Instant,
    environment: BTreeSet<String>,
    random: RandomState,
    counter: u64,
    open: BTreeMap<Handle, (File, OpenMode)>,
    next_handle: u32,
}

fn io_error(error: &io::Error) -> SysError {
    match error.kind() {
        io::ErrorKind::NotFound => SysError::NotFound,
        io::ErrorKind::PermissionDenied => SysError::PermissionDenied,
        _ => SysError::Host(error.to_string()),
    }
}

/// Names that Windows opens as devices in every directory.
fn reserved_on_windows(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit())
}

impl StdHost {
    /// A host whose files live under `root`, which must be an existing directory.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, SysError> {
        let root = fs::canonicalize(root).map_err(|error| io_error(&error))?;
        if !root.is_dir() {
            return Err(SysError::NotFound);
        }
        Ok(Self {
            root,
            facilities: Facilities::all(),
            start: Instant::now(),
            environment: BTreeSet::new(),
            random: RandomState::new(),
            counter: 0,
            open: BTreeMap::new(),
            next_handle: 3,
        })
    }

    /// Withholds a facility, for example [`Facility::FileWrite`] for a read-only sandbox.
    #[must_use]
    pub fn without(mut self, facility: Facility) -> Self {
        self.facilities = self.facilities.without(facility);
        self
    }

    /// Lets guests read the host environment variable `name`.
    #[must_use]
    pub fn allow_environment(mut self, name: &str) -> Self {
        self.environment.insert(name.to_string());
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, path: &GuestPath, must_exist: bool) -> Result<PathBuf, SysError> {
        let mut host = self.root.clone();
        for component in path.components() {
            if reserved_on_windows(component) {
                return Err(SysError::InvalidPath);
            }
            host.push(component);
        }
        // Check the deepest existing ancestor after following links.
        let mut existing = host.as_path();
        loop {
            match fs::canonicalize(existing) {
                Ok(real) if real.starts_with(&self.root) => break,
                Ok(_) => return Err(SysError::PermissionDenied),
                Err(_) if must_exist => return Err(SysError::NotFound),
                Err(_) => existing = existing.parent().ok_or(SysError::InvalidPath)?,
            }
        }
        Ok(host)
    }

    fn file(&mut self, handle: Handle) -> Result<&mut (File, OpenMode), SysError> {
        self.open.get_mut(&handle).ok_or(SysError::InvalidHandle)
    }
}

impl HostAdapter for StdHost {
    fn facilities(&self) -> Facilities {
        self.facilities
    }

    fn perform(&mut self, operation: Operation) -> Result<Outcome, SysError> {
        let facility = operation.facility();
        if !self.facilities.contains(facility) {
            return Err(SysError::Unsupported(facility));
        }
        match operation {
            Operation::MonotonicNanos => Ok(Outcome::Nanos(
                u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX),
            )),
            Operation::WallClockNanos => {
                let since = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|error| SysError::Host(error.to_string()))?;
                Ok(Outcome::Nanos(
                    u64::try_from(since.as_nanos()).unwrap_or(u64::MAX),
                ))
            }
            Operation::Sleep { nanos } => {
                std::thread::sleep(std::time::Duration::from_nanos(nanos));
                Ok(Outcome::Done)
            }
            Operation::Environment { name } => {
                if !self.environment.contains(&name) {
                    return Ok(Outcome::Text(None));
                }
                Ok(Outcome::Text(std::env::var(&name).ok()))
            }
            Operation::Random { len } => {
                let mut bytes = Vec::with_capacity(len);
                while bytes.len() < len {
                    let mut hasher = self.random.build_hasher();
                    hasher.write_u64(self.counter);
                    self.counter = self.counter.wrapping_add(1);
                    let word = hasher.finish().to_le_bytes();
                    let take = (len - bytes.len()).min(8);
                    bytes.extend_from_slice(&word[..take]);
                }
                Ok(Outcome::Bytes(bytes))
            }
            Operation::Console { stream, bytes } => {
                let result = match stream {
                    Stream::Stdout => io::stdout().write_all(&bytes),
                    Stream::Stderr => io::stderr().write_all(&bytes),
                };
                result.map_err(|error| io_error(&error))?;
                Ok(Outcome::Count(bytes.len()))
            }
            Operation::Open { path, mode } => {
                let host = self.resolve(&path, mode == OpenMode::Read)?;
                if host.is_dir() {
                    return Err(SysError::PermissionDenied);
                }
                let mut options = OpenOptions::new();
                match mode {
                    OpenMode::Read => options.read(true),
                    OpenMode::Create => options.write(true).create(true).truncate(true),
                    OpenMode::Append => options.append(true).create(true),
                };
                let file = options.open(&host).map_err(|error| io_error(&error))?;
                let handle = Handle(self.next_handle);
                self.next_handle = self
                    .next_handle
                    .checked_add(1)
                    .ok_or_else(|| SysError::Host("out of handles".to_string()))?;
                self.open.insert(handle, (file, mode));
                Ok(Outcome::Handle(handle))
            }
            Operation::Read { handle, len } => {
                let (file, mode) = self.file(handle)?;
                if *mode != OpenMode::Read {
                    return Err(SysError::PermissionDenied);
                }
                let mut bytes = vec![0; len];
                let mut filled = 0;
                while filled < len {
                    match file.read(&mut bytes[filled..]) {
                        Ok(0) => break,
                        Ok(count) => filled += count,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(io_error(&error)),
                    }
                }
                bytes.truncate(filled);
                Ok(Outcome::Bytes(bytes))
            }
            Operation::Write { handle, bytes } => {
                let (file, mode) = self.file(handle)?;
                if *mode == OpenMode::Read {
                    return Err(SysError::PermissionDenied);
                }
                file.write_all(&bytes).map_err(|error| io_error(&error))?;
                Ok(Outcome::Count(bytes.len()))
            }
            Operation::Seek { handle, from } => {
                let (file, _) = self.file(handle)?;
                let from = match from {
                    SeekFrom::Start(offset) => io::SeekFrom::Start(offset),
                    SeekFrom::End(delta) => io::SeekFrom::End(delta),
                    SeekFrom::Current(delta) => io::SeekFrom::Current(delta),
                };
                let position = file.seek(from).map_err(|error| io_error(&error))?;
                Ok(Outcome::Position(position))
            }
            Operation::Close { handle } => {
                let (mut file, _) = self.open.remove(&handle).ok_or(SysError::InvalidHandle)?;
                file.flush().map_err(|error| io_error(&error))?;
                Ok(Outcome::Done)
            }
            Operation::Metadata { path } => {
                let host = self.resolve(&path, true)?;
                let metadata = fs::metadata(host).map_err(|error| io_error(&error))?;
                Ok(Outcome::Metadata(Metadata {
                    len: if metadata.is_dir() { 0 } else { metadata.len() },
                    directory: metadata.is_dir(),
                }))
            }
            Operation::ReadDirectory { path } => {
                let host = self.resolve(&path, true)?;
                let mut names = Vec::new();
                for entry in fs::read_dir(host).map_err(|error| io_error(&error))? {
                    let entry = entry.map_err(|error| io_error(&error))?;
                    // Names that are not valid guest path components are not visible.
                    if let Some(name) = entry.file_name().to_str()
                        && GuestPath::new(&alloc::format!("/{name}")).is_ok()
                    {
                        names.push(name.to_string());
                    }
                }
                names.sort();
                Ok(Outcome::Names(names))
            }
            Operation::Remove { path } => {
                let host = self.resolve(&path, true)?;
                if host.is_dir() {
                    return Err(SysError::PermissionDenied);
                }
                fs::remove_file(host).map_err(|error| io_error(&error))?;
                Ok(Outcome::Done)
            }
        }
    }
}

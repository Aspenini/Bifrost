use std::io;

/// Access granted to a guest file descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileAccess {
    Read,
    Write,
    ReadWrite,
}

impl FileAccess {
    pub const fn readable(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }

    pub const fn writable(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }
}

/// File access and creation requested by the guest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenOptions {
    pub access: FileAccess,
    pub create: bool,
    pub exclusive: bool,
    pub truncate: bool,
    pub append: bool,
    /// Guest permission bits for a newly created file.
    pub mode: u32,
}

/// Opens files in an embedder-owned guest namespace.
///
/// Paths are guest bytes. The provider resolves them within its namespace using the
/// session's working directory and mount policy. Dropping an open file releases its handle.
pub trait FileProvider {
    fn open_file(&self, path: &[u8], options: OpenOptions) -> io::Result<Box<dyn OpenFile + '_>>;
}

/// An opened file. The caller owns each descriptor's current position.
pub trait OpenFile {
    fn length(&self) -> io::Result<u64>;

    /// Reads at an explicit offset and returns how many bytes were copied into `output`.
    fn read_at(&self, offset: u64, output: &mut [u8]) -> io::Result<usize>;

    fn write_at(&mut self, _offset: u64, _bytes: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::PermissionDenied.into())
    }

    /// Appends bytes and returns the starting offset and byte count of the write.
    /// The provider places the write at the end as part of the append operation.
    fn append(&mut self, _bytes: &[u8]) -> io::Result<(u64, usize)> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

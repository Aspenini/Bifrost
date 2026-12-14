use std::{
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

pub use bifrost_vfs::OpenOptions;

/// A file from the worker's guest namespace. Each handle owns its seek position.
pub trait HostFile: Read + Write + Seek + Send {
    fn position(&self) -> u64;
}

/// Services supplied by the worker's embedding process.
pub trait Host: Send + Sync {
    fn open_file(&self, path: &str, options: OpenOptions) -> io::Result<Box<dyn HostFile>>;
    fn read_library(&self, path: &str, limit: u64) -> io::Result<Vec<u8>>;
    fn remove_file(&self, path: &str) -> io::Result<()>;
    fn rename_file(&self, from: &str, to: &str) -> io::Result<()>;
    fn linux_errno(&self, error: &io::Error) -> i32;
    fn capture_path(&self, state: &Path, name: &str) -> io::Result<PathBuf>;
}

/// Worker configuration as supplied by the embedder.
pub struct NativeOptions {
    pub guest_root: String,
    pub library_paths: Vec<String>,
    pub trace_imports: bool,
    pub software_gl: bool,
    pub vsync: bool,
    pub audio: bool,
    pub capture_probe_frames: bool,
    pub capture_periodic_frames: bool,
}

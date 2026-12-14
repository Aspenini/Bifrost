//! Guest file provider contract and an in-memory provider for explicit read-only mounts.
mod provider;

pub use provider::{FileAccess, FileProvider, OpenFile, OpenOptions};
use std::{collections::BTreeMap, io, sync::Arc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathError {
    Invalid,
    Duplicate,
}
impl std::fmt::Display for PathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "guest mount path: {self:?}")
    }
}
impl std::error::Error for PathError {}

#[derive(Default)]
pub struct Vfs {
    files: BTreeMap<Vec<u8>, Arc<[u8]>>,
}

impl Vfs {
    pub fn mount(&mut self, path: &[u8], bytes: Vec<u8>) -> Result<(), PathError> {
        let path = normalize(path)?;
        match self.files.entry(path) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(bytes.into());
                Ok(())
            }
            std::collections::btree_map::Entry::Occupied(_) => Err(PathError::Duplicate),
        }
    }

    pub fn open(&self, path: &[u8]) -> Result<Option<Arc<[u8]>>, PathError> {
        Ok(self.files.get(&normalize(path)?).cloned())
    }
}

impl FileProvider for Vfs {
    fn open_file(&self, path: &[u8], options: OpenOptions) -> io::Result<Box<dyn OpenFile + '_>> {
        if options.access != FileAccess::Read
            || options.create
            || options.exclusive
            || options.truncate
            || options.append
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let data = self
            .open(path)
            .map_err(|_| io::ErrorKind::PermissionDenied)?
            .ok_or(io::ErrorKind::NotFound)?;
        Ok(Box::new(MountedFile(data)))
    }
}

struct MountedFile(Arc<[u8]>);

impl OpenFile for MountedFile {
    fn length(&self) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let data = &self.0[start..];
        let count = data.len().min(output.len());
        output[..count].copy_from_slice(&data[..count]);
        Ok(count)
    }
}

fn normalize(path: &[u8]) -> Result<Vec<u8>, PathError> {
    if !path.starts_with(b"/") || path.len() > 4096 || path.contains(&0) || path.ends_with(b"/") {
        return Err(PathError::Invalid);
    }
    let mut out = Vec::new();
    for component in path.split(|&byte| byte == b'/') {
        match component {
            b"" | b"." => continue,
            b".." => return Err(PathError::Invalid),
            _ => {}
        }
        out.push(b'/');
        out.extend(component);
    }
    if out.is_empty() {
        Err(PathError::Invalid)
    } else {
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_guest_paths_resolve() {
        let mut fs = Vfs::default();
        fs.mount(b"/fixtures/hello", vec![42]).unwrap();
        assert_eq!(&*fs.open(b"/fixtures//./hello").unwrap().unwrap(), [42]);
        assert!(matches!(
            fs.open(b"/fixtures/../secret"),
            Err(PathError::Invalid)
        ));
        assert!(fs.open(b"/fixtures/missing").unwrap().is_none());
        assert_eq!(
            fs.mount(b"/fixtures/./hello", vec![43]),
            Err(PathError::Duplicate)
        );
    }
}

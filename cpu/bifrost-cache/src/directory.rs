//! A store of one file per entry.

use crate::{CacheError, CacheKey, CacheStats, CacheStore, fnv1a};
use alloc::{format, string::ToString, vec::Vec};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"BFCACHE1";

/// Stores each entry as `<root>/<namespace>/<digest>.bin`.
///
/// A file holds a magic number, the full key material, the value and a hash of both, so
/// a lookup rejects files that were truncated, edited or written for a colliding key.
/// Corrupt files are deleted. Writes go to a temporary file that is renamed into place, so
/// a reader never sees a partly written entry.
#[derive(Debug)]
pub struct DirectoryStore {
    root: PathBuf,
    stats: CacheStats,
}

fn io_error(error: &io::Error) -> CacheError {
    CacheError::Io(error.to_string())
}

impl DirectoryStore {
    /// Opens a store under `root`, creating the directory if needed.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, CacheError> {
        fs::create_dir_all(root.as_ref()).map_err(|error| io_error(&error))?;
        Ok(Self {
            root: root.as_ref().to_path_buf(),
            stats: CacheStats::default(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, key: &CacheKey) -> PathBuf {
        self.root
            .join(key.namespace())
            .join(format!("{:016x}.bin", key.digest()))
    }

    fn encode(material: &[u8], value: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + material.len() + value.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(material.len() as u64).to_le_bytes());
        out.extend_from_slice(material);
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value);
        let check = fnv1a(&out);
        out.extend_from_slice(&check.to_le_bytes());
        out
    }

    /// The material and value of a well-formed file.
    fn decode(file: &[u8]) -> Option<(&[u8], &[u8])> {
        let body_len = file.len().checked_sub(8)?;
        let (body, check) = file.split_at(body_len);
        if fnv1a(body).to_le_bytes() != check || !body.starts_with(MAGIC) {
            return None;
        }
        let rest = &body[MAGIC.len()..];
        let take = |bytes: &[u8]| -> Option<(usize, usize)> {
            let len = usize::try_from(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?)).ok()?;
            Some((8, len))
        };
        let (skip, material_len) = take(rest)?;
        let material = rest.get(skip..skip.checked_add(material_len)?)?;
        let rest = &rest[skip + material_len..];
        let (skip, value_len) = take(rest)?;
        let value = rest.get(skip..skip.checked_add(value_len)?)?;
        (skip + value_len == rest.len()).then_some((material, value))
    }
}

impl CacheStore for DirectoryStore {
    fn get(&mut self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError> {
        let path = self.path(key);
        let file = match fs::read(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.stats.misses += 1;
                return Ok(None);
            }
            Err(error) => return Err(io_error(&error)),
        };
        match Self::decode(&file) {
            Some((material, value)) if material == key.material() => {
                self.stats.hits += 1;
                Ok(Some(value.to_vec()))
            }
            Some(_) => {
                self.stats.collisions += 1;
                self.stats.misses += 1;
                Ok(None)
            }
            None => {
                self.stats.corrupt += 1;
                self.stats.misses += 1;
                let _ = fs::remove_file(&path);
                Ok(None)
            }
        }
    }

    fn put(&mut self, key: &CacheKey, value: &[u8]) -> Result<(), CacheError> {
        let path = self.path(key);
        let directory = path.parent().unwrap_or(&self.root);
        fs::create_dir_all(directory).map_err(|error| io_error(&error))?;
        let temporary = path.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&temporary, Self::encode(&key.material(), value))
            .map_err(|error| io_error(&error))?;
        fs::rename(&temporary, &path).map_err(|error| {
            let _ = fs::remove_file(&temporary);
            io_error(&error)
        })
    }

    fn remove(&mut self, key: &CacheKey) -> Result<bool, CacheError> {
        let path = self.path(key);
        // Only an entry for this exact key counts, not a colliding one.
        let matches = fs::read(&path)
            .ok()
            .and_then(|file| Self::decode(&file).map(|(material, _)| material == key.material()))
            .unwrap_or(false);
        if matches {
            fs::remove_file(&path).map_err(|error| io_error(&error))?;
        }
        Ok(matches)
    }

    fn clear_namespace(&mut self, namespace: &str) -> Result<usize, CacheError> {
        // Validates the namespace the same way keys do.
        CacheKey::new(namespace, 0)?;
        let directory = self.root.join(namespace);
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(io_error(&error)),
        };
        let mut removed = 0;
        for entry in entries {
            let path = entry.map_err(|error| io_error(&error))?.path();
            if path.extension().is_some_and(|extension| extension == "bin") {
                fs::remove_file(&path).map_err(|error| io_error(&error))?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn stats(&self) -> CacheStats {
        self.stats
    }
}

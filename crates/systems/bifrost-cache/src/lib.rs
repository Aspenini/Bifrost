//! Caches for derived artifacts such as translated blocks, compiled shaders and decoded media.
//!
//! A [`CacheKey`] records everything that determines an artifact: a namespace, the format
//! version of the producer, and named parts such as a guest code hash, a CPU fingerprint from
//! `bifrost-arch`, or a backend version. Stores index entries by the key's 64-bit
//! [`CacheKey::digest`] but keep the full key material and compare it on every lookup, so a
//! digest collision is a miss, never a wrong artifact. Changing any part, including the
//! format version, invalidates old entries without deleting them; [`CacheStore::clear_namespace`]
//! deletes them explicitly.
#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

use alloc::{
    collections::{BTreeMap, VecDeque},
    string::String,
    vec::Vec,
};
use core::fmt;

#[cfg(feature = "std")]
mod directory;

#[cfg(feature = "std")]
pub use directory::DirectoryStore;

/// Everything that determines a cached artifact.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct CacheKey {
    namespace: String,
    format: u32,
    parts: Vec<(String, Vec<u8>)>,
}

impl CacheKey {
    /// `namespace` groups related entries and must be a non-empty name of ASCII letters,
    /// digits, `.`, `_` and `-`, since directory stores use it as a directory name. `format`
    /// is the version of the artifact's encoding.
    pub fn new(namespace: &str, format: u32) -> Result<Self, CacheError> {
        let valid = !namespace.is_empty()
            && namespace.len() <= 64
            && namespace != "."
            && namespace != ".."
            && namespace
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if !valid {
            return Err(CacheError::Namespace(namespace.into()));
        }
        Ok(Self {
            namespace: namespace.into(),
            format,
            parts: Vec::new(),
        })
    }

    /// Adds a named part. Parts are ordered as added, and the order is part of the key.
    #[must_use]
    pub fn part(mut self, name: &str, bytes: &[u8]) -> Self {
        self.parts.push((name.into(), bytes.to_vec()));
        self
    }

    #[must_use]
    pub fn part_u64(self, name: &str, value: u64) -> Self {
        self.part(name, &value.to_le_bytes())
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub const fn format(&self) -> u32 {
        self.format
    }

    /// The unambiguous encoding that stores compare: every field is length-prefixed.
    pub fn material(&self) -> Vec<u8> {
        let mut out = Vec::from(&b"bifrost-cache-key 1\0"[..]);
        let mut field = |bytes: &[u8]| {
            out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            out.extend_from_slice(bytes);
        };
        field(self.namespace.as_bytes());
        field(&self.format.to_le_bytes());
        for (name, bytes) in &self.parts {
            field(name.as_bytes());
            field(bytes);
        }
        out
    }

    /// The 64-bit FNV-1a hash of [`CacheKey::material`], stable across hosts and runs.
    pub fn digest(&self) -> u64 {
        fnv1a(&self.material())
    }
}

/// 64-bit FNV-1a.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CacheError {
    Namespace(String),
    /// The entry is larger than the store accepts.
    TooLarge {
        len: usize,
        limit: usize,
    },
    Io(String),
}

impl fmt::Display for CacheError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Namespace(name) => write!(formatter, "`{name}` is not a valid cache namespace"),
            Self::TooLarge { len, limit } => {
                write!(
                    formatter,
                    "entry of {len} bytes exceeds the {limit}-byte limit"
                )
            }
            Self::Io(message) => write!(formatter, "cache I/O failed: {message}"),
        }
    }
}

impl core::error::Error for CacheError {}

/// Lookups and their outcomes since a store was created.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    /// Entries found under the right digest but with different key material.
    pub collisions: u64,
    /// Entries discarded because they failed their integrity check.
    pub corrupt: u64,
}

/// A key-value store for cached artifacts.
pub trait CacheStore {
    fn get(&mut self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError>;
    fn put(&mut self, key: &CacheKey, value: &[u8]) -> Result<(), CacheError>;
    /// Removes an entry and reports whether it existed.
    fn remove(&mut self, key: &CacheKey) -> Result<bool, CacheError>;
    /// Removes every entry in a namespace and returns how many there were.
    fn clear_namespace(&mut self, namespace: &str) -> Result<usize, CacheError>;
    fn stats(&self) -> CacheStats;

    /// Returns the cached artifact or computes, stores and returns it.
    fn get_or_insert_with<E: From<CacheError>>(
        &mut self,
        key: &CacheKey,
        compute: impl FnOnce() -> Result<Vec<u8>, E>,
    ) -> Result<Vec<u8>, E>
    where
        Self: Sized,
    {
        if let Some(value) = self.get(key)? {
            return Ok(value);
        }
        let value = compute()?;
        self.put(key, &value)?;
        Ok(value)
    }
}

/// An in-memory store with an optional byte budget. When an insertion would exceed the
/// budget, the oldest entries are evicted first.
#[derive(Clone, Debug, Default)]
pub struct MemoryStore {
    entries: BTreeMap<Vec<u8>, (String, Vec<u8>)>,
    order: VecDeque<Vec<u8>>,
    bytes: usize,
    budget: Option<usize>,
    stats: CacheStats,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_budget(bytes: usize) -> Self {
        Self {
            budget: Some(bytes),
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The bytes held by stored values.
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    fn take(&mut self, material: &[u8]) -> bool {
        match self.entries.remove(material) {
            Some((_, value)) => {
                self.bytes -= value.len();
                self.order.retain(|entry| entry != material);
                true
            }
            None => false,
        }
    }
}

impl CacheStore for MemoryStore {
    fn get(&mut self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError> {
        let found = self
            .entries
            .get(&key.material())
            .map(|(_, value)| value.clone());
        if found.is_some() {
            self.stats.hits += 1;
        } else {
            self.stats.misses += 1;
        }
        Ok(found)
    }

    fn put(&mut self, key: &CacheKey, value: &[u8]) -> Result<(), CacheError> {
        if let Some(limit) = self.budget
            && value.len() > limit
        {
            return Err(CacheError::TooLarge {
                len: value.len(),
                limit,
            });
        }
        let material = key.material();
        self.take(&material);
        if let Some(limit) = self.budget {
            while self.bytes + value.len() > limit {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if let Some((_, evicted)) = self.entries.remove(&oldest) {
                    self.bytes -= evicted.len();
                }
            }
        }
        self.bytes += value.len();
        self.order.push_back(material.clone());
        self.entries
            .insert(material, (key.namespace.clone(), value.to_vec()));
        Ok(())
    }

    fn remove(&mut self, key: &CacheKey) -> Result<bool, CacheError> {
        Ok(self.take(&key.material()))
    }

    fn clear_namespace(&mut self, namespace: &str) -> Result<usize, CacheError> {
        let doomed: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, (entry_namespace, _))| entry_namespace == namespace)
            .map(|(material, _)| material.clone())
            .collect();
        for material in &doomed {
            self.take(material);
        }
        Ok(doomed.len())
    }

    fn stats(&self) -> CacheStats {
        self.stats
    }
}

#[cfg(test)]
mod tests;

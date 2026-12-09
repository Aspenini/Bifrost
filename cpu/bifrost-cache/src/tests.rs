use super::*;
use alloc::vec;

fn key(format: u32, code: &[u8]) -> CacheKey {
    CacheKey::new("blocks", format)
        .unwrap()
        .part("code", code)
        .part_u64("cpu", 0x1234)
}

#[test]
fn keys_are_unambiguous_and_stable() {
    // Moving bytes between adjacent parts changes the key.
    let a = CacheKey::new("n", 1)
        .unwrap()
        .part("x", b"ab")
        .part("y", b"c");
    let b = CacheKey::new("n", 1)
        .unwrap()
        .part("x", b"a")
        .part("y", b"bc");
    assert_ne!(a.material(), b.material());
    assert_ne!(key(1, b"code").digest(), key(2, b"code").digest());
    assert_eq!(key(1, b"code").digest(), key(1, b"code").digest());
    // Pinned so that a change to the encoding is deliberate.
    assert_eq!(
        CacheKey::new("n", 1).unwrap().digest(),
        fnv1a(&CacheKey::new("n", 1).unwrap().material())
    );
    assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    for bad in ["", ".", "..", "a/b", "a\\b", "émoji"] {
        assert!(CacheKey::new(bad, 0).is_err(), "{bad}");
    }
}

#[test]
fn memory_stores_hit_miss_invalidate_and_evict() {
    let mut store = MemoryStore::with_budget(8);
    assert_eq!(store.get(&key(1, b"a")), Ok(None));
    store.put(&key(1, b"a"), &[1, 2, 3, 4]).unwrap();
    assert_eq!(store.get(&key(1, b"a")), Ok(Some(vec![1, 2, 3, 4])));
    // A new format version misses without touching the old entry.
    assert_eq!(store.get(&key(2, b"a")), Ok(None));
    store.put(&key(1, b"b"), &[5; 4]).unwrap();
    store.put(&key(1, b"c"), &[6; 4]).unwrap();
    // The oldest entry made room.
    assert_eq!(store.get(&key(1, b"a")), Ok(None));
    assert_eq!(store.bytes(), 8);
    assert_eq!(
        store.put(&key(1, b"d"), &[0; 9]),
        Err(CacheError::TooLarge { len: 9, limit: 8 })
    );
    assert_eq!(store.remove(&key(1, b"b")), Ok(true));
    assert_eq!(store.remove(&key(1, b"b")), Ok(false));
    let other = CacheKey::new("shaders", 1).unwrap();
    store.put(&other, &[1]).unwrap();
    assert_eq!(store.clear_namespace("blocks"), Ok(1));
    assert_eq!(store.len(), 1);
    let stats = store.stats();
    assert_eq!((stats.hits, stats.misses), (1, 3));
}

#[test]
fn computed_values_are_cached() {
    let mut store = MemoryStore::new();
    let mut calls = 0;
    for _ in 0..3 {
        let value = store
            .get_or_insert_with(&key(1, b"x"), || {
                calls += 1;
                Ok::<_, CacheError>(vec![9])
            })
            .unwrap();
        assert_eq!(value, [9]);
    }
    assert_eq!(calls, 1);
}

#[cfg(feature = "std")]
mod directory {
    use super::*;
    use std::{fs, path::PathBuf};

    struct Root(PathBuf);

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn root(name: &str) -> Root {
        let path = std::env::temp_dir().join(alloc::format!(
            "bifrost-cache-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        Root(path)
    }

    #[test]
    fn entries_persist_across_store_instances() {
        let root = root("persist");
        let mut store = DirectoryStore::open(&root.0).unwrap();
        store.put(&key(1, b"a"), b"artifact").unwrap();
        let mut reopened = DirectoryStore::open(&root.0).unwrap();
        assert_eq!(reopened.get(&key(1, b"a")), Ok(Some(b"artifact".to_vec())));
        assert_eq!(reopened.get(&key(2, b"a")), Ok(None));
        assert_eq!(reopened.clear_namespace("blocks"), Ok(1));
        assert_eq!(reopened.get(&key(1, b"a")), Ok(None));
        assert_eq!(reopened.clear_namespace("missing"), Ok(0));
        assert!(reopened.clear_namespace("../escape").is_err());
    }

    #[test]
    fn corrupt_and_colliding_files_are_misses() {
        let root = root("corrupt");
        let mut store = DirectoryStore::open(&root.0).unwrap();
        let entry = key(1, b"a");
        store.put(&entry, b"artifact").unwrap();
        let path = root
            .0
            .join("blocks")
            .join(alloc::format!("{:016x}.bin", entry.digest()));
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 9;
        bytes[last] ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert_eq!(store.get(&entry), Ok(None));
        assert!(!path.exists(), "corrupt entries are deleted");
        assert_eq!(store.stats().corrupt, 1);

        // A valid file for another key under this digest is a collision, not a hit.
        let other = key(1, b"b");
        store.put(&other, b"other").unwrap();
        let other_path = root
            .0
            .join("blocks")
            .join(alloc::format!("{:016x}.bin", other.digest()));
        fs::rename(&other_path, &path).unwrap();
        assert_eq!(store.get(&entry), Ok(None));
        assert_eq!(store.stats().collisions, 1);
        assert_eq!(store.remove(&entry), Ok(false));
        assert!(path.exists());
        fs::write(&path, b"short").unwrap();
        assert_eq!(store.get(&entry), Ok(None));
    }
}

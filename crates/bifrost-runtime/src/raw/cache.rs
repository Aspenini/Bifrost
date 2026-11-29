//! A bounded LRU cache of translated blocks keyed by guest PC and instruction limit.

use bifrost_core::{CodePage, GuestAddress, GuestMemoryRead};
use bifrost_ir::{CodeSpan, MAX_BLOCK_INSTRUCTIONS};
use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
};

const NONE: usize = usize::MAX;

/// Reuse counters for one executor's translation cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub resident: usize,
}

/// A translation is stored under its entry PC, the instruction limit it was lifted with,
/// and the generation of the code page at its entry. A block that ended before its limit is
/// complete and is stored under the default limit.
///
/// Keying by generation lets translations of different code at the same address coexist, as
/// when a machine switches banks under running code and later switches back; translations
/// of code that will not return age out of the cache instead of being looked up again.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Key {
    pc: GuestAddress,
    limit: u32,
    generation: u64,
}

/// A multiplicative hash for the integer fields of [`Key`]. Every block entry looks a key up,
/// and a cryptographic hash would cost more than the lookup it guards. Guest code can choose
/// colliding PCs, which only slows its own lookups.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct Slot<T> {
    key: Key,
    pages: Box<[CodePage]>,
    instructions: u32,
    value: T,
    newer: usize,
    older: usize,
}

pub(crate) struct BlockCache<T> {
    slots: Vec<Slot<T>>,
    index: HashMap<Key, usize, BuildHasherDefault<KeyHasher>>,
    free: Vec<usize>,
    newest: usize,
    oldest: usize,
    capacity: usize,
    hits: u64,
    misses: u64,
}

/// The pages a span was fetched from, or `None` if the memory does not track every page.
pub(crate) fn code_pages(memory: &dyn GuestMemoryRead, span: CodeSpan) -> Option<Box<[CodePage]>> {
    let end = span.start.0.checked_add(u64::from(span.len))?;
    let mut pages = Vec::new();
    let mut address = span.start.0;
    while address < end {
        let page = memory.code_page(GuestAddress(address))?;
        let next = page.start.0.checked_add(page.len)?;
        if page.len == 0 || page.start.0 > address || next <= address {
            return None;
        }
        pages.push(page);
        address = next;
    }
    Some(pages.into_boxed_slice())
}

fn current(memory: &dyn GuestMemoryRead, pages: &[CodePage], entry: CodePage) -> bool {
    // The entry page was just read; most blocks lie within it.
    pages.iter().all(|page| {
        if page.start == entry.start {
            *page == entry
        } else {
            memory.code_page(page.start) == Some(*page)
        }
    })
}

impl<T> BlockCache<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            slots: Vec::new(),
            index: HashMap::default(),
            free: Vec::new(),
            newest: NONE,
            oldest: NONE,
            capacity,
            hits: 0,
            misses: 0,
        }
    }

    pub(crate) fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits,
            misses: self.misses,
            resident: self.index.len(),
        }
    }

    #[cfg(feature = "jit-cranelift")]
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.index.clear();
        self.free.clear();
        self.newest = NONE;
        self.oldest = NONE;
    }

    pub(crate) fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        while self.index.len() > capacity {
            self.remove(self.oldest);
        }
    }

    pub(crate) fn value(&self, slot: usize) -> &T {
        &self.slots[slot].value
    }

    /// The instruction count of a translation that ended before its lift limit.
    #[cfg(feature = "interp")]
    pub(crate) fn complete_length(&self, slot: usize) -> Option<u32> {
        let entry = &self.slots[slot];
        (entry.key.limit == MAX_BLOCK_INSTRUCTIONS).then_some(entry.instructions)
    }

    /// Finds a current translation at `pc` that runs at most `limit` instructions, or any
    /// complete translation when `whole` is set. Stale translations are discarded.
    pub(crate) fn find(
        &mut self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        limit: u32,
        whole: bool,
    ) -> Option<usize> {
        let limit = limit.clamp(1, MAX_BLOCK_INSTRUCTIONS);
        let Some(entry) = memory.code_page(pc) else {
            self.misses = self.misses.saturating_add(1);
            return None;
        };
        let generation = entry.generation;
        let complete = Key {
            pc,
            limit: MAX_BLOCK_INSTRUCTIONS,
            generation,
        };
        let limited = Key {
            pc,
            limit,
            generation,
        };
        let found = [complete, limited].into_iter().find_map(|key| {
            let slot = *self.index.get(&key)?;
            if !current(memory, &self.slots[slot].pages, entry) {
                self.remove(slot);
                return None;
            }
            (whole || self.slots[slot].instructions <= limit).then_some(slot)
        });
        match found {
            Some(slot) => {
                self.hits = self.hits.saturating_add(1);
                self.touch(slot);
                Some(slot)
            }
            None => {
                self.misses = self.misses.saturating_add(1);
                None
            }
        }
    }

    /// Stores a translation lifted with `limit` that covers `instructions` guest instructions.
    /// Returns `Err(value)` when caching is disabled or the memory does not track the span.
    pub(crate) fn insert(
        &mut self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        limit: u32,
        span: CodeSpan,
        instructions: u32,
        value: T,
    ) -> Result<usize, T> {
        let limit = limit.clamp(1, MAX_BLOCK_INSTRUCTIONS);
        let Some(pages) = code_pages(memory, span).filter(|_| self.capacity != 0) else {
            return Err(value);
        };
        let key = Key {
            pc,
            limit: if instructions < limit {
                MAX_BLOCK_INSTRUCTIONS
            } else {
                limit
            },
            generation: pages.first().map_or(0, |page| page.generation),
        };
        if let Some(&slot) = self.index.get(&key) {
            self.remove(slot);
        }
        while self.index.len() >= self.capacity {
            self.remove(self.oldest);
        }
        let entry = Slot {
            key,
            pages,
            instructions,
            value,
            newer: NONE,
            older: NONE,
        };
        let slot = match self.free.pop() {
            Some(slot) => {
                self.slots[slot] = entry;
                slot
            }
            None => {
                self.slots.push(entry);
                self.slots.len() - 1
            }
        };
        self.index.insert(key, slot);
        self.link_newest(slot);
        Ok(slot)
    }

    fn touch(&mut self, slot: usize) {
        if self.newest != slot {
            self.unlink(slot);
            self.link_newest(slot);
        }
    }

    fn remove(&mut self, slot: usize) {
        if slot == NONE {
            return;
        }
        self.unlink(slot);
        self.index.remove(&self.slots[slot].key);
        self.slots[slot].pages = Box::default();
        self.free.push(slot);
    }

    fn link_newest(&mut self, slot: usize) {
        self.slots[slot].older = self.newest;
        self.slots[slot].newer = NONE;
        if self.newest != NONE {
            self.slots[self.newest].newer = slot;
        }
        self.newest = slot;
        if self.oldest == NONE {
            self.oldest = slot;
        }
    }

    fn unlink(&mut self, slot: usize) {
        let Slot { newer, older, .. } = self.slots[slot];
        match newer {
            NONE => self.newest = older,
            newer => self.slots[newer].older = older,
        }
        match older {
            NONE => self.oldest = newer,
            older => self.slots[older].newer = newer,
        }
        self.slots[slot].newer = NONE;
        self.slots[slot].older = NONE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_core::MemoryError;
    use std::cell::Cell;

    struct Pages {
        generation: Cell<u64>,
    }

    impl GuestMemoryRead for Pages {
        fn read(&self, _: GuestAddress, _: &mut [u8]) -> Result<(), MemoryError> {
            Ok(())
        }
        fn fetch(&self, _: GuestAddress, _: &mut [u8]) -> Result<(), MemoryError> {
            Ok(())
        }
        fn code_page(&self, address: GuestAddress) -> Option<CodePage> {
            let start = address.0 & !0xfff;
            let generation = if start == 0x1000 {
                self.generation.get()
            } else {
                0
            };
            Some(CodePage {
                start: GuestAddress(start),
                len: 0x1000,
                generation,
                writable: false,
            })
        }
    }

    fn span(start: u64, len: u32) -> CodeSpan {
        CodeSpan {
            start: GuestAddress(start),
            len,
        }
    }

    #[test]
    fn evicts_the_least_recently_used_block_and_reuses_its_slot() {
        let memory = Pages {
            generation: Cell::new(0),
        };
        let mut cache = BlockCache::new(2);
        for pc in [0x2000, 0x2010] {
            cache
                .insert(&memory, GuestAddress(pc), 32, span(pc, 4), 1, pc)
                .unwrap();
        }
        assert!(
            cache
                .find(&memory, GuestAddress(0x2000), 32, false)
                .is_some()
        );
        cache
            .insert(
                &memory,
                GuestAddress(0x2020),
                32,
                span(0x2020, 4),
                1,
                0x2020,
            )
            .unwrap();
        assert!(
            cache
                .find(&memory, GuestAddress(0x2010), 32, false)
                .is_none()
        );
        let kept = cache
            .find(&memory, GuestAddress(0x2000), 32, false)
            .unwrap();
        assert_eq!(*cache.value(kept), 0x2000);
        assert_eq!(cache.slots.len(), 2);
        assert_eq!(cache.stats().resident, 2);
    }

    #[test]
    fn discards_blocks_on_any_changed_page_and_respects_instruction_limits() {
        let memory = Pages {
            generation: Cell::new(0),
        };
        let mut cache = BlockCache::new(8);
        // The block spans 0x0ffc..0x1004, crossing into the tracked page.
        let pc = GuestAddress(0x0ffc);
        cache
            .insert(&memory, pc, 32, span(0x0ffc, 8), 2, ())
            .unwrap();
        assert!(cache.find(&memory, pc, 32, false).is_some());
        assert!(cache.find(&memory, pc, 1, false).is_none());
        assert!(cache.find(&memory, pc, 1, true).is_some());
        memory.generation.set(1);
        assert!(cache.find(&memory, pc, 32, true).is_none());
        assert_eq!(cache.stats().resident, 0);

        // A truncated block is only reused for the same limit.
        cache
            .insert(&memory, pc, 1, span(0x0ffc, 4), 1, ())
            .unwrap();
        assert!(cache.find(&memory, pc, 1, false).is_some());
        assert!(cache.find(&memory, pc, 2, false).is_none());
    }

    #[test]
    fn zero_capacity_and_untracked_memory_disable_reuse() {
        struct Untracked;
        impl GuestMemoryRead for Untracked {
            fn read(&self, _: GuestAddress, _: &mut [u8]) -> Result<(), MemoryError> {
                Ok(())
            }
            fn fetch(&self, _: GuestAddress, _: &mut [u8]) -> Result<(), MemoryError> {
                Ok(())
            }
        }
        let mut cache = BlockCache::new(4);
        assert_eq!(
            cache.insert(&Untracked, GuestAddress(0), 32, span(0, 4), 1, 7),
            Err(7)
        );
        let memory = Pages {
            generation: Cell::new(0),
        };
        cache.set_capacity(0);
        assert_eq!(
            cache.insert(&memory, GuestAddress(0), 32, span(0, 4), 1, 7),
            Err(7)
        );
    }
}

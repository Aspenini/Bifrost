//! Anonymous Linux process mappings over a guest address space.

use bifrost_core::{GuestAddress, GuestMappings, Protection};
use std::collections::BTreeMap;

const ANON_BASE: u64 = 0x1_0000_0000;
const USER_END: u64 = 0x0000_8000_0000_0000;
const HEAP_CAPACITY: u64 = 1024 * 1024;
const EACCES: i64 = -13;
const ENOMEM: i64 = -12;
const EINVAL: i64 = -22;
const ENOSYS: i64 = -38;
const EOPNOTSUPP: i64 = -95;

#[derive(Default)]
pub(crate) struct AnonymousMappings {
    regions: BTreeMap<u64, u64>,
    heap: Option<(u64, u64)>,
}

impl AnonymousMappings {
    pub(crate) fn dispatch(
        &mut self,
        number: u64,
        [address, length, protection, flags, _, offset]: [u64; 6],
        memory: Option<&mut dyn GuestMappings>,
    ) -> i64 {
        let Some(memory) = memory else { return ENOSYS };
        if number == 12 {
            return self.brk(address, memory);
        }
        let page = memory.page_size();
        let Some(length) = length
            .checked_next_multiple_of(page)
            .filter(|&size| size != 0)
        else {
            return EINVAL;
        };
        match number {
            9 => {
                // MAP_PRIVATE | MAP_ANONYMOUS, with optional MAP_STACK.
                if flags & 0x22 != 0x22 || flags & !0x20022 != 0 || offset != 0 {
                    return EOPNOTSUPP;
                }
                let Ok(protection) = data_protection(protection) else {
                    return EACCES;
                };
                let hint = address & !(page - 1);
                let mut mapped = None;
                if hint >= 0x1_0000
                    && let Some(end) = hint.checked_add(length)
                    && end <= USER_END
                {
                    mapped = memory.map_in_range(hint..end, length, protection).ok();
                }
                let mapped = mapped.or_else(|| {
                    memory
                        .map_in_range(ANON_BASE..USER_END, length, protection)
                        .ok()
                });
                let Some(mapped) = mapped else { return ENOMEM };
                self.regions.insert(mapped.0, length);
                mapped.0 as i64
            }
            10 | 11 if self.regions.get(&address) == Some(&length) => {
                if number == 10 {
                    let Ok(protection) = data_protection(protection) else {
                        return EACCES;
                    };
                    return memory
                        .protect(GuestAddress(address), length, protection)
                        .map_or(EACCES, |()| 0);
                }
                if memory.unmap(GuestAddress(address), length).is_err() {
                    return EINVAL;
                }
                self.regions.remove(&address);
                0
            }
            _ => EINVAL,
        }
    }

    fn brk(&mut self, requested: u64, memory: &mut dyn GuestMappings) -> i64 {
        let capacity = HEAP_CAPACITY.next_multiple_of(memory.page_size());
        let (base, end) = if let Some(heap) = &mut self.heap {
            heap
        } else {
            let Ok(base) =
                memory.map_in_range(ANON_BASE..USER_END, capacity, Protection::ReadWrite)
            else {
                return ENOMEM;
            };
            self.heap.insert((base.0, base.0))
        };
        if (*base..=*base + capacity).contains(&requested) {
            *end = requested;
        }
        *end as i64
    }
}

fn data_protection(protection: u64) -> Result<Protection, ()> {
    match protection {
        0 => Ok(Protection::None),
        1 => Ok(Protection::Read),
        2 | 3 => Ok(Protection::ReadWrite),
        _ => Err(()),
    }
}

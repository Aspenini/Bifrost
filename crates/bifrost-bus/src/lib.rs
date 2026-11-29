//! A memory-mapped system bus.
//!
//! A [`Bus`] maps RAM, ROM and device regions into a guest address space. Regions can mirror a
//! smaller backing store across a larger window, charge wait states per access, and refuse
//! instruction fetches. RAM and ROM pages report generations through
//! [`GuestMemoryRead::code_page`], so executors cache translated code from them and notice
//! self-modifying writes. Device regions are never cached, because a device may return
//! different bytes on every read.
//!
//! The bus implements [`GuestMemory`], so the interpreter runs guest code against it directly.
//! The Cranelift backend requires a `bifrost_memory::AddressSpace`, so machines that need a
//! JIT place their RAM in an address space and route device accesses through service exits.

use bifrost_core::{
    AccessKind, CodePage, GuestAddress, GuestMemory, GuestMemoryRead, MemoryError, Protection,
};
use std::{any::Any, cell::Cell, cell::RefCell, fmt};

/// A device on the bus. Offsets are relative to the start of the device's region, after
/// mirroring.
pub trait Device {
    /// Reads registers or memory. Reads may have side effects, such as clearing a status flag.
    fn read(&mut self, offset: u64, output: &mut [u8]) -> Result<(), DeviceError>;
    fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<(), DeviceError>;

    /// Reads without side effects, for debuggers and save-state inspection. Devices that
    /// cannot do so return `false`, and the bus reports the read as denied.
    fn peek(&self, _offset: u64, _output: &mut [u8]) -> bool {
        false
    }
}

/// A device's refusal of an access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeviceError {
    /// The device does not allow this access at this offset.
    Denied,
}

/// Devices are stored with their concrete type so consumers can reach their state again.
trait AnyDevice: Device + Any {}

impl<T: Device + Any> AnyDevice for T {}

enum Backing {
    Ram(Vec<u8>),
    Rom(Vec<u8>),
    Device(RefCell<Box<dyn AnyDevice>>),
}

impl fmt::Debug for Backing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ram(bytes) => write!(formatter, "Ram({} bytes)", bytes.len()),
            Self::Rom(bytes) => write!(formatter, "Rom({} bytes)", bytes.len()),
            Self::Device(_) => formatter.write_str("Device"),
        }
    }
}

/// A region to map, built with [`Region::ram`], [`Region::rom`] or [`Region::device`].
#[derive(Debug)]
pub struct Region {
    start: u64,
    len: u64,
    /// The length of the store that the window repeats, or the window length.
    backing_len: u64,
    backing: Backing,
    wait_states: u32,
    executable: bool,
    ignore_writes: bool,
}

impl Region {
    /// Zero-filled RAM of `len` bytes.
    pub fn ram(start: u64, len: u64) -> Self {
        Self::new(start, len, Backing::Ram(vec![0; len as usize]), true)
    }

    /// ROM holding `data`.
    pub fn rom(start: u64, data: Vec<u8>) -> Self {
        let len = data.len() as u64;
        Self::new(start, len, Backing::Rom(data), true)
    }

    /// A device answering `len` bytes of addresses.
    pub fn device(start: u64, len: u64, device: impl Device + 'static) -> Self {
        let device: Box<dyn AnyDevice> = Box::new(device);
        Self::new(start, len, Backing::Device(RefCell::new(device)), false)
    }

    fn new(start: u64, len: u64, backing: Backing, executable: bool) -> Self {
        Self {
            start,
            len,
            backing_len: len,
            backing,
            wait_states: 0,
            executable,
            ignore_writes: false,
        }
    }

    /// Repeats the region's contents across a window of `window` bytes, which must be a
    /// multiple of the backing length.
    #[must_use]
    pub fn mirrored(mut self, window: u64) -> Self {
        self.len = window;
        self
    }

    /// Charges `cycles` of wait states for each access to the region.
    #[must_use]
    pub fn wait_states(mut self, cycles: u32) -> Self {
        self.wait_states = cycles;
        self
    }

    /// Refuses instruction fetches from the region.
    #[must_use]
    pub fn no_execute(mut self) -> Self {
        self.executable = false;
        self
    }

    /// Discards writes to a ROM instead of reporting them as denied, as many buses do.
    #[must_use]
    pub fn ignore_writes(mut self) -> Self {
        self.ignore_writes = true;
        self
    }

    fn end(&self) -> u64 {
        self.start + self.len
    }

    fn protection(&self) -> Protection {
        match (&self.backing, self.executable) {
            (Backing::Rom(_), true) => Protection::ReadExecute,
            (Backing::Rom(_), false) => Protection::Read,
            (_, true) => Protection::ReadWriteExecute,
            (_, false) => Protection::ReadWrite,
        }
    }
}

/// What the bus does with accesses that no region claims.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unmapped {
    /// Reads and writes fault.
    Fault,
    /// Reads return the byte, as a floating data bus does, and writes are discarded.
    /// Instruction fetches still fault.
    OpenBus(u8),
}

/// A region that cannot be mapped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BusError {
    PageSize(u64),
    /// The region is empty, overflows the address space, or its window is not a multiple of
    /// its backing length.
    Shape {
        start: u64,
        len: u64,
    },
    /// The backing length of a RAM or ROM region is not a multiple of the page size.
    PageAlignment {
        start: u64,
        backing_len: u64,
    },
    Overlap {
        start: u64,
        existing: u64,
    },
}

impl fmt::Display for BusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageSize(size) => write!(formatter, "page size {size} is not a power of two"),
            Self::Shape { start, len } => {
                write!(
                    formatter,
                    "region at {start:#x} of {len:#x} bytes is malformed"
                )
            }
            Self::PageAlignment { start, backing_len } => write!(
                formatter,
                "region at {start:#x} backs {backing_len:#x} bytes, not a whole number of pages"
            ),
            Self::Overlap { start, existing } => write!(
                formatter,
                "region at {start:#x} overlaps the region at {existing:#x}"
            ),
        }
    }
}

impl std::error::Error for BusError {}

/// Identifies a mapped region.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RegionId(usize);

#[derive(Debug)]
struct Mapped {
    region: Region,
    /// One generation per backing page of RAM and ROM regions.
    generations: Vec<u64>,
}

/// A memory-mapped bus.
#[derive(Debug)]
pub struct Bus {
    page_size: u64,
    unmapped: Unmapped,
    /// Indices into `mapped`, ordered by start address.
    order: Vec<usize>,
    mapped: Vec<Mapped>,
    wait_cycles: Cell<u64>,
    next_generation: u64,
}

/// One contiguous piece of an access within a single region and backing repetition.
struct Chunk {
    /// The mapped region, or `None` for unmapped addresses.
    index: Option<usize>,
    /// Offset into the backing store.
    offset: u64,
    len: usize,
}

impl Bus {
    /// A bus with `page_size`-byte code pages, which must be a power of two.
    pub fn new(page_size: u64, unmapped: Unmapped) -> Result<Self, BusError> {
        if !page_size.is_power_of_two() {
            return Err(BusError::PageSize(page_size));
        }
        Ok(Self {
            page_size,
            unmapped,
            order: Vec::new(),
            mapped: Vec::new(),
            wait_cycles: Cell::new(0),
            next_generation: 1,
        })
    }

    pub fn map(&mut self, region: Region) -> Result<RegionId, BusError> {
        let shape = BusError::Shape {
            start: region.start,
            len: region.len,
        };
        if region.backing_len == 0
            || region.start.checked_add(region.len).is_none()
            || !region.len.is_multiple_of(region.backing_len)
        {
            return Err(shape);
        }
        let paged = !matches!(region.backing, Backing::Device(_));
        if paged && !region.backing_len.is_multiple_of(self.page_size) {
            return Err(BusError::PageAlignment {
                start: region.start,
                backing_len: region.backing_len,
            });
        }
        for &index in &self.order {
            let other = &self.mapped[index].region;
            if region.start < other.end() && other.start < region.end() {
                return Err(BusError::Overlap {
                    start: region.start,
                    existing: other.start,
                });
            }
        }
        let pages = if paged {
            (region.backing_len / self.page_size) as usize
        } else {
            0
        };
        let index = self.mapped.len();
        self.mapped.push(Mapped {
            region,
            generations: vec![0; pages],
        });
        let position = self.order.partition_point(|&other| {
            self.mapped[other].region.start < self.mapped[index].region.start
        });
        self.order.insert(position, index);
        Ok(RegionId(index))
    }

    /// The wait-state cycles charged since the last call, which resets the count.
    pub fn take_wait_cycles(&self) -> u64 {
        self.wait_cycles.replace(0)
    }

    /// The bytes of a RAM or ROM region.
    pub fn contents(&self, id: RegionId) -> Option<&[u8]> {
        match &self.mapped.get(id.0)?.region.backing {
            Backing::Ram(bytes) | Backing::Rom(bytes) => Some(bytes),
            Backing::Device(_) => None,
        }
    }

    /// Mutable bytes of a RAM or ROM region, for loading media and restoring state. Every
    /// page of the region gets a new generation, so cached code from it is discarded.
    pub fn contents_mut(&mut self, id: RegionId) -> Option<&mut [u8]> {
        let generation = self.bump();
        let mapped = self.mapped.get_mut(id.0)?;
        mapped.generations.fill(generation);
        match &mut mapped.region.backing {
            Backing::Ram(bytes) | Backing::Rom(bytes) => Some(bytes),
            Backing::Device(_) => None,
        }
    }

    /// The device in a region, when it has type `T`.
    pub fn device_mut<T: Device + 'static>(&mut self, id: RegionId) -> Option<&mut T> {
        match &mut self.mapped.get_mut(id.0)?.region.backing {
            Backing::Device(device) => {
                let device: &mut dyn Any = device.get_mut().as_mut();
                device.downcast_mut()
            }
            _ => None,
        }
    }

    /// Reads without side effects or wait states.
    pub fn peek(&self, address: GuestAddress, output: &mut [u8]) -> Result<(), MemoryError> {
        let mut done = 0;
        for chunk in self.chunks(address, output.len())? {
            let out = &mut output[done..done + chunk.len];
            let at = GuestAddress(address.0 + done as u64);
            match chunk.index.map(|index| &self.mapped[index].region.backing) {
                None => self.unmapped_read(at, AccessKind::Read, out)?,
                Some(Backing::Ram(bytes) | Backing::Rom(bytes)) => {
                    let offset = chunk.offset as usize;
                    out.copy_from_slice(&bytes[offset..offset + chunk.len]);
                }
                Some(Backing::Device(device)) => {
                    if !device.borrow().peek(chunk.offset, out) {
                        return Err(denied(at, AccessKind::Read, Protection::ReadWrite));
                    }
                }
            }
            done += chunk.len;
        }
        Ok(())
    }

    fn bump(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        generation
    }

    fn find(&self, address: u64) -> Option<usize> {
        let position = self
            .order
            .partition_point(|&index| self.mapped[index].region.start <= address);
        let index = *self.order.get(position.checked_sub(1)?)?;
        (address < self.mapped[index].region.end()).then_some(index)
    }

    fn next_start(&self, address: u64) -> Option<u64> {
        let position = self
            .order
            .partition_point(|&index| self.mapped[index].region.start <= address);
        self.order
            .get(position)
            .map(|&index| self.mapped[index].region.start)
    }

    /// Splits an access at region and mirror boundaries.
    fn chunks(&self, address: GuestAddress, len: usize) -> Result<Vec<Chunk>, MemoryError> {
        let end = address
            .0
            .checked_add(len as u64)
            .ok_or(MemoryError::AddressOverflow(address))?;
        let mut chunks = Vec::new();
        let mut at = address.0;
        while at < end {
            let chunk = match self.find(at) {
                Some(index) => {
                    let region = &self.mapped[index].region;
                    let offset = (at - region.start) % region.backing_len;
                    let piece = (region.backing_len - offset)
                        .min(region.end() - at)
                        .min(end - at);
                    Chunk {
                        index: Some(index),
                        offset,
                        len: piece as usize,
                    }
                }
                None => {
                    let limit = self.next_start(at).unwrap_or(end).min(end);
                    Chunk {
                        index: None,
                        offset: 0,
                        len: (limit - at) as usize,
                    }
                }
            };
            at += chunk.len as u64;
            chunks.push(chunk);
        }
        Ok(chunks)
    }

    fn unmapped_read(
        &self,
        address: GuestAddress,
        access: AccessKind,
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        match (self.unmapped, access) {
            (Unmapped::OpenBus(byte), AccessKind::Read) => {
                output.fill(byte);
                Ok(())
            }
            _ => Err(MemoryError::Unmapped(address)),
        }
    }

    fn charge(&self, index: usize) {
        let cycles = u64::from(self.mapped[index].region.wait_states);
        self.wait_cycles
            .set(self.wait_cycles.get().saturating_add(cycles));
    }

    fn load(
        &self,
        address: GuestAddress,
        output: &mut [u8],
        access: AccessKind,
    ) -> Result<(), MemoryError> {
        let chunks = self.chunks(address, output.len())?;
        // Check every piece before any device sees a read.
        let mut checked = 0;
        for chunk in &chunks {
            let at = GuestAddress(address.0 + checked);
            match chunk.index {
                None if access == AccessKind::Execute => return Err(MemoryError::Unmapped(at)),
                None if self.unmapped == Unmapped::Fault => return Err(MemoryError::Unmapped(at)),
                Some(index) => {
                    let region = &self.mapped[index].region;
                    if access == AccessKind::Execute && !region.executable {
                        return Err(denied(at, access, region.protection()));
                    }
                }
                None => {}
            }
            checked += chunk.len as u64;
        }
        let mut done = 0;
        for chunk in chunks {
            let out = &mut output[done..done + chunk.len];
            let at = GuestAddress(address.0 + done as u64);
            let Some(index) = chunk.index else {
                self.unmapped_read(at, access, out)?;
                done += chunk.len;
                continue;
            };
            self.charge(index);
            match &self.mapped[index].region.backing {
                Backing::Ram(bytes) | Backing::Rom(bytes) => {
                    let offset = chunk.offset as usize;
                    out.copy_from_slice(&bytes[offset..offset + chunk.len]);
                }
                Backing::Device(device) => {
                    device
                        .borrow_mut()
                        .read(chunk.offset, out)
                        .map_err(|DeviceError::Denied| {
                            denied(at, access, self.mapped[index].region.protection())
                        })?
                }
            }
            done += chunk.len;
        }
        Ok(())
    }

    fn check(&self, address: GuestAddress, len: usize) -> Result<Vec<Chunk>, MemoryError> {
        let chunks = self.chunks(address, len)?;
        let mut checked = 0;
        for chunk in &chunks {
            let at = GuestAddress(address.0 + checked);
            match chunk.index {
                None if self.unmapped == Unmapped::Fault => return Err(MemoryError::Unmapped(at)),
                Some(index) => {
                    let region = &self.mapped[index].region;
                    if matches!(region.backing, Backing::Rom(_)) && !region.ignore_writes {
                        return Err(denied(at, AccessKind::Write, region.protection()));
                    }
                }
                None => {}
            }
            checked += chunk.len as u64;
        }
        Ok(chunks)
    }
}

fn denied(address: GuestAddress, access: AccessKind, protection: Protection) -> MemoryError {
    MemoryError::Denied {
        address,
        access,
        protection,
    }
}

impl GuestMemoryRead for Bus {
    fn read(&self, address: GuestAddress, output: &mut [u8]) -> Result<(), MemoryError> {
        self.load(address, output, AccessKind::Read)
    }

    fn fetch(&self, address: GuestAddress, output: &mut [u8]) -> Result<(), MemoryError> {
        self.load(address, output, AccessKind::Execute)
    }

    fn code_page(&self, address: GuestAddress) -> Option<CodePage> {
        let index = self.find(address.0)?;
        let mapped = &self.mapped[index];
        let region = &mapped.region;
        if !region.executable || matches!(region.backing, Backing::Device(_)) {
            return None;
        }
        let relative = address.0 - region.start;
        let page_start = relative / self.page_size * self.page_size;
        let backing_page = (relative % region.backing_len) / self.page_size;
        Some(CodePage {
            start: GuestAddress(region.start + page_start),
            len: self.page_size.min(region.len - page_start),
            generation: mapped.generations[backing_page as usize],
            writable: matches!(region.backing, Backing::Ram(_)),
        })
    }
}

impl GuestMemory for Bus {
    /// Writes are checked across every region first, so a write that would fault changes
    /// nothing. A device that refuses its part after earlier parts were written is reported
    /// as a denied write with those earlier parts already applied.
    fn write(&mut self, address: GuestAddress, bytes: &[u8]) -> Result<(), MemoryError> {
        let chunks = self.check(address, bytes.len())?;
        let generation = self.bump();
        let page_size = self.page_size;
        let mut done = 0;
        for chunk in chunks {
            let data = &bytes[done..done + chunk.len];
            let at = GuestAddress(address.0 + done as u64);
            done += chunk.len;
            let Some(index) = chunk.index else {
                continue;
            };
            self.charge(index);
            let mapped = &mut self.mapped[index];
            match &mut mapped.region.backing {
                Backing::Ram(store) => {
                    let offset = chunk.offset as usize;
                    store[offset..offset + chunk.len].copy_from_slice(data);
                    let first = chunk.offset / page_size;
                    let last = (chunk.offset + chunk.len as u64 - 1) / page_size;
                    for page in first..=last {
                        mapped.generations[page as usize] = generation;
                    }
                }
                Backing::Rom(_) => {}
                Backing::Device(device) => {
                    device
                        .get_mut()
                        .write(chunk.offset, data)
                        .map_err(|DeviceError::Denied| {
                            denied(at, AccessKind::Write, Protection::ReadWrite)
                        })?;
                }
            }
        }
        Ok(())
    }

    fn check_write(&self, address: GuestAddress, len: usize) -> Result<(), MemoryError> {
        self.check(address, len).map(drop)
    }
}

#[cfg(test)]
mod tests;

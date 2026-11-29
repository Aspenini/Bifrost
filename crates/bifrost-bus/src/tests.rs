use super::*;

/// A status register that clears on read and a latch that records writes.
#[derive(Debug, Default)]
struct Port {
    status: u8,
    written: Vec<(u64, u8)>,
}

impl Device for Port {
    fn read(&mut self, offset: u64, output: &mut [u8]) -> Result<(), DeviceError> {
        if offset >= 2 {
            return Err(DeviceError::Denied);
        }
        output.fill(self.status);
        self.status = 0;
        Ok(())
    }

    fn write(&mut self, offset: u64, bytes: &[u8]) -> Result<(), DeviceError> {
        self.written.extend(
            bytes
                .iter()
                .enumerate()
                .map(|(i, &b)| (offset + i as u64, b)),
        );
        Ok(())
    }

    fn peek(&self, _offset: u64, output: &mut [u8]) -> bool {
        output.fill(self.status);
        true
    }
}

/// A device of another type.
struct Silent;

impl Device for Silent {
    fn read(&mut self, _offset: u64, _output: &mut [u8]) -> Result<(), DeviceError> {
        Err(DeviceError::Denied)
    }

    fn write(&mut self, _offset: u64, _bytes: &[u8]) -> Result<(), DeviceError> {
        Err(DeviceError::Denied)
    }
}

fn bus() -> (Bus, RegionId, RegionId, RegionId) {
    let mut bus = Bus::new(0x100, Unmapped::Fault).unwrap();
    let rom = bus
        .map(Region::rom(0x0000, (0..=255).collect()).wait_states(1))
        .unwrap();
    // 0x200 bytes of RAM mirrored four times across 0x8000..0x8800.
    let ram = bus
        .map(Region::ram(0x8000, 0x200).mirrored(0x800).wait_states(2))
        .unwrap();
    let port = bus.map(Region::device(0xff00, 4, Port::default())).unwrap();
    (bus, rom, ram, port)
}

fn read(bus: &Bus, address: u64, len: usize) -> Result<Vec<u8>, MemoryError> {
    let mut out = vec![0; len];
    bus.read(GuestAddress(address), &mut out).map(|()| out)
}

#[test]
fn ram_mirrors_and_rom_reads() {
    let (mut bus, _, ram, _) = bus();
    bus.write(GuestAddress(0x8001), &[1, 2, 3]).unwrap();
    assert_eq!(read(&bus, 0x8601, 3).unwrap(), [1, 2, 3]);
    // An access that crosses the end of one repetition continues at the start of the next.
    bus.write(GuestAddress(0x81ff), &[9, 8]).unwrap();
    assert_eq!(read(&bus, 0x8000, 2).unwrap(), [8, 1]);
    assert_eq!(bus.contents(ram).unwrap()[0x1ff], 9);
    assert_eq!(read(&bus, 0x00fe, 2).unwrap(), [0xfe, 0xff]);
}

#[test]
fn rom_writes_fault_or_are_discarded() {
    let (mut bus, ..) = bus();
    assert!(matches!(
        bus.write(GuestAddress(0x10), &[0]),
        Err(MemoryError::Denied {
            access: AccessKind::Write,
            ..
        })
    ));
    let mut quiet = Bus::new(0x100, Unmapped::Fault).unwrap();
    quiet
        .map(Region::rom(0, vec![7; 0x100]).ignore_writes())
        .unwrap();
    quiet.write(GuestAddress(0), &[1]).unwrap();
    assert_eq!(read(&quiet, 0, 1).unwrap(), [7]);
}

#[test]
fn faulting_writes_change_nothing() {
    let (mut bus, ..) = bus();
    // The write starts in RAM and runs into unmapped space at 0x8800.
    assert_eq!(
        bus.write(GuestAddress(0x87ff), &[5, 5]),
        Err(MemoryError::Unmapped(GuestAddress(0x8800)))
    );
    assert_eq!(read(&bus, 0x87ff, 1).unwrap(), [0]);
    assert_eq!(bus.check_write(GuestAddress(0x8000), 0x800), Ok(()));
}

#[test]
fn unmapped_accesses_fault_or_float() {
    let (bus, ..) = bus();
    assert_eq!(
        read(&bus, 0x4000, 1),
        Err(MemoryError::Unmapped(GuestAddress(0x4000)))
    );
    let mut open = Bus::new(0x100, Unmapped::OpenBus(0xff)).unwrap();
    open.map(Region::ram(0x100, 0x100)).unwrap();
    open.write(GuestAddress(0xff), &[1, 2]).unwrap();
    assert_eq!(read(&open, 0xfe, 3).unwrap(), [0xff, 0xff, 2]);
    let mut code = [0; 1];
    assert!(open.fetch(GuestAddress(0), &mut code).is_err());
}

#[test]
fn devices_see_offsets_and_side_effects_while_peeks_have_none() {
    let (mut bus, _, _, port) = bus();
    bus.device_mut::<Port>(port).unwrap().status = 0x80;
    let mut byte = [0; 1];
    bus.peek(GuestAddress(0xff00), &mut byte).unwrap();
    assert_eq!(byte, [0x80]);
    assert_eq!(read(&bus, 0xff00, 1).unwrap(), [0x80]);
    assert_eq!(read(&bus, 0xff00, 1).unwrap(), [0x00]);
    assert!(matches!(
        read(&bus, 0xff02, 1),
        Err(MemoryError::Denied { .. })
    ));
    bus.write(GuestAddress(0xff01), &[4, 5]).unwrap();
    assert_eq!(
        bus.device_mut::<Port>(port).unwrap().written,
        [(1, 4), (2, 5)]
    );
    // The wrong type is not handed out.
    assert!(bus.device_mut::<Silent>(port).is_none());
}

#[test]
fn wait_states_accumulate_per_access() {
    let (mut bus, ..) = bus();
    bus.take_wait_cycles();
    read(&bus, 0x0000, 2).unwrap();
    bus.write(GuestAddress(0x8000), &[0]).unwrap();
    read(&bus, 0xff00, 1).unwrap();
    assert_eq!(bus.take_wait_cycles(), 3);
    assert_eq!(bus.take_wait_cycles(), 0);
    bus.peek(GuestAddress(0), &mut [0; 4]).unwrap();
    assert_eq!(bus.take_wait_cycles(), 0);
}

#[test]
fn code_pages_track_generations_through_mirrors() {
    let (mut bus, rom, ram, _) = bus();
    let page = bus.code_page(GuestAddress(0x8650)).unwrap();
    assert_eq!(
        (page.start, page.len, page.writable),
        (GuestAddress(0x8600), 0x100, true)
    );
    // A write through another mirror of the same backing page changes its generation.
    bus.write(GuestAddress(0x8050), &[1]).unwrap();
    let after = bus.code_page(GuestAddress(0x8650)).unwrap();
    assert_ne!(after.generation, page.generation);
    // Other pages keep theirs.
    assert_eq!(
        bus.code_page(GuestAddress(0x8150)).unwrap().generation,
        page.generation
    );
    assert!(!bus.code_page(GuestAddress(0)).unwrap().writable);
    assert!(bus.code_page(GuestAddress(0xff00)).is_none());
    let before = bus.code_page(GuestAddress(0x10)).unwrap().generation;
    bus.contents_mut(rom).unwrap()[0x10] = 0;
    assert_ne!(
        bus.code_page(GuestAddress(0x10)).unwrap().generation,
        before
    );
    assert!(bus.contents_mut(ram).is_some());
}

#[test]
fn fetches_respect_no_execute_regions() {
    let mut bus = Bus::new(0x100, Unmapped::Fault).unwrap();
    bus.map(Region::ram(0, 0x100).no_execute()).unwrap();
    bus.map(Region::device(0x100, 1, Port::default())).unwrap();
    let mut code = [0; 1];
    assert!(matches!(
        bus.fetch(GuestAddress(0), &mut code),
        Err(MemoryError::Denied {
            access: AccessKind::Execute,
            ..
        })
    ));
    assert!(bus.fetch(GuestAddress(0x100), &mut code).is_err());
    assert!(bus.code_page(GuestAddress(0)).is_none());
}

#[test]
fn malformed_regions_are_rejected() {
    assert_eq!(
        Bus::new(3, Unmapped::Fault).unwrap_err(),
        BusError::PageSize(3)
    );
    let mut bus = Bus::new(0x100, Unmapped::Fault).unwrap();
    bus.map(Region::ram(0x1000, 0x100)).unwrap();
    assert!(matches!(
        bus.map(Region::ram(0x10ff, 0x100)),
        Err(BusError::Overlap {
            existing: 0x1000,
            ..
        })
    ));
    assert!(matches!(
        bus.map(Region::ram(0x0, 0x80)),
        Err(BusError::PageAlignment { .. })
    ));
    assert!(matches!(
        bus.map(Region::ram(0x2000, 0x100).mirrored(0x180)),
        Err(BusError::Shape { .. })
    ));
    assert!(matches!(
        bus.map(Region::device(u64::MAX, 2, Port::default())),
        Err(BusError::Shape { .. })
    ));
    assert!(matches!(
        bus.map(Region::device(0x3000, 0, Port::default())),
        Err(BusError::Shape { .. })
    ));
    // Devices do not need whole pages.
    bus.map(Region::device(0x3000, 3, Port::default())).unwrap();
}

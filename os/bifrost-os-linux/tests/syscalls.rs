use bifrost_core::{GuestAddress as Addr, GuestMemory, GuestMemoryRead, X86State};
use bifrost_memory::{AddressSpace, Protection};
use bifrost_os_linux::{Io, Linux, SyscallExit, UnknownSyscalls, Vfs};

#[test]
fn mounted_files_and_streams_use_guest_descriptors_and_checked_memory() {
    let mut vfs = Vfs::default();
    vfs.mount(b"/fixture", b"hello".to_vec()).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut linux = Linux::new(
        Io {
            input: &[],
            stdout: &mut out,
            stderr: &mut err,
        },
        &vfs,
    );
    let mut memory = AddressSpace::new(4096, 1).unwrap();
    memory
        .map(Addr(0x2000), 4096, Protection::ReadWrite)
        .unwrap();
    memory.write(Addr(0x2000), b"/fixture\0").unwrap();
    let mut cpu = X86State {
        rip: Addr(0x1000),
        ..Default::default()
    };
    let mut call = |n, a, b, c| {
        cpu.gpr[0] = n;
        cpu.gpr[7] = a;
        cpu.gpr[6] = b;
        cpu.gpr[2] = c;
        let status = linux.syscall(&mut cpu, &mut memory).unwrap();
        (status, cpu.gpr[0] as i64)
    };
    let (_, fd) = call(257, (-100_i64) as u64, 0x2000, 0);
    assert_eq!(fd, 3);
    assert_eq!(call(0, fd as u64, 0x1fff, 5).1, -14);
    assert_eq!(call(0, fd as u64, 0x2100, 5).1, 5);
    assert_eq!(call(1, 1, 0x2100, 5).1, 5);
    assert_eq!(call(8, fd as u64, 0, 1).1, 5);
    assert_eq!(call(8, fd as u64, 15, 2).1, 20);
    assert_eq!(call(0, fd as u64, 0x2100, 5).1, 0);
    assert_eq!(call(8, fd as u64, 0, 1).1, 20);
    assert_eq!(call(8, fd as u64, (-2_i64) as u64, 2).1, 3);
    assert_eq!(call(0, fd as u64, 0x2200, 5).1, 2);
    assert_eq!(call(8, fd as u64, (-6_i64) as u64, 1).1, -22);
    assert_eq!(call(8, fd as u64, i64::MAX as u64, 1).1, -75);
    assert_eq!(call(8, fd as u64, 0, 1).1, 5);
    assert_eq!(call(8, 1, 0, 0).1, -29);
    assert_eq!(call(3, fd as u64, 0, 0).1, 0);
    assert_eq!(call(8, fd as u64, 0, 0).1, -9);
    assert_eq!(call(0, fd as u64, 0x2100, 1).1, -9);
    assert_eq!(call(231, 42, 0, 0).0, SyscallExit::Exit(42));
    drop(linux);
    assert_eq!(out, b"hello");
    let mut bytes = [0; 5];
    memory.read(Addr(0x2100), &mut bytes).unwrap();
    assert_eq!(&bytes, b"hello");
    memory.read(Addr(0x2200), &mut bytes[..2]).unwrap();
    assert_eq!(&bytes[..2], b"lo");
}

#[test]
fn missing_calls_are_traced_to_the_original_pc_without_mutating_state() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let vfs = Vfs::default();
    let mut linux = Linux::new(
        Io {
            input: &[],
            stdout: &mut out,
            stderr: &mut err,
        },
        &vfs,
    );
    let mut cpu = X86State {
        rip: Addr(0x1000),
        ..Default::default()
    };
    cpu.gpr[0] = 999;
    let before = cpu.clone();
    let error = linux
        .syscall(&mut cpu, &mut AddressSpace::new(4096, 0).unwrap())
        .unwrap_err();
    assert_eq!(error.number, 999);
    assert_eq!(error.pc, Addr(0x1000));
    assert_eq!(cpu, before);
}

#[test]
fn portable_services_manage_private_guest_pages_and_return_enosys() {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let files = Vfs::default();
    let mut linux = Linux::new(
        Io {
            input: &[],
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
        &files,
    )
    .with_unknown_syscalls(UnknownSyscalls::Enosys);
    let mut cpu = X86State::default();
    let mut memory = AddressSpace::new(4096, 512).unwrap();
    memory
        .map(Addr(0x10000), 4096, Protection::ReadWrite)
        .unwrap();
    memory.write(Addr(0x10000), b"existing").unwrap();

    let mut call = |memory: &mut AddressSpace, number, args: [u64; 6]| {
        cpu.gpr[0] = number;
        for (register, value) in [7, 6, 2, 10, 8, 9].into_iter().zip(args) {
            cpu.gpr[register] = value;
        }
        assert_eq!(
            linux.syscall(&mut cpu, memory).unwrap(),
            SyscallExit::Continue
        );
        cpu.gpr[0] as i64
    };

    assert_eq!(call(&mut memory, 999, [0; 6]), -38);
    assert_eq!(call(&mut memory, 9, [0, 4096, 3, 0x21, 0, 0]), -95);
    let addr = call(&mut memory, 9, [0x10000, 5, 3, 0x22, u64::MAX, 0]);
    assert!(addr > 0 && addr != 0x10000);
    let mut bytes = [7; 8];
    memory.read(Addr(addr as u64), &mut bytes).unwrap();
    assert_eq!(bytes, [0; 8]);
    memory.write(Addr(addr as u64), b"changed").unwrap();
    assert_eq!(call(&mut memory, 10, [addr as u64, 5, 1, 0, 0, 0]), 0);
    assert!(memory.write(Addr(addr as u64), b"denied").is_err());
    assert_eq!(call(&mut memory, 11, [0x10000, 4096, 0, 0, 0, 0]), -22);
    assert_eq!(call(&mut memory, 11, [addr as u64, 5, 0, 0, 0, 0]), 0);
    assert!(memory.read(Addr(addr as u64), &mut bytes).is_err());
    memory.read(Addr(0x10000), &mut bytes).unwrap();
    assert_eq!(&bytes, b"existing");
    let heap = call(&mut memory, 12, [0; 6]);
    assert!(heap > 0);
    assert_eq!(
        call(&mut memory, 12, [heap as u64 + 512, 0, 0, 0, 0, 0]),
        heap + 512
    );
    assert_eq!(call(&mut memory, 12, [u64::MAX, 0, 0, 0, 0, 0]), heap + 512);
}

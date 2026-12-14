use bifrost_core::GuestAddress;
use bifrost_loader::LoadError;
use bifrost_loader_elf::{InitialStack, StackAuxv, parse};
use bifrost_memory::GuestMemoryRead;

// Rebuild the static fixture from hello.S with Clang for x86_64-linux-gnu, then link with
// ld.lld -static -z separate-loadable-segments --build-id=none. For pie.S, replace -static
// with -pie --no-dynamic-linker to exercise the loader's relative relocations.
const FIXTURE: &[u8] = include_bytes!("../../../tests/fixtures/linux/hello.elf");
const PIE: &[u8] = include_bytes!("../../../tests/fixtures/linux/pie.elf");

#[test]
fn standalone_stack_contains_guest_pointers_and_auxiliary_payloads() {
    let stack = InitialStack::elf64(
        0x7000..0x8003,
        &[b"guest\xff"],
        &[b"KEY=value"],
        StackAuxv {
            entries: &[(6, 4096)],
            random: Some([42; 16]),
            executable: Some(b"/game/program"),
        },
    )
    .unwrap();
    assert_eq!(stack.address.0 % 16, 0);
    assert!(stack.address.0 + stack.bytes.len() as u64 <= 0x8003);

    let word = |index: usize| {
        u64::from_le_bytes(stack.bytes[index * 8..(index + 1) * 8].try_into().unwrap())
    };
    let data = |pointer, len| {
        let offset = (pointer - stack.address.0) as usize;
        &stack.bytes[offset..offset + len]
    };
    assert_eq!(word(0), 1);
    assert_eq!(data(word(1), 7), b"guest\xff\0");
    assert_eq!(word(2), 0);
    assert_eq!(data(word(3), 10), b"KEY=value\0");
    assert_eq!(word(4), 0);
    assert_eq!((word(5), word(6)), (6, 4096));
    assert_eq!(word(7), 25);
    assert_eq!(data(word(8), 16), &[42; 16]);
    assert_eq!(word(9), 31);
    assert_eq!(data(word(10), 14), b"/game/program\0");
    assert_eq!((word(11), word(12)), (0, 0));
}

#[test]
fn standalone_stack_rejects_invalid_payloads_and_short_ranges() {
    assert!(matches!(
        InitialStack::elf64(0x7000..0x8000, &[b"bad\0path"], &[], StackAuxv::default()),
        Err(LoadError::Invalid("NUL in process argument"))
    ));
    assert!(matches!(
        InitialStack::elf64(
            0x7000..0x8000,
            &[],
            &[],
            StackAuxv {
                entries: &[(25, 0x7000)],
                ..StackAuxv::default()
            }
        ),
        Err(LoadError::Invalid("reserved initial stack auxiliary entry"))
    ));
    assert!(matches!(
        InitialStack::elf64(0x7001..0x7029, &[], &[], StackAuxv::default()),
        Err(LoadError::Unsupported("initial stack size"))
    ));
}

#[test]
fn i386_startup_checks_the_width_of_auxiliary_values_and_load_segments() {
    let image = include_bytes!("../../../tests/fixtures/linux/session-files-i386.elf");
    let elf = parse(image).unwrap();
    assert!(matches!(
        elf.start_process(
            &[],
            &[],
            StackAuxv {
                entries: &[(17, 0x1_0000_0000)],
                ..StackAuxv::default()
            },
        ),
        Err(LoadError::Invalid(
            "ELF32 startup address or auxiliary value"
        ))
    ));

    let mut elf = elf;
    let segment = &mut elf.image.segments[0];
    segment.address = GuestAddress(0xffff_f000);
    segment.size = 0x1001;
    assert!(matches!(
        elf.start_process(&[], &[], StackAuxv::default()),
        Err(LoadError::Invalid("segment bounds"))
    ));
}

#[test]
fn failed_i386_dlopen_rolls_back_the_new_mapping() {
    use bifrost_loader_elf::i386::{Builtins, Linker};
    use std::io;

    let executable = parse(include_bytes!(
        "../../../tests/fixtures/linux/dynamic-i386/program.elf"
    ))
    .unwrap();
    let library = include_bytes!("../../../tests/fixtures/linux/dynamic-i386/libfixture.so");
    let plugin = include_bytes!("../../../tests/fixtures/linux/dynamic-i386/libplugin.so");
    let mut broken = plugin.to_vec();
    let relocation = goblin::elf::Elf::parse(plugin)
        .unwrap()
        .dynamic
        .unwrap()
        .info
        .rel;
    broken[relocation..relocation + 4].fill(0); // First fixup now targets a read-only page.
    let files = |path: &str| match path {
        "/game/lib/libfixture.so" => Ok(library.to_vec()),
        "/game/lib/libplugin.so" => Ok(plugin.to_vec()),
        "/game/lib/libbroken.so" => Ok(broken.clone()),
        _ => Err(io::ErrorKind::NotFound.into()),
    };
    let builtins = Builtins {
        libraries: &["libdl.so.2"],
        symbol: |name| match name {
            "dlopen" | "dlsym" | "dlerror" => Some(0xafff_0000),
            _ => None,
        },
    };
    let mut program = Linker::start(
        &executable,
        &[b"/game/program"],
        &[],
        StackAuxv::default(),
        builtins,
        files,
    )
    .unwrap();
    let original_pages = program.memory.mapped_pages();
    let outcome = program
        .linker
        .open(Some("libbroken.so"), false, &mut program.memory, files);
    assert!(
        matches!(outcome, Err(error) if error.to_string().contains("outside writable object data"))
    );
    assert_eq!(program.memory.mapped_pages(), original_pages);
    assert!(program.linker.symbol(0, "plugin_value").is_none());

    let plugin = program
        .linker
        .open(Some("libplugin.so"), false, &mut program.memory, files)
        .unwrap();
    assert_eq!(plugin.initializers.len(), 1);
    assert!(
        program
            .linker
            .symbol(plugin.handle, "plugin_value")
            .is_some()
    );
    assert!(program.linker.symbol(0, "plugin_value").is_none());
    let promoted = program
        .linker
        .open(Some("libplugin.so"), true, &mut program.memory, files)
        .unwrap();
    assert_eq!(promoted.handle, plugin.handle);
    assert!(promoted.initializers.is_empty());
    assert!(program.linker.symbol(0, "plugin_value").is_some());
}

#[test]
fn rebases_pie_pointer_before_protecting_relro() {
    use bifrost_core::GuestMemory;
    let parsed = parse(PIE).unwrap();
    let base = parsed.image.metadata.entry.0 - 0x1000;
    assert_ne!(base, 0);
    let (mut memory, state) = parsed.start(&[], &[]).unwrap();
    assert_eq!(state.rip.0, base + 0x1000);
    let pointer = GuestAddress(base + 0x2000);
    let mut value = [0; 8];
    memory.read(pointer, &mut value).unwrap();
    let address = GuestAddress(u64::from_le_bytes(value));
    let mut message = [0; 24];
    memory.read(address, &mut message).unwrap();
    assert_eq!(&message, b"Hello from Bifrost PIE!\n");
    assert!(memory.write(pointer, &[1]).is_err());
}

#[test]
fn rejects_unsupported_dynamic_tags_and_relocation_targets() {
    let mut tagged = PIE.to_vec();
    // Replace the first dynamic tag with DT_NEEDED, which requires a guest linker.
    tagged[0x2008..0x2010].copy_from_slice(&1_u64.to_le_bytes());
    assert!(matches!(
        parse(&tagged),
        Err(LoadError::Unsupported("ELF dynamic dependency or tag"))
    ));

    let mut executable_target = PIE.to_vec();
    // Redirect R_X86_64_RELATIVE to the executable segment.
    executable_target[0x210..0x218].copy_from_slice(&0x1000_u64.to_le_bytes());
    assert!(matches!(
        parse(&executable_target),
        Err(LoadError::Invalid("ELF relocation destination"))
    ));

    let mut symbol = PIE.to_vec();
    symbol[0x218..0x220].copy_from_slice(&0x1_0000_0008_u64.to_le_bytes());
    assert!(matches!(parse(&symbol), Err(LoadError::Unsupported(_))));
}

#[test]
fn validates_headers_and_builds_a_linux_process_stack() {
    let elf = parse(FIXTURE).unwrap();
    let (memory, cpu) = elf.start(&[b"hello", b"world"], &[b"NAME=value"]).unwrap();
    let sp = cpu.gpr[4];
    assert_eq!(sp % 16, 0);
    let get = |address| {
        let mut word = [0; 8];
        memory.read(GuestAddress(address), &mut word).unwrap();
        u64::from_le_bytes(word)
    };
    assert_eq!(get(sp), 2);
    let mut text = [0; 6];
    memory.read(GuestAddress(get(sp + 8)), &mut text).unwrap();
    assert_eq!(&text, b"hello\0");
    assert_eq!(get(sp + 24), 0);
    assert_eq!(get(sp + 40), 0);
    assert_eq!(get(sp + 48), 3);
    assert!(get(sp + 56) != 0);
    assert!(memory.fetch(cpu.rip, &mut [0]).is_ok());
    for segment in &elf.image.segments {
        if segment.size > segment.data.len() as u64 {
            let mut byte = [9];
            memory
                .read(
                    segment
                        .address
                        .checked_add(segment.data.len() as u64)
                        .unwrap(),
                    &mut byte,
                )
                .unwrap();
            assert_eq!(byte, [0]);
        }
    }
}

#[test]
fn rejects_truncation_and_malformed_program_header_offsets() {
    for n in 0..64 {
        assert!(parse(&FIXTURE[..n]).is_err(), "{n}");
    }
    let mut bad = FIXTURE.to_vec();
    bad[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(parse(&bad), Err(LoadError::Truncated)));
    let mut bad = FIXTURE.to_vec();
    bad[24..32].copy_from_slice(&0_u64.to_le_bytes());
    assert!(matches!(
        parse(&bad).unwrap().image.map(),
        Err(LoadError::Invalid(_))
    ));
}

#![cfg(any(feature = "linux-elf", feature = "windows-pe"))]

use bifrost_runtime::{
    RuntimeProfile,
    core::ExecMode,
    process::{RunError, RunOptions},
};

const OPTIONS: RunOptions = RunOptions {
    execution: ExecMode::Interpreter,
    instruction_limit: 100,
};

#[cfg(feature = "linux-elf")]
#[test]
fn prepared_linux_process_retains_the_thread_and_runs_once() {
    use bifrost_runtime::process::{Io, Vfs};
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let vfs = Vfs::default();
    let image = include_bytes!("../../../tests/fixtures/linux/hello.elf").to_vec();
    let mut process = RuntimeProfile::default()
        .prepare_linux(
            &image,
            &[b"guest"],
            &[],
            Io {
                input: &[],
                stdout: &mut stdout,
                stderr: &mut stderr,
            },
            &vfs,
            OPTIONS,
        )
        .unwrap();
    drop(image);
    let entry = process.metadata().entry;
    assert_eq!(process.thread().cpu.pc(), entry);
    assert_eq!(process.execution(), ExecMode::Interpreter);
    assert_eq!(process.run(&mut ()).unwrap(), 42);
    assert_ne!(process.thread().cpu.pc(), entry);
    assert!(matches!(process.run(&mut ()), Err(RunError::AlreadyRun)));
    drop(process);
    assert_eq!(stdout, b"Hello from Bifrost ELF!\n");
    assert!(stderr.is_empty());
}

#[cfg(feature = "linux-elf")]
#[test]
fn linux_process_reads_and_saves_through_the_session_file_provider() {
    check_linux_files(
        include_bytes!("../../../tests/fixtures/linux/session-files.elf"),
        &[],
        bifrost_runtime::core::GuestIsa::X86_64,
        b"savesave",
    );
}

#[cfg(feature = "linux-elf")]
#[test]
fn i386_static_elf_reads_and_saves_in_the_portable_interpreter() {
    check_linux_files(
        include_bytes!("../../../tests/fixtures/linux/session-files-i386.elf"),
        &[b"i386"],
        bifrost_runtime::core::GuestIsa::X86_32,
        b"save",
    );
}

#[cfg(feature = "linux-elf")]
#[test]
fn i386_dynamic_elf_runs_constructors_and_loads_a_plugin() {
    use bifrost_runtime::process::{Io, Vfs};

    const PROGRAM: &[u8] = include_bytes!("../../../tests/fixtures/linux/dynamic-i386/program.elf");
    let mut files = Vfs::default();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let profile = RuntimeProfile::default();
    let options = RunOptions {
        instruction_limit: 1024,
        ..RunOptions::default()
    };
    let args: &[&[u8]] = &[b"/game/program"];
    let missing = profile.prepare_linux(
        PROGRAM,
        args,
        &[],
        Io {
            input: &[],
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
        &files,
        options,
    );
    assert!(
        matches!(&missing, Err(RunError::Linker(error)) if error.to_string().contains("libfixture.so"))
    );
    drop(missing);

    files
        .mount(
            b"/game/lib/libfixture.so",
            include_bytes!("../../../tests/fixtures/linux/dynamic-i386/libfixture.so").to_vec(),
        )
        .unwrap();
    files
        .mount(
            b"/game/lib/libplugin.so",
            include_bytes!("../../../tests/fixtures/linux/dynamic-i386/libplugin.so").to_vec(),
        )
        .unwrap();
    let mut process = profile
        .prepare_linux(
            PROGRAM,
            args,
            &[],
            Io {
                input: &[],
                stdout: &mut stdout,
                stderr: &mut stderr,
            },
            &files,
            options,
        )
        .unwrap();
    assert_eq!(process.execution(), ExecMode::Interpreter);
    assert_eq!(process.run(&mut ()).unwrap(), 42);
}

#[cfg(feature = "linux-elf")]
fn check_linux_files(
    image: &[u8],
    args: &[&[u8]],
    isa: bifrost_runtime::core::GuestIsa,
    expected_save: &[u8],
) {
    use bifrost_runtime::process::{FileAccess, FileProvider, Io, OpenFile, OpenOptions};
    use std::{cell::RefCell, io, io::Read, io::Write};

    struct SessionFiles {
        input: RefCell<Vec<u8>>,
        save: RefCell<Vec<u8>>,
    }

    struct SessionFile<'a>(&'a RefCell<Vec<u8>>);

    impl OpenFile for SessionFile<'_> {
        fn length(&self) -> io::Result<u64> {
            Ok(self.0.borrow().len() as u64)
        }

        fn read_at(&self, offset: u64, output: &mut [u8]) -> io::Result<usize> {
            let bytes = self.0.borrow();
            let mut cursor = io::Cursor::new(bytes.as_slice());
            cursor.set_position(offset);
            cursor.read(output)
        }

        fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<usize> {
            let mut data = self.0.borrow_mut();
            let mut cursor = io::Cursor::new(&mut *data);
            cursor.set_position(offset);
            cursor.write(bytes)
        }

        fn append(&mut self, bytes: &[u8]) -> io::Result<(u64, usize)> {
            let mut data = self.0.borrow_mut();
            let offset = data.len() as u64;
            data.extend_from_slice(bytes);
            Ok((offset, bytes.len()))
        }
    }

    impl FileProvider for SessionFiles {
        fn open_file(
            &self,
            path: &[u8],
            options: OpenOptions,
        ) -> io::Result<Box<dyn OpenFile + '_>> {
            match path {
                b"/game/input.bin" => {
                    assert_eq!(options.access, FileAccess::Read);
                    assert!(!options.create && !options.truncate);
                    Ok(Box::new(SessionFile(&self.input)))
                }
                b"save.dat" => {
                    assert_eq!(options.access, FileAccess::Write);
                    if options.append {
                        assert!(!options.create && !options.truncate);
                    } else {
                        assert!(options.create && options.truncate);
                        assert_eq!(options.mode, 0o600);
                        self.save.borrow_mut().clear();
                    }
                    Ok(Box::new(SessionFile(&self.save)))
                }
                _ => Err(io::ErrorKind::NotFound.into()),
            }
        }
    }

    let profile = RuntimeProfile::default();
    for execution in [ExecMode::Interpreter, ExecMode::Auto] {
        let files = SessionFiles {
            input: RefCell::new(b"save".to_vec()),
            save: RefCell::new(b"previous save".to_vec()),
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut process = profile
            .prepare_linux_with_files(
                image,
                args,
                &[],
                Io {
                    input: &[],
                    stdout: &mut stdout,
                    stderr: &mut stderr,
                },
                &files,
                RunOptions {
                    execution,
                    ..OPTIONS
                },
            )
            .unwrap();
        assert_eq!(process.metadata().isa, isa);
        assert_eq!(process.thread().cpu.isa(), isa);
        if isa == bifrost_runtime::core::GuestIsa::X86_32 {
            assert_eq!(process.execution(), ExecMode::Interpreter);
        }
        let status = process.run(&mut ()).unwrap();
        drop(process);
        assert_eq!(status, 77);
        assert_eq!(*files.input.borrow(), b"save");
        assert_eq!(*files.save.borrow(), expected_save);
        assert!(stdout.is_empty() && stderr.is_empty());
    }
}

#[cfg(feature = "windows-pe")]
#[test]
fn unsupported_import_fails_during_preparation() {
    use bifrost_runtime::process::{ApiPolicy, WindowsIo};
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let outcome = RuntimeProfile::default().prepare_windows(
        include_bytes!("../../../tests/fixtures/windows/unsupported.exe"),
        WindowsIo {
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
        ApiPolicy::Portable,
        OPTIONS,
    );
    assert!(matches!(outcome, Err(RunError::Import { module, symbol })
        if module == "KERNEL32.dll" && symbol == "GetTickCount"));
}

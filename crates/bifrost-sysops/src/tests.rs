use super::*;
use alloc::{string::ToString, vec};

fn path(text: &str) -> GuestPath {
    GuestPath::new(text).unwrap()
}

fn open(host: &mut impl HostAdapter, file: &str, mode: OpenMode) -> Result<Handle, SysError> {
    match host.perform(Operation::Open {
        path: path(file),
        mode,
    })? {
        Outcome::Handle(handle) => Ok(handle),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn guest_paths_are_normalized_and_confined() {
    assert_eq!(path("/saves//./slot1").as_str(), "/saves/slot1");
    assert_eq!(path("/a/b").components().collect::<Vec<_>>(), ["a", "b"]);
    for bad in ["relative", "/", "/a/../b", "/a\0", "/c:/x", "/a\\b", ""] {
        assert_eq!(GuestPath::new(bad), Err(SysError::InvalidPath), "{bad:?}");
    }
    assert_eq!(
        GuestPath::new(&alloc::format!("/{}", "x".repeat(4096))),
        Err(SysError::InvalidPath)
    );
}

#[test]
fn facilities_are_discovered_and_required() {
    let host = VirtualHost::new(0).without(Facility::FileWrite);
    assert!(host.facilities().contains(Facility::FileRead));
    assert!(!host.facilities().contains(Facility::FileWrite));
    assert_eq!(host.facilities().iter().count(), Facility::ALL.len() - 1);
    let needed: Facilities = [Facility::FileRead, Facility::FileWrite]
        .into_iter()
        .collect();
    assert_eq!(
        host.require(needed),
        Err(SysError::Unsupported(Facility::FileWrite))
    );
    let mut host = host;
    assert_eq!(
        open(&mut host, "/save", OpenMode::Create),
        Err(SysError::Unsupported(Facility::FileWrite))
    );
}

#[test]
fn virtual_files_read_write_seek_and_list() {
    let mut host = VirtualHost::new(1).with_file(path("/rom/game.bin"), vec![1, 2, 3, 4]);
    let rom = open(&mut host, "/rom/game.bin", OpenMode::Read).unwrap();
    assert_eq!(
        host.perform(Operation::Seek {
            handle: rom,
            from: SeekFrom::End(-3)
        }),
        Ok(Outcome::Position(1))
    );
    assert_eq!(
        host.perform(Operation::Read {
            handle: rom,
            len: 10
        }),
        Ok(Outcome::Bytes(vec![2, 3, 4]))
    );
    assert_eq!(
        host.perform(Operation::Write {
            handle: rom,
            bytes: vec![0]
        }),
        Err(SysError::PermissionDenied)
    );
    let save = open(&mut host, "/saves/slot1", OpenMode::Create).unwrap();
    host.perform(Operation::Write {
        handle: save,
        bytes: b"abc".to_vec(),
    })
    .unwrap();
    host.perform(Operation::Close { handle: save }).unwrap();
    let append = open(&mut host, "/saves/slot1", OpenMode::Append).unwrap();
    host.perform(Operation::Write {
        handle: append,
        bytes: b"d".to_vec(),
    })
    .unwrap();
    assert_eq!(host.file(&path("/saves/slot1")), Some(&b"abcd"[..]));
    assert_eq!(
        host.perform(Operation::ReadDirectory { path: path("/rom") }),
        Ok(Outcome::Names(vec!["game.bin".to_string()]))
    );
    assert_eq!(
        host.perform(Operation::Metadata {
            path: path("/saves")
        }),
        Ok(Outcome::Metadata(Metadata {
            len: 0,
            directory: true
        }))
    );
    assert_eq!(
        open(&mut host, "/saves", OpenMode::Read),
        Err(SysError::PermissionDenied)
    );
    assert_eq!(
        open(&mut host, "/missing", OpenMode::Read),
        Err(SysError::NotFound)
    );
    host.perform(Operation::Remove {
        path: path("/saves/slot1"),
    })
    .unwrap();
    assert_eq!(
        host.perform(Operation::Read {
            handle: append,
            len: 1
        }),
        Err(SysError::NotFound)
    );
    assert_eq!(
        host.perform(Operation::Close {
            handle: Handle(999)
        }),
        Err(SysError::InvalidHandle)
    );
}

#[test]
fn virtual_clocks_environment_and_randomness_are_deterministic() {
    let run = || {
        let mut host = VirtualHost::new(42)
            .with_wall_clock(1_000)
            .with_environment("LANG", "en");
        let mut outcomes = Vec::new();
        for operation in [
            Operation::MonotonicNanos,
            Operation::Sleep { nanos: 500 },
            Operation::MonotonicNanos,
            Operation::WallClockNanos,
            Operation::Environment {
                name: "LANG".to_string(),
            },
            Operation::Environment {
                name: "HOME".to_string(),
            },
            Operation::Random { len: 11 },
            Operation::Console {
                stream: Stream::Stdout,
                bytes: b"hi".to_vec(),
            },
        ] {
            outcomes.push(host.perform(operation).unwrap());
        }
        (outcomes, host.stdout().to_vec())
    };
    let (outcomes, stdout) = run();
    assert_eq!(outcomes[0], Outcome::Nanos(0));
    assert_eq!(outcomes[2], Outcome::Nanos(500));
    assert_eq!(outcomes[3], Outcome::Nanos(1_500));
    assert_eq!(outcomes[4], Outcome::Text(Some("en".to_string())));
    assert_eq!(outcomes[5], Outcome::Text(None));
    assert!(matches!(&outcomes[6], Outcome::Bytes(bytes) if bytes.len() == 11));
    assert_eq!(stdout, b"hi");
    assert_eq!(run().0, outcomes);
}

#[test]
fn journals_replay_and_detect_divergence() {
    let mut journal = Journal::new(VirtualHost::new(7));
    journal.perform(Operation::Random { len: 4 }).unwrap();
    journal.perform(Operation::MonotonicNanos).unwrap();
    let missing = journal.perform(Operation::Metadata { path: path("/x") });
    assert_eq!(missing, Err(SysError::NotFound));
    let facilities = journal.facilities();
    let (_, entries) = journal.into_parts();
    let recorded = entries.clone();
    let mut replay = Replay::new(facilities, entries);
    for (operation, result) in recorded {
        assert_eq!(replay.perform(operation), result);
    }
    assert_eq!(replay.remaining(), 0);
    assert!(matches!(
        replay.perform(Operation::MonotonicNanos),
        Err(SysError::Divergence { expected: None, .. })
    ));
    let mut replay = Replay::new(
        facilities,
        vec![(Operation::MonotonicNanos, Ok(Outcome::Nanos(1)))],
    );
    assert!(matches!(
        replay.perform(Operation::WallClockNanos),
        Err(SysError::Divergence {
            expected: Some(Operation::MonotonicNanos),
            ..
        })
    ));
}

#[cfg(feature = "std")]
mod std_host {
    use super::*;
    use std::{fs, path::PathBuf};

    struct Sandbox(PathBuf);

    impl Sandbox {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(alloc::format!(
                "bifrost-sysops-{name}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("inside")).unwrap();
            Self(dir)
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn files_stay_inside_the_sandbox_root() {
        let sandbox = Sandbox::new("files");
        fs::write(sandbox.0.join("outside.txt"), b"secret").unwrap();
        let mut host = StdHost::new(sandbox.0.join("inside")).unwrap();
        let save = open(&mut host, "/saves/slot.sav", OpenMode::Create);
        // The parent directory does not exist, and the adapter does not create it.
        assert_eq!(save, Err(SysError::NotFound));
        fs::create_dir(sandbox.0.join("inside/saves")).unwrap();
        let save = open(&mut host, "/saves/slot.sav", OpenMode::Create).unwrap();
        host.perform(Operation::Write {
            handle: save,
            bytes: b"state".to_vec(),
        })
        .unwrap();
        host.perform(Operation::Close { handle: save }).unwrap();
        assert_eq!(
            fs::read(sandbox.0.join("inside/saves/slot.sav")).unwrap(),
            b"state"
        );
        let read = open(&mut host, "/saves/slot.sav", OpenMode::Read).unwrap();
        assert_eq!(
            host.perform(Operation::Read {
                handle: read,
                len: 64
            }),
            Ok(Outcome::Bytes(b"state".to_vec()))
        );
        assert_eq!(
            host.perform(Operation::ReadDirectory {
                path: path("/saves")
            }),
            Ok(Outcome::Names(vec!["slot.sav".to_string()]))
        );
        assert_eq!(
            open(&mut host, "/NUL", OpenMode::Read),
            Err(SysError::InvalidPath)
        );
        assert_eq!(
            open(&mut host, "/outside.txt", OpenMode::Read),
            Err(SysError::NotFound)
        );
        host.perform(Operation::Remove {
            path: path("/saves/slot.sav"),
        })
        .unwrap();
        assert!(!sandbox.0.join("inside/saves/slot.sav").exists());
    }

    #[test]
    fn environment_is_allowlisted_and_clocks_advance() {
        let sandbox = Sandbox::new("env");
        let mut host = StdHost::new(&sandbox.0)
            .unwrap()
            .allow_environment("PATH")
            .without(Facility::FileWrite);
        assert!(matches!(
            host.perform(Operation::Environment {
                name: "PATH".to_string()
            }),
            Ok(Outcome::Text(Some(_)))
        ));
        let hidden = std::env::vars()
            .map(|(name, _)| name)
            .find(|name| name != "PATH");
        if let Some(name) = hidden {
            assert_eq!(
                host.perform(Operation::Environment { name }),
                Ok(Outcome::Text(None))
            );
        }
        let Ok(Outcome::Nanos(first)) = host.perform(Operation::MonotonicNanos) else {
            panic!()
        };
        host.perform(Operation::Sleep { nanos: 1_000_000 }).unwrap();
        let Ok(Outcome::Nanos(second)) = host.perform(Operation::MonotonicNanos) else {
            panic!()
        };
        assert!(second >= first + 1_000_000);
        let Ok(Outcome::Bytes(a)) = host.perform(Operation::Random { len: 16 }) else {
            panic!()
        };
        let Ok(Outcome::Bytes(b)) = host.perform(Operation::Random { len: 16 }) else {
            panic!()
        };
        assert_ne!(a, b);
        assert_eq!(
            open(&mut host, "/new", OpenMode::Create),
            Err(SysError::Unsupported(Facility::FileWrite))
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_sandbox_are_refused() {
        let sandbox = Sandbox::new("links");
        fs::write(sandbox.0.join("outside.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(sandbox.0.join("outside.txt"), sandbox.0.join("inside/link"))
            .unwrap();
        let mut host = StdHost::new(sandbox.0.join("inside")).unwrap();
        assert_eq!(
            open(&mut host, "/link", OpenMode::Read),
            Err(SysError::PermissionDenied)
        );
    }
}

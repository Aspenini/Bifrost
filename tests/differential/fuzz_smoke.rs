//! Runs the fuzz properties over deterministic pseudo-random inputs on the stable toolchain.
//!
//! Set `BIFROST_FUZZ_CASES` to run more cases per property. Coverage-guided fuzzing of the
//! same properties lives in `fuzz/` and needs `cargo fuzz` on a nightly toolchain.

mod properties;

fn cases() -> usize {
    std::env::var("BIFROST_FUZZ_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(200)
}

/// Feeds `cases()` inputs of varying length from a fixed seed to `property`.
fn drive(seed: u64, property: fn(&[u8])) {
    let mut state = seed;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for case in 0..cases() {
        let len = (next() % 700) as usize;
        let input: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        let result = std::panic::catch_unwind(|| property(&input));
        if let Err(panic) = result {
            eprintln!("case {case} failed with input {input:02x?}");
            std::panic::resume_unwind(panic);
        }
    }
}

#[test]
fn arm64_blocks_agree_on_both_backends() {
    drive(0x5eed_a64a_64a6_4a01, properties::arm64_backends);
}

#[test]
fn x86_blocks_agree_on_both_backends() {
    drive(0x5eed_0086_0086_4a02, properties::x86_backends);
}

#[test]
fn arbitrary_images_are_rejected_without_panicking() {
    drive(0x5eed_e1f0_9e00_4a03, properties::images);
    for fixture in [
        &include_bytes!("../fixtures/linux/hello.elf")[..],
        &include_bytes!("../fixtures/windows/hello.exe")[..],
        &include_bytes!("../fixtures/macho/universal.macho")[..],
    ] {
        for end in (0..fixture.len()).step_by(13) {
            properties::images(&fixture[..end]);
        }
    }
}

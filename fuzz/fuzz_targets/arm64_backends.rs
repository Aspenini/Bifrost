#![no_main]

#[path = "../../tests/differential/properties.rs"]
mod properties;

libfuzzer_sys::fuzz_target!(|data: &[u8]| properties::arm64_backends(data));

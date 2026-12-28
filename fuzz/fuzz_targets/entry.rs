#![no_main]
//! Runs `fi_fuzz::entry`.

libfuzzer_sys::fuzz_target!(|data: &[u8]| fi_fuzz::entry(data));

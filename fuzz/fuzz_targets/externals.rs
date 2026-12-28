#![no_main]
//! Runs `fi_fuzz::externals`.

libfuzzer_sys::fuzz_target!(|data: &[u8]| fi_fuzz::externals(data));

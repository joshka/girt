#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| girt::fuzzing::multi_pack_index(data));

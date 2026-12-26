#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| girt::fuzzing::commit_graph(data));

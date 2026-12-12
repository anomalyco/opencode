#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    opencode_ai::fuzz_support::fuzz_protocol_google_interactions(data);
});

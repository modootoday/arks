#![cfg_attr(feature = "libfuzzer", no_main)]

#[cfg(feature = "libfuzzer")]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    arks_fuzz::fuzz_protocol_v2_pktline(data);
});

#[cfg(not(feature = "libfuzzer"))]
fn main() {
    arks_fuzz::run_target_smoke("protocol_v2_pktline");
}

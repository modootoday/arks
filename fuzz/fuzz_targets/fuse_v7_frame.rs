#![cfg_attr(feature = "libfuzzer", no_main)]

#[cfg(feature = "libfuzzer")]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    arks_fuzz::fuzz_fuse_v7_frame(data);
});

#[cfg(not(feature = "libfuzzer"))]
fn main() {
    arks_fuzz::run_target_smoke("fuse_v7_frame");
}

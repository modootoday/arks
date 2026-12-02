#![cfg_attr(feature = "libfuzzer", no_main)]

#[cfg(feature = "libfuzzer")]
libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    arks_fuzz::fuzz_revset_fileset_parse(data);
});

#[cfg(not(feature = "libfuzzer"))]
fn main() {
    arks_fuzz::run_target_smoke("revset_fileset_parse");
}

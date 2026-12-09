//! Deterministic corpus smoke test runner for all 8 `arks-fuzz` targets (Gate `G69`).
//!
//! Verifies that every target in `arks_fuzz::ALL_TARGETS` has an existing corpus
//! directory with at least 2 seed files, then executes every seed plus 256
//! deterministic xorshift64 mutated, truncated, bit-flipped, spliced, and random
//! variants per target (> 2,048 total executions) asserting 0 panics and 0 OOMs.

#![forbid(unsafe_code)]

use arks_fuzz::{
    ALL_TARGETS, MAX_FUZZ_INPUT_BYTES, XorShift64, load_corpus_seeds, mutate_deterministic,
};
use std::path::PathBuf;

const MUTATIONS_PER_TARGET: usize = 256;

fn fnv1a_seed(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in name.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^ 0x6969_2026_0000_0069
}

#[test]
fn smoke_all_eight_fuzz_targets_with_seeds_and_deterministic_mutations() {
    assert_eq!(
        ALL_TARGETS.len(),
        8,
        "expected exactly 8 registered G69 fuzz targets"
    );

    let corpus_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("corpus");
    assert!(
        corpus_root.is_dir(),
        "missing fuzz corpus root directory at {}",
        corpus_root.display()
    );

    let oversize_input = vec![0x5au8; MAX_FUZZ_INPUT_BYTES + 1];
    let mut total_inputs_executed = 0usize;

    for &(target_name, target_fn) in ALL_TARGETS {
        let target_corpus_dir = corpus_root.join(target_name);
        assert!(
            target_corpus_dir.is_dir(),
            "missing corpus directory for target `{target_name}` at {}",
            target_corpus_dir.display()
        );

        let loaded = load_corpus_seeds(&target_corpus_dir).unwrap_or_else(|err| {
            panic!("failed to load seeds for `{target_name}`: {err}");
        });
        assert!(
            loaded.len() >= 2,
            "target `{target_name}` requires >= 2 seed files, found {}",
            loaded.len()
        );

        let seed_payloads: Vec<Vec<u8>> = loaded.iter().map(|(_, bytes)| bytes.clone()).collect();

        // 1. Execute every authentic corpus seed verbatim.
        for (seed_name, seed_bytes) in &loaded {
            assert!(
                !seed_bytes.is_empty(),
                "seed `{seed_name}` for `{target_name}` should not be empty"
            );
            target_fn(seed_bytes);
            total_inputs_executed += 1;
        }

        // 2. Execute empty input and oversize-cap boundary inputs.
        target_fn(&[]);
        target_fn(&oversize_input);
        total_inputs_executed += 2;

        // 3. Execute 256 deterministic xorshift64 mutated/truncated/bit-flipped/random variants.
        let mut rng = XorShift64::new(fnv1a_seed(target_name));
        for _ in 0..MUTATIONS_PER_TARGET {
            let variant = mutate_deterministic(&seed_payloads, &mut rng);
            target_fn(&variant);
            total_inputs_executed += 1;
        }
    }

    assert!(
        total_inputs_executed > 2_048,
        "expected > 2,048 total fuzz smoke executions, ran {total_inputs_executed}"
    );
}

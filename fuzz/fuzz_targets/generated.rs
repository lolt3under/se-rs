//! Well-formed programs from the property-test generator over fuzzed input:
//! optimized and plain pipelines must agree, including on failure.
#![no_main]
use libfuzzer_sys::fuzz_target;
use se_rs::testing::{self, Rng};
use se_rs::{Options, run_with};

fuzz_target!(|data: (u64, &[u8])| {
    let (seed, input) = data;
    let program = testing::program(&mut Rng::new(seed));
    let options = Options {
        step_limit: Some(2_000),
        ..Options::default()
    };
    let fast = run_with(&program, input, &options, true);
    let plain = run_with(&program, input, &options, false);
    assert_eq!(fast.ok(), plain.ok(), "{program:?}");
});

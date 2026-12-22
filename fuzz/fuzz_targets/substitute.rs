//! Chained substitutions must equal separate runs, and `s/re/$0/` must change
//! nothing.
#![no_main]
use libfuzzer_sys::fuzz_target;
use se_rs::run;
use se_rs::testing::{Rng, regex};

fuzz_target!(|data: (u64, &[u8])| {
    let (seed, input) = data;
    let rng = &mut Rng::new(seed);
    let identity = format!("s/{}/$0/g", regex(rng));
    assert_eq!(run(&identity, input).unwrap(), input, "{identity}");

    let first = format!("s/{}/<$0>/g", regex(rng));
    let second = format!("s/{}/X/{}", regex(rng), rng.pick(&["", "g", "2"]));
    let chained = run(&format!("{{ {first} {second} }}"), input).unwrap();
    let separate = run(&second, &run(&first, input).unwrap()).unwrap();
    assert_eq!(chained, separate, "{first} {second}");
});

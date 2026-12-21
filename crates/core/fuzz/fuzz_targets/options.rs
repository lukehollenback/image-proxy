//! AC-E5: no options segment makes parsing panic. A segment that parses also survives its
//! canonical form unchanged (spec §3.4), so equivalent URLs always share a cache key.

#![no_main]

use image_proxy_core::options::Options;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|segment: &str| {
    if let Ok(options) = Options::parse(segment) {
        let canonical = options.canonical();
        let reparsed = Options::parse(&canonical).expect("the canonical form parses");
        assert_eq!(reparsed, options, "canonical form {canonical:?} changed the options");
    }
});

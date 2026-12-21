//! AC-E5: no source bytes make sniffing or transforming panic or hang; undecodable sources are
//! errors. The first byte picks the options, so every pipeline path gets fuzzed.

#![no_main]

use image_proxy_core::options::Options;
use image_proxy_core::sniff::{Sniffed, is_animated, sniff};
use image_proxy_core::transform::transform;
use libfuzzer_sys::fuzz_target;

const SEGMENTS: [&str; 8] = [
    "w=32",
    "w=16,h=16,fit=cover,r=4",
    "r=50p,bg=336699",
    "w=40,f=webp",
    "f=jpeg,q=50",
    "w=24,filter=nearest",
    "dpr=2,w=20,r=3",
    "h=8,fit=contain,f=png",
];

fuzz_target!(|data: &[u8]| {
    let Some((&choice, bytes)) = data.split_first() else {
        return;
    };
    let options = Options::parse(SEGMENTS[usize::from(choice) % SEGMENTS.len()]).expect("the options are valid");
    if let Sniffed::Supported(format) = sniff(bytes, None)
        && !is_animated(bytes, format)
    {
        let _ = transform(bytes.to_vec(), format, &options);
    }
});

//! Times the transform pipeline on a local image, natively. WebAssembly on Workers runs slower,
//! so treat these numbers as a lower bound. See `.claude/skills/verify/SKILL.md`.
//!
//! Usage: `cargo run --release -p image-proxy-core --example profile -- <image-file> [options]`,
//! where options is an options segment such as `w=800,r=16` (default).

use std::time::{Duration, Instant};

const RUNS: usize = 7;

use image_proxy_core::options::Options;
use image_proxy_core::sniff::{Sniffed, sniff};
use image_proxy_core::transform::transform;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: profile <image-file> [options]");
    let options = args.next().unwrap_or_else(|| "w=800,r=16".to_string());
    let bytes = std::fs::read(&path).expect("the image file is readable");
    let Sniffed::Supported(format) = sniff(&bytes, None) else {
        panic!("{path} is not a PNG, JPEG, GIF, or WebP");
    };
    let options = Options::parse(&options).expect("the options segment is valid");

    // The best of several runs, because a shared machine's timings are noisy.
    let mut best = Duration::MAX;
    let mut output = None;
    for _ in 0..RUNS {
        // Drop the last output first, so peak memory reflects one request.
        drop(output.take());
        let start = Instant::now();
        output = Some(transform(&bytes, format, &options).expect("the transform succeeds"));
        best = best.min(start.elapsed());
    }
    let output = output.expect("at least one run");
    println!(
        "{} → {} bytes of {} in {best:?} (best of {RUNS})",
        options.canonical(),
        output.bytes.len(),
        output.content_type,
    );
}

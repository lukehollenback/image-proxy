//! Times the transform pipeline on a local image, natively. WebAssembly on Workers runs slower,
//! so treat these numbers as a lower bound. See `.claude/skills/verify/SKILL.md`.
//!
//! Usage: `cargo run --release -p image-proxy-core --example profile -- <image-file> [options]
//! [budget-mib]`, where options is an options segment such as `w=800,r=16` (default). It also
//! reports the peak heap the transform held, the source bytes included, beside the memory
//! estimate's figure for the same encoded size (spec §4.4). A budget larger than the default lets
//! a request the budget refuses run, to calibrate the estimate.

use std::time::{Duration, Instant};

const RUNS: usize = 7;

#[path = "../tests/support/peak_alloc.rs"]
mod peak_alloc;

#[global_allocator]
static ALLOCATOR: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc::new();

use image_proxy_core::options::Options;
use image_proxy_core::sniff::{Sniffed, sniff};
use image_proxy_core::transform::{DECODE_LIMITS, MEMORY_BUDGET, estimate, transform_within};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: profile <image-file> [options]");
    let options = args.next().unwrap_or_else(|| "w=800,r=16".to_string());
    let bytes = std::fs::read(&path).expect("the image file is readable");
    let Sniffed::Supported(format) = sniff(&bytes, None) else {
        panic!("{path} is not a PNG, JPEG, GIF, or WebP");
    };
    let options = Options::parse(&options).expect("the options segment is valid");
    let budget = args.next().map_or(MEMORY_BUDGET, |mib| {
        mib.parse::<u64>().expect("the budget is a number of MiB") << 20
    });
    let estimate = estimate(&bytes, format, &options).expect("the source's header is readable");

    // The best of several runs, because a shared machine's timings are noisy.
    let mut best = Duration::MAX;
    let mut output = None;
    let mut peak = 0;
    for _ in 0..RUNS {
        // Drop the last output first, so peak memory reflects one request.
        drop(output.take());
        let before = ALLOCATOR.live();
        ALLOCATOR.reset_peak();
        let source = bytes.clone();
        let start = Instant::now();
        output =
            Some(transform_within(source, format, &options, &DECODE_LIMITS, budget).expect("the transform succeeds"));
        best = best.min(start.elapsed());
        peak = peak.max(ALLOCATOR.peak() - before);
    }
    let output = output.expect("at least one run");
    let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
    println!(
        "{} → {} bytes of {} in {best:?} (best of {RUNS}), peak heap {:.1} MiB, estimated {:.1} MiB ({:.1} MiB with the host's copies)",
        options.canonical(),
        output.bytes.len(),
        output.content_type,
        mib(peak as u64),
        mib(estimate.transform_peak(output.bytes.len() as u64)),
        mib(estimate.request_peak(output.bytes.len() as u64)),
    );
}

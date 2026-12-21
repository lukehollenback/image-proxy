//! The memory estimate bounds the heap every transform holds, and rounding holds one copy of the
//! image (spec §4.4, AC-S20, AC-S22). This binary counts its own allocations, so its tests run one
//! at a time.

#[path = "support/peak_alloc.rs"]
mod peak_alloc;

// The fixtures are shared with the crate's unit tests; this binary uses some of them.
#[allow(dead_code)]
#[path = "../src/fixtures.rs"]
mod fixtures;

use std::sync::Mutex;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, ImageFormat, Rgba, RgbaImage};
use image_proxy_core::options::Options;
use image_proxy_core::sniff::SourceFormat;
use image_proxy_core::transform::{Encoded, estimate, transform};

#[global_allocator]
static ALLOCATOR: peak_alloc::PeakAlloc = peak_alloc::PeakAlloc::new();

/// Serializes the tests, so one test's allocations never count toward another's peak.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Transforms a copy of `bytes`, returning the output and the most heap held, the copy included.
fn measure(bytes: &[u8], format: SourceFormat, options: &Options) -> (Encoded, u64) {
    let before = ALLOCATOR.live();
    ALLOCATOR.reset_peak();
    let source = bytes.to_vec();
    let encoded = transform(source, format, options).expect("the transform succeeds");
    (encoded, (ALLOCATOR.peak() - before) as u64)
}

fn encoded_png(image: DynamicImage) -> Vec<u8> {
    let mut out = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

fn grayscale_jpeg(image: &RgbaImage) -> Vec<u8> {
    let gray = DynamicImage::ImageRgba8(image.clone()).into_luma8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .write_image(gray.as_raw(), gray.width(), gray.height(), ExtendedColorType::L8)
        .unwrap();
    out
}

/// A photo whose alpha fades from opaque on the left to clear on the right.
fn translucent(width: u32, height: u32) -> RgbaImage {
    let mut image = fixtures::photo(width, height);
    for (x, _, pixel) in image.enumerate_pixels_mut() {
        let Rgba([r, g, b, _]) = *pixel;
        *pixel = Rgba([r, g, b, (255 - x * 255 / width) as u8]);
    }
    image
}

// AC-S20: for each source format, size, rounding, background, and output format, the measured
// heap stays within the estimate for the encoded size produced.
#[test]
fn estimate_bounds_measured_heap_ac_s20() {
    let _serial = ONE_AT_A_TIME.lock().unwrap();
    let photo = fixtures::photo(800, 600);
    let sources = [
        (
            "RGB PNG",
            SourceFormat::Png,
            encoded_png(DynamicImage::ImageRgba8(photo.clone()).into_rgb8().into()),
        ),
        ("RGBA PNG", SourceFormat::Png, fixtures::png(&translucent(800, 600))),
        ("interlaced PNG", SourceFormat::Png, fixtures::interlaced_png(&photo)),
        ("JPEG", SourceFormat::Jpeg, fixtures::jpeg(&photo, 90)),
        (
            "rotated JPEG",
            SourceFormat::Jpeg,
            fixtures::jpeg_with_orientation(&photo, 6),
        ),
        ("grayscale JPEG", SourceFormat::Jpeg, grayscale_jpeg(&photo)),
        ("GIF", SourceFormat::Gif, fixtures::gif(std::slice::from_ref(&photo))),
        ("WebP", SourceFormat::Webp, fixtures::webp(&translucent(800, 600))),
    ];
    let sizes = [
        "w=150",
        "w=500",
        "w=300,h=300,fit=cover",
        "w=400,filter=nearest",
        "dpr=1",
    ];
    let finishes = ["", ",r=16", ",r=10p,bg=336699", ",bg=fff"];
    let formats = ["", ",f=png", ",f=webp", ",f=jpeg"];

    for (name, format, bytes) in &sources {
        for size in sizes {
            for finish in finishes {
                for output in formats {
                    // JPEG can't hold transparent corners (AC-T22's sibling rule in §3.4).
                    if output == ",f=jpeg" && finish == ",r=16" {
                        continue;
                    }
                    let segment = format!("{size}{finish}{output}");
                    let options = Options::parse(&segment).unwrap();
                    let estimate = estimate(bytes, *format, &options).unwrap();
                    let (encoded, peak) = measure(bytes, *format, &options);
                    let bound = estimate.transform_peak(encoded.bytes.len() as u64);
                    assert!(
                        peak <= bound,
                        "{name} {segment}: measured {peak} bytes, estimated {bound}"
                    );
                }
            }
        }
    }
}

// AC-S22: rounding an opaque image at full size holds the source, one decoded RGB image, and the
// encoded bytes, with no second full-size copy.
#[test]
fn rounding_holds_one_copy_of_the_image_ac_s22() {
    let _serial = ONE_AT_A_TIME.lock().unwrap();
    let photo = fixtures::photo(2000, 1500);
    let decoded_rgb = 2000 * 1500 * 3;
    let sources = [
        ("JPEG", SourceFormat::Jpeg, fixtures::jpeg(&photo, 90)),
        (
            "RGB PNG",
            SourceFormat::Png,
            encoded_png(DynamicImage::ImageRgba8(photo).into_rgb8().into()),
        ),
    ];
    for (name, format, bytes) in &sources {
        for segment in ["r=16", "r=16,f=png", "r=16,bg=336699"] {
            let (encoded, peak) = measure(bytes, *format, &Options::parse(segment).unwrap());
            let bound = (bytes.len() + decoded_rgb + encoded.bytes.len() + 4 * 1024 * 1024) as u64;
            assert!(peak < bound, "{name} {segment}: measured {peak} bytes, bound {bound}");
        }
    }
}

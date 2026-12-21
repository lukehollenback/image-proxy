//! Identifying a source image by its leading bytes (spec §4.3), and detecting animation (spec §5.6, §7).

/// A source format the proxy can decode and transform (AC-S14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl SourceFormat {
    /// The `Content-Type` for passing this format through unchanged (spec §5.6).
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    pub(crate) fn image_format(self) -> image::ImageFormat {
        match self {
            Self::Png => image::ImageFormat::Png,
            Self::Jpeg => image::ImageFormat::Jpeg,
            Self::Gif => image::ImageFormat::Gif,
            Self::Webp => image::ImageFormat::WebP,
        }
    }
}

/// What a source body turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniffed {
    /// PNG, JPEG, GIF, or WebP (AC-S14).
    Supported(SourceFormat),
    /// A recognized image the proxy doesn't handle, such as AVIF or SVG, which redirects (AC-S15).
    Unsupported,
    /// Not a recognized image (AC-S16).
    Unknown,
}

const HEIF_BRANDS: [&[u8; 4]; 10] = [
    b"avif", b"avis", b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1",
];

/// Identifies a source by its leading bytes. The upstream `Content-Type` is consulted only to
/// recognize SVG (spec §4.3).
pub fn sniff(bytes: &[u8], upstream_content_type: Option<&str>) -> Sniffed {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Sniffed::Supported(SourceFormat::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Sniffed::Supported(SourceFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Sniffed::Supported(SourceFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Sniffed::Supported(SourceFormat::Webp);
    }

    let heif = bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && HEIF_BRANDS.iter().any(|b| &bytes[8..12] == *b);
    let bmp = bytes.starts_with(b"BM");
    let tiff = bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*");
    let ico = bytes.starts_with(&[0, 0, 1, 0]);
    if heif || bmp || tiff || ico || is_svg(bytes, upstream_content_type) {
        return Sniffed::Unsupported;
    }
    Sniffed::Unknown
}

fn is_svg(bytes: &[u8], upstream_content_type: Option<&str>) -> bool {
    let declared = upstream_content_type.is_some_and(|ct| {
        ct.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("image/svg+xml")
    });
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = body.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(body.len());
    let body = &body[start..];
    declared || body.starts_with(b"<svg") || body.starts_with(b"<?xml")
}

/// Whether the source has more than one frame: an animated GIF, animated WebP, or APNG.
pub fn is_animated(bytes: &[u8], format: SourceFormat) -> bool {
    match format {
        SourceFormat::Gif => gif_has_two_frames(bytes),
        SourceFormat::Webp => bytes.len() > 20 && &bytes[12..16] == b"VP8X" && bytes[20] & 0x02 != 0,
        SourceFormat::Png => png_has_actl(bytes),
        SourceFormat::Jpeg => false,
    }
}

/// Walks GIF blocks until a second image descriptor appears, without decoding any pixels.
fn gif_has_two_frames(bytes: &[u8]) -> bool {
    fn color_table_len(flags: u8) -> usize {
        if flags & 0x80 == 0 {
            0
        } else {
            3 * (1 << ((flags & 0x07) + 1))
        }
    }
    fn skip_sub_blocks(bytes: &[u8], mut pos: usize) -> Option<usize> {
        loop {
            let len = usize::from(*bytes.get(pos)?);
            pos += 1;
            if len == 0 {
                return Some(pos);
            }
            pos += len;
        }
    }

    let Some(&screen_flags) = bytes.get(10) else {
        return false;
    };
    let mut pos = 13 + color_table_len(screen_flags);
    let mut frames = 0;
    loop {
        match bytes.get(pos) {
            Some(0x2C) => {
                frames += 1;
                if frames >= 2 {
                    return true;
                }
                let Some(&image_flags) = bytes.get(pos + 9) else {
                    return false;
                };
                // Descriptor (10 bytes), local color table, LZW minimum code size (1 byte), data.
                pos += 10 + color_table_len(image_flags) + 1;
                match skip_sub_blocks(bytes, pos) {
                    Some(next) => pos = next,
                    None => return false,
                }
            }
            Some(0x21) => match skip_sub_blocks(bytes, pos + 2) {
                Some(next) => pos = next,
                None => return false,
            },
            _ => return false,
        }
    }
}

/// Whether a PNG declares animation (`acTL`) before its first image data chunk.
fn png_has_actl(bytes: &[u8]) -> bool {
    let mut pos = 8;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        match &bytes[pos + 4..pos + 8] {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => pos += 12 + len,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;

    // AC-S14: PNG, JPEG, GIF, and WebP are supported.
    #[test]
    fn supported_formats_are_recognized_ac_s14() {
        let image = fixtures::solid(4, 4, [10, 20, 30, 255]);
        assert_eq!(
            sniff(&fixtures::png(&image), None),
            Sniffed::Supported(SourceFormat::Png)
        );
        assert_eq!(
            sniff(&fixtures::jpeg(&image, 90), None),
            Sniffed::Supported(SourceFormat::Jpeg)
        );
        assert_eq!(
            sniff(&fixtures::gif(std::slice::from_ref(&image)), None),
            Sniffed::Supported(SourceFormat::Gif)
        );
        assert_eq!(
            sniff(&fixtures::webp(&image), None),
            Sniffed::Supported(SourceFormat::Webp)
        );
    }

    // AC-S15: recognized but unsupported formats, including SVG by header or body.
    #[test]
    fn unsupported_formats_are_recognized_ac_s15() {
        let mut avif = vec![0, 0, 0, 0x1c];
        avif.extend_from_slice(b"ftypavif\0\0\0\0");
        assert_eq!(sniff(&avif, None), Sniffed::Unsupported);
        assert_eq!(sniff(b"BM\0\0\0\0", None), Sniffed::Unsupported);
        assert_eq!(sniff(b"II*\0\x08\0", None), Sniffed::Unsupported);
        assert_eq!(sniff(b"MM\0*\0\x08", None), Sniffed::Unsupported);
        assert_eq!(sniff(&[0, 0, 1, 0, 1, 0], None), Sniffed::Unsupported);
        assert_eq!(
            sniff(b"\xEF\xBB\xBF  <svg xmlns='http://www.w3.org/2000/svg'/>", None),
            Sniffed::Unsupported
        );
        assert_eq!(sniff(b"<?xml version='1.0'?><svg/>", None), Sniffed::Unsupported);
        assert_eq!(
            sniff(b"whatever", Some("image/SVG+xml; charset=utf-8")),
            Sniffed::Unsupported
        );
    }

    // AC-S16: anything else is not an image.
    #[test]
    fn other_bodies_are_unknown_ac_s16() {
        assert_eq!(
            sniff(b"<!doctype html><html></html>", Some("text/html")),
            Sniffed::Unknown
        );
        assert_eq!(sniff(b"", None), Sniffed::Unknown);
        assert_eq!(sniff(b"<!doctype html>", Some("image/png")), Sniffed::Unknown);
    }

    #[test]
    fn magic_bytes_win_over_a_wrong_content_type() {
        let png = fixtures::png(&fixtures::solid(2, 2, [0, 0, 0, 255]));
        assert_eq!(
            sniff(&png, Some("image/svg+xml")),
            Sniffed::Supported(SourceFormat::Png)
        );
    }

    #[test]
    fn detects_animated_gif() {
        let frame = fixtures::solid(4, 4, [255, 0, 0, 255]);
        let other = fixtures::solid(4, 4, [0, 0, 255, 255]);
        assert!(is_animated(&fixtures::gif(&[frame.clone(), other]), SourceFormat::Gif));
        assert!(!is_animated(&fixtures::gif(&[frame]), SourceFormat::Gif));
    }

    #[test]
    fn detects_apng() {
        let image = fixtures::solid(4, 4, [255, 0, 0, 255]);
        assert!(is_animated(&fixtures::apng(&image), SourceFormat::Png));
        assert!(!is_animated(&fixtures::png(&image), SourceFormat::Png));
    }

    #[test]
    fn detects_animated_webp() {
        assert!(is_animated(&fixtures::animated_webp_header(), SourceFormat::Webp));
        let still = fixtures::webp(&fixtures::solid(4, 4, [255, 0, 0, 255]));
        assert!(!is_animated(&still, SourceFormat::Webp));
    }
}

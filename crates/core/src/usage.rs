//! The plain-text usage summary served at `/` and with path errors (AC-U1, AC-U2).

/// The 404 body for a path with no source (AC-U2).
pub const NO_SOURCE: &str = "no source URL; request /{options}/{source}, for example /r=16/https://example.com/image.png. GET / lists the options.";

/// The usage page for a deployment at `origin` (AC-U1).
pub fn usage_text(origin: &str) -> String {
    format!(
        "image-proxy

Request {origin}/{{options}}/{{source}}
  options → comma-separated key=value pairs, or _ for none
  source  → an https:// URL from this deployment's allowed sources

Example: {origin}/r=16,w=800/https://example.com/image.png

Options (short or long key):
  w, width        1-4096          output width in CSS pixels
  h, height       1-4096          output height in CSS pixels
  fit             contain | cover | fill  (default contain)
  filter          lanczos3 | mitchell | catmull-rom | bilinear | hamming | gaussian | box | nearest  (default lanczos3)
  dpr             1-4             device pixel ratio; multiplies w, h and a pixel r
  r, radius       0-4096 or 0p-50p   corner radius in CSS pixels, or percent of the shorter side
  bg, background  fff or 1a2b3c   flatten onto this color
  f, format       auto | png | jpeg | webp  (default auto)
  q, quality      1-100           JPEG quality (default 85)
  v, version      token           cache-busting token
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // AC-U1: the usage text lists every option in spec §3.3.
    #[test]
    fn usage_lists_every_option_ac_u1() {
        let text = usage_text("https://proxy.example");
        for key in [
            "width",
            "height",
            "fit",
            "filter",
            "dpr",
            "radius",
            "background",
            "format",
            "quality",
            "version",
        ] {
            assert!(text.contains(key), "usage is missing {key}");
        }
        assert!(text.contains("https://proxy.example/r=16,w=800/"));
    }
}

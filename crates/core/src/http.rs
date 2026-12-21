//! Platform-neutral HTTP responses, their headers, and conditional requests (spec §6, §7).

use crate::error::ProxyError;

/// An HTTP response the platform sends as-is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// The first value of a header, matched case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn set_header(&mut self, name: &str, value: impl Into<String>) {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value.into()));
    }
}

/// `Cache-Control` for a successful image (spec §6.1).
pub const IMAGE_CACHE_CONTROL: &str = "public, max-age=86400, stale-while-revalidate=604800";
/// `Cache-Control` for a redirect to an untransformable source (spec §7).
pub const REDIRECT_CACHE_CONTROL: &str = "public, max-age=3600";
/// `Cache-Control` for the usage page.
pub const USAGE_CACHE_CONTROL: &str = "public, max-age=3600";

fn header(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

/// A strong `ETag` derived from the body bytes (AC-R2).
pub fn etag(body: &[u8]) -> String {
    format!("\"{:016x}\"", xxhash_rust::xxh3::xxh3_64(body))
}

/// A 200 image response with every header in spec §6.1 except `X-Cache`, which depends on how
/// the response was obtained.
pub fn image_response(body: Vec<u8>, content_type: &str) -> Response {
    Response {
        status: 200,
        headers: vec![
            header("Content-Type", content_type),
            header("Content-Length", &body.len().to_string()),
            header("Cache-Control", IMAGE_CACHE_CONTROL),
            header("ETag", &etag(&body)),
            header("X-Content-Type-Options", "nosniff"),
            header("Content-Security-Policy", "default-src 'none'; sandbox"),
            header("Access-Control-Allow-Origin", "*"),
            header("Cross-Origin-Resource-Policy", "cross-origin"),
        ],
        body,
    }
}

fn text_response(status: u16, body: String, cache_control: &str) -> Response {
    Response {
        status,
        headers: vec![
            header("Content-Type", "text/plain; charset=utf-8"),
            header("Content-Length", &body.len().to_string()),
            header("Cache-Control", cache_control),
            header("X-Content-Type-Options", "nosniff"),
            header("Access-Control-Allow-Origin", "*"),
        ],
        body: body.into_bytes(),
    }
}

/// The usage page (AC-U1).
pub fn usage_response(text: String) -> Response {
    text_response(200, text, USAGE_CACHE_CONTROL)
}

/// The response for a failed request (spec §7, AC-E3).
pub fn error_response(error: &ProxyError) -> Response {
    let mut message = error.message();
    message.push('\n');
    match error {
        ProxyError::RedirectToSource(url) => {
            let mut response = text_response(302, message, REDIRECT_CACHE_CONTROL);
            response.set_header("Location", url.as_str());
            response
        }
        ProxyError::MethodNotAllowed => {
            let mut response = text_response(405, message, "no-store");
            response.set_header("Allow", "GET, HEAD");
            response
        }
        other => text_response(other.status(), message, "no-store"),
    }
}

/// Whether an `If-None-Match` header matches the `ETag`, using weak comparison (AC-R8).
pub fn if_none_match_matches(if_none_match: &str, etag: &str) -> bool {
    let strip_weak = |tag: &str| tag.strip_prefix("W/").unwrap_or(tag).to_string();
    let etag = strip_weak(etag);
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|tag| tag == "*" || strip_weak(tag) == etag)
}

/// A 304 for a matching conditional request: `ETag` and `Cache-Control`, no body (AC-R8).
pub fn not_modified(full: &Response) -> Response {
    let keep = ["ETag", "Cache-Control", "X-Cache"];
    Response {
        status: 304,
        headers: full
            .headers
            .iter()
            .filter(|(k, _)| keep.iter().any(|h| k.eq_ignore_ascii_case(h)))
            .cloned()
            .collect(),
        body: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_is_strong_and_quoted() {
        let tag = etag(b"abc");
        assert!(tag.starts_with('"') && tag.ends_with('"') && !tag.starts_with("W/"));
        assert_eq!(tag.len(), 18);
    }

    #[test]
    fn if_none_match_handles_lists_weak_tags_and_star() {
        let tag = etag(b"abc");
        assert!(if_none_match_matches(&tag, &tag));
        assert!(if_none_match_matches(&format!("\"nope\", W/{tag}"), &tag));
        assert!(if_none_match_matches("*", &tag));
        assert!(!if_none_match_matches("\"nope\"", &tag));
    }
}

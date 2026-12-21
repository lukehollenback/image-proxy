//! Every way a request can fail, mapped to the statuses in spec §7.

use url::Url;

/// A failed request. Each variant maps to one row of the table in spec §7.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyError {
    /// 302 to the source, because it is a valid image the proxy cannot transform (spec §7, D8).
    RedirectToSource(Url),
    /// 400 → malformed options or source URL (spec §3).
    BadRequest(String),
    /// 403 → the source is not allowed (spec §4.1).
    Forbidden(String),
    /// 404 → no source in the path, or the upstream returned 404 (AC-U2, AC-S10).
    NotFound(String),
    /// 405 → a method other than GET or HEAD (AC-R10).
    MethodNotAllowed,
    /// 410 → the upstream returned 410 (AC-S10).
    Gone,
    /// 422 → the source is too large, not an image, or corrupt (spec §4.3).
    Unprocessable(String),
    /// 500 → the deployment is misconfigured (spec §2.3).
    Misconfigured(String),
    /// 502 → upstream failure or too many redirects (spec §4.2).
    BadGateway(String),
    /// 504 → the upstream exchange took too long (AC-S12).
    GatewayTimeout,
}

impl ProxyError {
    /// The HTTP status this error is served with.
    pub fn status(&self) -> u16 {
        match self {
            Self::RedirectToSource(_) => 302,
            Self::BadRequest(_) => 400,
            Self::Forbidden(_) => 403,
            Self::NotFound(_) => 404,
            Self::MethodNotAllowed => 405,
            Self::Gone => 410,
            Self::Unprocessable(_) => 422,
            Self::Misconfigured(_) => 500,
            Self::BadGateway(_) => 502,
            Self::GatewayTimeout => 504,
        }
    }

    /// The one-line plain-text body for this error.
    pub fn message(&self) -> String {
        match self {
            Self::RedirectToSource(url) => {
                format!(
                    "this image can't be transformed; see the original at {}",
                    excerpt(url.as_str())
                )
            }
            Self::BadRequest(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Unprocessable(m)
            | Self::Misconfigured(m)
            | Self::BadGateway(m) => m.clone(),
            Self::MethodNotAllowed => "only GET and HEAD are allowed".to_string(),
            Self::Gone => "the source image is gone (upstream returned 410)".to_string(),
            Self::GatewayTimeout => "the source took longer than 10 seconds to respond".to_string(),
        }
    }
}

/// The most characters of request input an error message may quote.
///
/// The longest echo of input in any body is this plus the ellipsis, which keeps every error body far
/// under the 200-character cap, so the proxy cannot serve attacker-chosen text (AC-E4).
const MAX_EXCERPT_CHARS: usize = 64;

/// Quotes request input for an error message, truncated so error bodies never echo much input (AC-E4).
pub(crate) fn excerpt(input: &str) -> String {
    let mut chars = input.chars();
    let head: String = chars.by_ref().take(MAX_EXCERPT_CHARS).collect();
    if chars.next().is_some() {
        format!("`{head}…`")
    } else {
        format!("`{head}`")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // AC-E4: quoted input is capped well under 200 characters.
    #[test]
    fn excerpt_truncates_long_input_ac_e4() {
        let long = "x".repeat(10_000);
        let quoted = excerpt(&long);
        assert!(quoted.chars().count() <= MAX_EXCERPT_CHARS + 3);
        assert!(quoted.ends_with("…`"));
    }

    #[test]
    fn excerpt_keeps_short_input_whole() {
        assert_eq!(excerpt("w"), "`w`");
    }
}

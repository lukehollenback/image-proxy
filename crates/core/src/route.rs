//! Splitting a request URL into options and source URL (spec §3.1, §3.2).

use percent_encoding::percent_decode_str;
use url::Url;

use crate::error::{ProxyError, excerpt};
use crate::options::Options;

/// What a request path asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// `/` → the usage text (AC-U1).
    Usage,
    /// `/{options}/{source}` → a proxied image.
    Proxy { options: Options, source: Url },
}

/// Parses a request URL into a route (spec §3.1).
///
/// A path with an options segment but no source is a 404 that carries the usage text (AC-U2).
pub fn parse_route(request: &Url) -> Result<Route, ProxyError> {
    let path = request.path();
    if path == "/" {
        return Ok(Route::Usage);
    }
    let rest = path.strip_prefix('/').unwrap_or(path);
    let (segment, raw_source) = match rest.split_once('/') {
        Some((segment, source)) if !source.is_empty() => (segment, source),
        _ => return Err(ProxyError::NotFound(crate::usage::NO_SOURCE.to_string())),
    };

    let options = Options::parse(segment)?;
    let source = parse_source(raw_source, request.query())?;
    Ok(Route::Proxy { options, source })
}

/// Turns the raw source part of the path, plus the request's query string, into a source URL
/// (spec §3.2).
fn parse_source(raw: &str, query: Option<&str>) -> Result<Url, ProxyError> {
    let lower = raw.to_ascii_lowercase();

    let text = if lower.starts_with("https%3a") {
        // AC-U6: a percent-encoded source owns its query, so a request query is ambiguous.
        if query.is_some() {
            return Err(ProxyError::BadRequest(
                "a percent-encoded source can't be combined with a query string; encode the query into the source"
                    .to_string(),
            ));
        }
        let decoded = percent_decode_str(raw)
            .decode_utf8()
            .map_err(|_| ProxyError::BadRequest("the percent-encoded source is not valid UTF-8".to_string()))?;
        if !decoded.to_ascii_lowercase().starts_with("https://") {
            return Err(only_https());
        }
        decoded.into_owned()
    } else {
        let repaired = if lower.starts_with("https://") {
            // AC-U4: used as written.
            raw.to_string()
        } else if lower.starts_with("https:/") {
            // AC-U5: some intermediaries collapse `//` in paths.
            format!("https://{}", &raw["https:/".len()..])
        } else {
            return Err(only_https());
        };
        // AC-U3: the request's query string belongs to the source.
        match query {
            Some(q) => format!("{repaired}?{q}"),
            None => repaired,
        }
    };

    let url = Url::parse(&text)
        .map_err(|e| ProxyError::BadRequest(format!("the source URL {} could not be parsed: {e}", excerpt(&text))))?;
    validate_source_url(&url)?;
    Ok(url)
}

fn only_https() -> ProxyError {
    ProxyError::BadRequest("only https:// source URLs are accepted".to_string())
}

/// Checks the rules in spec §3.2 that apply to every source URL, including redirect targets (AC-S8).
pub fn validate_source_url(url: &Url) -> Result<(), ProxyError> {
    if url.scheme() != "https" {
        return Err(only_https());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ProxyError::BadRequest(
            "source URLs can't contain a username or password".to_string(),
        ));
    }
    if url.port().is_some() {
        return Err(ProxyError::BadRequest(
            "source URLs can't use a port other than 443".to_string(),
        ));
    }
    if url.host().is_none() {
        return Err(ProxyError::BadRequest("the source URL has no host".to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(path_and_query: &str) -> Result<Route, ProxyError> {
        parse_route(&Url::parse(&format!("https://proxy.example{path_and_query}")).unwrap())
    }

    fn source(path_and_query: &str) -> String {
        match route(path_and_query) {
            Ok(Route::Proxy { source, .. }) => source.to_string(),
            other => panic!("{path_and_query} should route to a source, got {other:?}"),
        }
    }

    fn status(path_and_query: &str) -> u16 {
        route(path_and_query).expect_err(path_and_query).status()
    }

    // AC-U1: the root is the usage page.
    #[test]
    fn root_is_usage_ac_u1() {
        assert_eq!(route("/").unwrap(), Route::Usage);
    }

    // AC-U2: an options segment without a source is a 404 with usage text.
    #[test]
    fn options_without_source_is_not_found_ac_u2() {
        for path in ["/r=16", "/r=16/"] {
            let error = route(path).unwrap_err();
            assert_eq!(error.status(), 404);
            assert!(error.message().contains("/{options}/{source}"), "{}", error.message());
        }
    }

    // AC-U3: the request's query string belongs to the source.
    #[test]
    fn query_string_belongs_to_source_ac_u3() {
        assert_eq!(
            source("/r=16/https://avatars.githubusercontent.com/u/1?v=4"),
            "https://avatars.githubusercontent.com/u/1?v=4"
        );
    }

    // AC-U4: a raw https source is used as written.
    #[test]
    fn raw_https_source_is_used_as_written_ac_u4() {
        assert_eq!(
            source("/_/https://example.com/a%20b.png"),
            "https://example.com/a%20b.png"
        );
    }

    // AC-U5: a collapsed `https:/` is repaired.
    #[test]
    fn collapsed_scheme_slashes_are_repaired_ac_u5() {
        assert_eq!(source("/_/https:/example.com/a.png"), "https://example.com/a.png");
    }

    // AC-U6: a percent-encoded source is decoded once, and can't also carry a query.
    #[test]
    fn percent_encoded_source_is_decoded_once_ac_u6() {
        assert_eq!(
            source("/_/https%3A%2F%2Fexample.com%2Fa.png%3Fv%3D1"),
            "https://example.com/a.png?v=1"
        );
        assert_eq!(
            source("/_/HTTPS%3a%2f%2fexample.com%2Fa%2520b.png"),
            "https://example.com/a%20b.png"
        );
        assert_eq!(status("/_/https%3A%2F%2Fexample.com%2Fa.png?v=1"), 400);
        assert_eq!(status("/_/https%3A%2Fexample.com%2Fa.png"), 400);
    }

    // AC-U7: only https sources.
    #[test]
    fn non_https_sources_are_rejected_ac_u7() {
        for path in [
            "/_/http://example.com/a.png",
            "/_/ftp://example.com/a.png",
            "/_/http%3A%2F%2Fexample.com",
        ] {
            let error = route(path).unwrap_err();
            assert_eq!(error.status(), 400, "{path}");
            assert!(error.message().contains("https"), "{path}");
        }
    }

    // AC-U8: no user info and no port other than 443.
    #[test]
    fn userinfo_and_ports_are_rejected_ac_u8() {
        assert_eq!(status("/_/https://user:pass@example.com/a.png"), 400);
        assert_eq!(status("/_/https://user@example.com/a.png"), 400);
        assert_eq!(status("/_/https://example.com:8443/a.png"), 400);
        assert_eq!(source("/_/https://example.com:443/a.png"), "https://example.com/a.png");
    }

    // AC-U9: an unparseable source.
    #[test]
    fn unparseable_source_is_rejected_ac_u9() {
        assert_eq!(status("/_/not-a-url"), 400);
        assert_eq!(status("/_/https://exa%20mple.com/a.png"), 400);
    }

    #[test]
    fn options_errors_surface_from_routing() {
        assert_eq!(status("/bogus=1/https://example.com/a.png"), 400);
    }

    #[test]
    fn dot_segments_are_resolved_in_the_source() {
        assert_eq!(
            source("/_/https://example.com/a/%2e%2e/b.png"),
            "https://example.com/b.png"
        );
    }
}

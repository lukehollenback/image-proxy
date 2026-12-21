//! The request handler: route → policy → cache → fetch → transform → respond (spec §3–§7).

use url::Url;

use crate::allowlist::{AllowList, ConfigError};
use crate::error::ProxyError;
use crate::fetch::{Fetcher, fetch_source};
use crate::http::{Response, error_response, if_none_match_matches, image_response, not_modified, usage_response};
use crate::options::Options;
use crate::route::{Route, parse_route};
use crate::sniff::{Sniffed, is_animated, sniff};
use crate::transform::transform;
use crate::usage::usage_text;

/// The parts of an incoming request the handler uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRequest {
    pub method: String,
    /// The full request URL, as the client sent it.
    pub url: String,
    pub if_none_match: Option<String>,
}

/// Looks up stored responses by canonical URL (spec §6.2). Lookup failures are the platform's to
/// log; the handler treats them as misses, because the cache only saves work.
#[allow(async_fn_in_trait)]
pub trait ResponseCache {
    async fn get(&self, key: &str) -> Option<Response>;
}

/// What the platform does with a request: send `response`, and store `cache_put` (key and entry)
/// without delaying it (spec §6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub response: Response,
    pub cache_put: Option<(String, CacheEntry)>,
}

/// What a cache miss stores, so the body exists once (AC-R11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheEntry {
    /// The sent response is the 200 itself; the cache stores that same response.
    Sent,
    /// The sent response has no body (`HEAD` or 304); the cache stores this 200 instead.
    Separate(Response),
}

/// Handles one request (spec §3–§7).
pub async fn handle<F: Fetcher, C: ResponseCache>(
    request: &ProxyRequest,
    config: &Result<AllowList, ConfigError>,
    fetcher: &F,
    cache: &C,
) -> Outcome {
    let is_head = request.method.eq_ignore_ascii_case("HEAD");
    let mut outcome = match proxy(request, config, fetcher, cache).await {
        Ok(outcome) => outcome,
        Err(error) => Outcome {
            response: error_response(&error),
            cache_put: None,
        },
    };
    if is_head {
        // AC-R9: HEAD keeps GET's status and headers, including Content-Length, without a body.
        let body = std::mem::take(&mut outcome.response.body);
        if let Some((_, entry @ CacheEntry::Sent)) = &mut outcome.cache_put {
            // AC-R11: the body moves to the cache's entry rather than being copied.
            *entry = CacheEntry::Separate(Response {
                body,
                ..outcome.response.clone()
            });
        }
    }
    outcome
}

async fn proxy<F: Fetcher, C: ResponseCache>(
    request: &ProxyRequest,
    config: &Result<AllowList, ConfigError>,
    fetcher: &F,
    cache: &C,
) -> Result<Outcome, ProxyError> {
    if !(request.method.eq_ignore_ascii_case("GET") || request.method.eq_ignore_ascii_case("HEAD")) {
        return Err(ProxyError::MethodNotAllowed);
    }
    let url = Url::parse(&request.url)
        .map_err(|_| ProxyError::BadRequest("the request URL could not be parsed".to_string()))?;
    let origin = url.origin().ascii_serialization();
    let own_host = url.host_str().unwrap_or_default().to_string();

    let (options, source) = match parse_route(&url)? {
        Route::Usage => {
            return Ok(Outcome {
                response: usage_response(usage_text(&origin)),
                cache_put: None,
            });
        }
        Route::Proxy { options, source } => (options, source),
    };
    // AC-C1, AC-C2: everything but the usage page needs a valid allowlist.
    let allowlist = config.as_ref().map_err(ConfigError::to_proxy_error)?;
    allowlist.check(&source, &own_host)?;

    let key = format!("{origin}/{}/{source}", options.canonical());
    if let Some(mut cached) = cache.get(&key).await {
        // AC-R3: a hit never fetches.
        cached.set_header("X-Cache", "HIT");
        return Ok(Outcome {
            response: conditional(cached, request),
            cache_put: None,
        });
    }

    let mut response = build(fetcher, &source, &options, allowlist, &own_host, &origin).await?;
    response.set_header("X-Cache", "MISS");
    // AC-R8, AC-R11: a 304 has no body, so the cache gets the 200 it came from.
    let (response, entry) = if etag_matches(&response, request) {
        (not_modified(&response), CacheEntry::Separate(response))
    } else {
        (response, CacheEntry::Sent)
    };
    Ok(Outcome {
        response,
        cache_put: Some((key, entry)),
    })
}

/// Fetches, validates, and transforms or passes through the source (spec §4.2–§5.6).
async fn build<F: Fetcher>(
    fetcher: &F,
    source: &Url,
    options: &Options,
    allowlist: &AllowList,
    own_host: &str,
    origin: &str,
) -> Result<Response, ProxyError> {
    let fetched = fetch_source(fetcher, source, allowlist, own_host, origin).await?;
    let format = match sniff(&fetched.bytes, fetched.content_type.as_deref()) {
        Sniffed::Supported(format) => format,
        // AC-S15, AC-E2: a valid image the proxy can't handle goes to the original.
        Sniffed::Unsupported => return Err(ProxyError::RedirectToSource(fetched.url)),
        Sniffed::Unknown => {
            return Err(ProxyError::Unprocessable(
                "the source is not a supported image".to_string(),
            ));
        }
    };
    if !options.has_transforms() {
        // AC-T24, AC-T25: passthrough returns the source bytes unchanged.
        return Ok(image_response(fetched.bytes, format.content_type()));
    }
    if is_animated(&fetched.bytes, format) {
        // AC-E1: animated sources aren't transformed (D8).
        return Err(ProxyError::RedirectToSource(fetched.url));
    }
    let encoded = transform(fetched.bytes, format, options)?;
    Ok(image_response(encoded.bytes, encoded.content_type))
}

fn etag_matches(response: &Response, request: &ProxyRequest) -> bool {
    match (&request.if_none_match, response.header("ETag")) {
        (Some(if_none_match), Some(etag)) => if_none_match_matches(if_none_match, etag),
        _ => false,
    }
}

fn conditional(response: Response, request: &ProxyRequest) -> Response {
    if etag_matches(&response, request) {
        not_modified(&response)
    } else {
        response
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;
    use crate::fetch::{Body, FetchError, MAX_SOURCE_BYTES, UPSTREAM_ACCEPT, UpstreamResponse};
    use crate::fixtures;

    const ORIGIN: &str = "https://proxy.example";
    const ALLOWED: &str = "img.example,other.example";

    #[derive(Clone)]
    enum Fake {
        Ok {
            bytes: Vec<u8>,
            content_type: Option<&'static str>,
            declared_length: Option<u64>,
        },
        Redirect(&'static str),
        Status(u16),
        Fail(FetchError),
    }

    fn ok(bytes: Vec<u8>) -> Fake {
        Fake::Ok {
            bytes,
            content_type: None,
            declared_length: None,
        }
    }

    struct FakeBody {
        chunks: Vec<Vec<u8>>,
        reads: std::rc::Rc<RefCell<usize>>,
    }

    impl Body for FakeBody {
        async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, FetchError> {
            *self.reads.borrow_mut() += 1;
            Ok(if self.chunks.is_empty() {
                None
            } else {
                Some(self.chunks.remove(0))
            })
        }
    }

    /// A URL fetched upstream and the headers sent with it.
    type RecordedRequest = (String, Vec<(String, String)>);

    #[derive(Default)]
    struct FakeFetcher {
        responses: HashMap<String, Fake>,
        requests: RefCell<Vec<RecordedRequest>>,
        body_reads: std::rc::Rc<RefCell<usize>>,
    }

    impl FakeFetcher {
        fn with(mut self, url: &str, fake: Fake) -> Self {
            self.responses.insert(url.to_string(), fake);
            self
        }
    }

    impl Fetcher for FakeFetcher {
        type Body = FakeBody;
        async fn fetch(&self, url: &Url, headers: &[(&str, &str)]) -> Result<UpstreamResponse<FakeBody>, FetchError> {
            let recorded = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            self.requests.borrow_mut().push((url.to_string(), recorded));
            let body = |chunks| FakeBody {
                chunks,
                reads: self.body_reads.clone(),
            };
            let response = |status, location: Option<&str>| UpstreamResponse {
                status,
                location: location.map(str::to_string),
                content_type: None,
                content_length: None,
                body: body(Vec::new()),
            };
            match self.responses.get(url.as_str()).cloned().unwrap_or(Fake::Status(404)) {
                Fake::Ok {
                    bytes,
                    content_type,
                    declared_length,
                } => Ok(UpstreamResponse {
                    status: 200,
                    location: None,
                    content_type: content_type.map(str::to_string),
                    content_length: declared_length.or(Some(bytes.len() as u64)),
                    body: body(bytes.chunks(64 * 1024).map(<[u8]>::to_vec).collect()),
                }),
                Fake::Redirect(location) => Ok(response(302, Some(location))),
                Fake::Status(status) => Ok(response(status, None)),
                Fake::Fail(error) => Err(error),
            }
        }
    }

    /// The response a cache entry stands for.
    fn stored<'a>(outcome: &'a Outcome, entry: &'a CacheEntry) -> &'a Response {
        match entry {
            CacheEntry::Sent => &outcome.response,
            CacheEntry::Separate(response) => response,
        }
    }

    #[derive(Default)]
    struct FakeCache(RefCell<HashMap<String, Response>>);

    impl FakeCache {
        fn store(&self, outcome: &Outcome) {
            if let Some((key, entry)) = &outcome.cache_put {
                self.0.borrow_mut().insert(key.clone(), stored(outcome, entry).clone());
            }
        }
    }

    impl ResponseCache for FakeCache {
        async fn get(&self, key: &str) -> Option<Response> {
            self.0.borrow().get(key).cloned()
        }
    }

    fn request(method: &str, path: &str, if_none_match: Option<&str>) -> ProxyRequest {
        ProxyRequest {
            method: method.to_string(),
            url: format!("{ORIGIN}{path}"),
            if_none_match: if_none_match.map(str::to_string),
        }
    }

    fn run_with(config: Option<&str>, fetcher: &FakeFetcher, cache: &FakeCache, request: &ProxyRequest) -> Outcome {
        let config = AllowList::parse(config);
        pollster::block_on(handle(request, &config, fetcher, cache))
    }

    fn get(fetcher: &FakeFetcher, path: &str) -> Outcome {
        run_with(
            Some(ALLOWED),
            fetcher,
            &FakeCache::default(),
            &request("GET", path, None),
        )
    }

    fn png_fetcher(url: &str) -> FakeFetcher {
        FakeFetcher::default().with(url, ok(fixtures::png(&fixtures::photo(40, 20))))
    }

    fn body_text(response: &Response) -> String {
        String::from_utf8(response.body.clone()).unwrap()
    }

    // AC-U1: the usage page works even without configuration.
    #[test]
    fn root_serves_usage_without_config_ac_u1() {
        let outcome = run_with(
            None,
            &FakeFetcher::default(),
            &FakeCache::default(),
            &request("GET", "/", None),
        );
        assert_eq!(outcome.response.status, 200);
        assert!(body_text(&outcome.response).contains("https://proxy.example/r=16,w=800/"));
    }

    // AC-U2
    #[test]
    fn missing_source_is_not_found_ac_u2() {
        assert_eq!(get(&FakeFetcher::default(), "/r=16").response.status, 404);
    }

    // AC-C1: without configuration, everything but the usage page is a 500.
    #[test]
    fn missing_config_is_a_server_error_ac_c1() {
        let outcome = run_with(
            None,
            &png_fetcher("https://img.example/a.png"),
            &FakeCache::default(),
            &request("GET", "/r=16/https://img.example/a.png", None),
        );
        assert_eq!(outcome.response.status, 500);
        assert!(body_text(&outcome.response).contains("ALLOWED_SOURCES"));
    }

    // AC-C2: a malformed entry is quoted in the 500.
    #[test]
    fn malformed_config_is_a_server_error_ac_c2() {
        let outcome = run_with(
            Some("img.example,https://bad.example"),
            &png_fetcher("https://img.example/a.png"),
            &FakeCache::default(),
            &request("GET", "/r=16/https://img.example/a.png", None),
        );
        assert_eq!(outcome.response.status, 500);
        assert!(body_text(&outcome.response).contains("https://bad.example"));
    }

    // AC-S1: a disallowed source is a 403 and is never fetched.
    #[test]
    fn disallowed_source_is_forbidden_and_not_fetched_ac_s1() {
        let fetcher = png_fetcher("https://evil.example/a.png");
        assert_eq!(get(&fetcher, "/r=16/https://evil.example/a.png").response.status, 403);
        assert!(fetcher.requests.borrow().is_empty());
    }

    // AC-S5: the proxy's own host is never fetched.
    #[test]
    fn own_host_is_forbidden_ac_s5() {
        let fetcher = FakeFetcher::default();
        let outcome = run_with(
            Some("*.example,proxy.example"),
            &fetcher,
            &FakeCache::default(),
            &request("GET", "/_/https://proxy.example/_/https://img.example/a.png", None),
        );
        assert_eq!(outcome.response.status, 403);
        assert!(fetcher.requests.borrow().is_empty());
    }

    // AC-S7: only User-Agent and Accept go upstream.
    #[test]
    fn only_fixed_headers_go_upstream_ac_s7() {
        let fetcher = png_fetcher("https://img.example/a.png");
        get(&fetcher, "/r=4/https://img.example/a.png");
        let requests = fetcher.requests.borrow();
        let (_, headers) = &requests[0];
        assert_eq!(
            headers,
            &vec![
                (
                    "User-Agent".to_string(),
                    "image-proxy (+https://proxy.example)".to_string()
                ),
                ("Accept".to_string(), UPSTREAM_ACCEPT.to_string()),
            ]
        );
    }

    // AC-S8: redirects are followed and every target is re-checked.
    #[test]
    fn redirects_are_rechecked_ac_s8() {
        let png = fixtures::png(&fixtures::photo(8, 8));
        let fetcher = FakeFetcher::default()
            .with(
                "https://img.example/a.png",
                Fake::Redirect("https://other.example/b.png"),
            )
            .with("https://other.example/b.png", Fake::Redirect("/c.png"))
            .with("https://other.example/c.png", ok(png));
        assert_eq!(get(&fetcher, "/r=4/https://img.example/a.png").response.status, 200);

        let to_evil = FakeFetcher::default().with("https://img.example/a.png", Fake::Redirect("https://evil.example/"));
        assert_eq!(get(&to_evil, "/r=4/https://img.example/a.png").response.status, 403);

        let to_http = FakeFetcher::default().with("https://img.example/a.png", Fake::Redirect("http://img.example/b"));
        assert_eq!(get(&to_http, "/r=4/https://img.example/a.png").response.status, 400);
    }

    // AC-S9: a fourth redirect is a 502.
    #[test]
    fn too_many_redirects_is_bad_gateway_ac_s9() {
        let png = fixtures::png(&fixtures::photo(8, 8));
        let chain = |last: Fake| {
            FakeFetcher::default()
                .with("https://img.example/0", Fake::Redirect("/1"))
                .with("https://img.example/1", Fake::Redirect("/2"))
                .with("https://img.example/2", Fake::Redirect("/3"))
                .with("https://img.example/3", last)
                .with("https://img.example/4", ok(png.clone()))
        };
        assert_eq!(
            get(&chain(ok(png.clone())), "/_/https://img.example/0").response.status,
            200
        );
        assert_eq!(
            get(&chain(Fake::Redirect("/4")), "/_/https://img.example/0")
                .response
                .status,
            502
        );
    }

    // AC-S10: upstream 404 and 410 pass through.
    #[test]
    fn upstream_not_found_and_gone_pass_through_ac_s10() {
        for status in [404, 410] {
            let fetcher = FakeFetcher::default().with("https://img.example/a.png", Fake::Status(status));
            assert_eq!(get(&fetcher, "/_/https://img.example/a.png").response.status, status);
        }
    }

    // AC-S11: other statuses and network failures are 502.
    #[test]
    fn upstream_failures_are_bad_gateway_ac_s11() {
        for fake in [
            Fake::Status(500),
            Fake::Status(403),
            Fake::Status(206),
            Fake::Fail(FetchError::Network("reset".into())),
        ] {
            let fetcher = FakeFetcher::default().with("https://img.example/a.png", fake);
            assert_eq!(get(&fetcher, "/_/https://img.example/a.png").response.status, 502);
        }
    }

    // AC-S12: a timeout is a 504.
    #[test]
    fn upstream_timeout_is_gateway_timeout_ac_s12() {
        let fetcher = FakeFetcher::default().with("https://img.example/a.png", Fake::Fail(FetchError::Timeout));
        assert_eq!(get(&fetcher, "/_/https://img.example/a.png").response.status, 504);
    }

    // AC-S13: an oversize body is a 422, and a declared one is never read.
    #[test]
    fn oversize_body_is_unprocessable_ac_s13() {
        let declared = FakeFetcher::default().with(
            "https://img.example/a.png",
            Fake::Ok {
                bytes: vec![0; 10],
                content_type: None,
                declared_length: Some(MAX_SOURCE_BYTES + 1),
            },
        );
        assert_eq!(get(&declared, "/_/https://img.example/a.png").response.status, 422);
        assert_eq!(*declared.body_reads.borrow(), 0);

        let undeclared = FakeFetcher::default().with(
            "https://img.example/a.png",
            Fake::Ok {
                bytes: vec![0; MAX_SOURCE_BYTES as usize + 1],
                content_type: None,
                declared_length: Some(0),
            },
        );
        assert_eq!(get(&undeclared, "/_/https://img.example/a.png").response.status, 422);
    }

    // AC-S15, AC-E2: unsupported formats redirect to the final source URL.
    #[test]
    fn unsupported_format_redirects_to_final_url_ac_s15_ac_e2() {
        let fetcher = FakeFetcher::default()
            .with("https://img.example/a.svg", Fake::Redirect("https://img.example/b.svg"))
            .with(
                "https://img.example/b.svg",
                Fake::Ok {
                    bytes: b"<svg/>".to_vec(),
                    content_type: Some("image/svg+xml"),
                    declared_length: None,
                },
            );
        let outcome = get(&fetcher, "/r=16/https://img.example/a.svg");
        assert_eq!(outcome.response.status, 302);
        assert_eq!(outcome.response.header("Location"), Some("https://img.example/b.svg"));
        assert!(outcome.cache_put.is_none());
    }

    // AC-S16: a non-image is a 422.
    #[test]
    fn non_image_is_unprocessable_ac_s16() {
        let fetcher = FakeFetcher::default().with(
            "https://img.example/a.png",
            Fake::Ok {
                bytes: b"<!doctype html>".to_vec(),
                content_type: Some("text/html"),
                declared_length: None,
            },
        );
        let outcome = get(&fetcher, "/_/https://img.example/a.png");
        assert_eq!(outcome.response.status, 422);
        assert!(body_text(&outcome.response).contains("not a supported image"));
    }

    // AC-T24: passthrough returns the source bytes unchanged.
    #[test]
    fn passthrough_returns_source_bytes_ac_t24() {
        let png = fixtures::png(&fixtures::photo(8, 8));
        let fetcher = FakeFetcher::default().with("https://img.example/a.png", ok(png.clone()));
        let outcome = get(&fetcher, "/_/https://img.example/a.png");
        assert_eq!(outcome.response.body, png);
        assert_eq!(outcome.response.header("Content-Type"), Some("image/png"));
        let versioned = get(&fetcher, "/v=2/https://img.example/a.png");
        assert_eq!(versioned.response.body, png);
    }

    // AC-T25: an animated GIF passes through unchanged.
    #[test]
    fn animated_gif_passes_through_ac_t25() {
        let gif = fixtures::gif(&[
            fixtures::solid(4, 4, [255, 0, 0, 255]),
            fixtures::solid(4, 4, [0, 0, 255, 255]),
        ]);
        let fetcher = FakeFetcher::default().with("https://img.example/a.gif", ok(gif.clone()));
        let outcome = get(&fetcher, "/_/https://img.example/a.gif");
        assert_eq!(outcome.response.body, gif);
        assert_eq!(outcome.response.header("Content-Type"), Some("image/gif"));
    }

    // AC-E1: an animated GIF with a transform redirects to the source.
    #[test]
    fn animated_gif_with_transform_redirects_ac_e1() {
        let gif = fixtures::gif(&[
            fixtures::solid(4, 4, [255, 0, 0, 255]),
            fixtures::solid(4, 4, [0, 0, 255, 255]),
        ]);
        let fetcher = FakeFetcher::default().with("https://img.example/a.gif", ok(gif));
        let outcome = get(&fetcher, "/r=16/https://img.example/a.gif");
        assert_eq!(outcome.response.status, 302);
        assert_eq!(outcome.response.header("Location"), Some("https://img.example/a.gif"));
        assert_eq!(outcome.response.header("Cache-Control"), Some("public, max-age=3600"));
    }

    // AC-R1: success headers.
    #[test]
    fn success_has_every_header_ac_r1() {
        let outcome = get(
            &png_fetcher("https://img.example/a.png"),
            "/r=4/https://img.example/a.png",
        );
        let r = &outcome.response;
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Content-Type"), Some("image/png"));
        assert_eq!(r.header("Content-Length"), Some(r.body.len().to_string().as_str()));
        assert_eq!(
            r.header("Cache-Control"),
            Some("public, max-age=86400, stale-while-revalidate=604800")
        );
        assert!(r.header("ETag").is_some_and(|t| t.starts_with('"')));
        assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(r.header("Content-Security-Policy"), Some("default-src 'none'; sandbox"));
        assert_eq!(r.header("Access-Control-Allow-Origin"), Some("*"));
        assert_eq!(r.header("Cross-Origin-Resource-Policy"), Some("cross-origin"));
        assert_eq!(r.header("X-Cache"), Some("MISS"));
        assert_eq!(r.header("Set-Cookie"), None);
        assert_eq!(r.header("Vary"), None);
    }

    // AC-R2: same output, same ETag; different output, different ETag.
    #[test]
    fn etag_follows_output_bytes_ac_r2() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let a = get(&fetcher, "/r=4/https://img.example/a.png").response;
        let b = get(&fetcher, "/radius=4/https://img.example/a.png").response;
        let c = get(&fetcher, "/r=5/https://img.example/a.png").response;
        assert_eq!(a.header("ETag"), b.header("ETag"));
        assert_ne!(a.header("ETag"), c.header("ETag"));
    }

    // AC-R3, AC-R4: a miss fetches and stores; a hit is served without fetching.
    #[test]
    fn cache_miss_stores_and_hit_skips_fetch_ac_r3_ac_r4() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let cache = FakeCache::default();
        let req = request("GET", "/r=4/https://img.example/a.png", None);

        let miss = run_with(Some(ALLOWED), &fetcher, &cache, &req);
        assert_eq!(miss.response.header("X-Cache"), Some("MISS"));
        assert_eq!(
            miss.cache_put.as_ref().map(|(k, _)| k.as_str()),
            Some("https://proxy.example/r=4/https://img.example/a.png")
        );
        cache.store(&miss);
        assert_eq!(fetcher.requests.borrow().len(), 1);

        let hit = run_with(Some(ALLOWED), &fetcher, &cache, &req);
        assert_eq!(hit.response.header("X-Cache"), Some("HIT"));
        assert_eq!(hit.response.body, miss.response.body);
        assert!(hit.cache_put.is_none());
        assert_eq!(fetcher.requests.borrow().len(), 1);
    }

    // AC-R5: equivalent URLs share one cache entry.
    #[test]
    fn equivalent_urls_share_a_cache_key_ac_r5() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let keys: Vec<String> = ["/radius=4,w=20/", "/w=20,r=4/", "/r=4,fit=contain,w=20/"]
            .iter()
            .map(|options| {
                get(&fetcher, &format!("{options}https://img.example/a.png"))
                    .cache_put
                    .unwrap()
                    .0
            })
            .collect();
        assert!(keys.iter().all(|k| k == &keys[0]), "{keys:?}");
    }

    // AC-R6: `v` changes the cache key.
    #[test]
    fn version_changes_the_cache_key_ac_r6() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let a = get(&fetcher, "/r=4/https://img.example/a.png").cache_put.unwrap().0;
        let b = get(&fetcher, "/r=4,v=2/https://img.example/a.png").cache_put.unwrap().0;
        assert_ne!(a, b);
    }

    // AC-R7: errors and redirects are never stored.
    #[test]
    fn errors_are_not_stored_ac_r7() {
        let fetcher = FakeFetcher::default().with("https://img.example/a.png", Fake::Status(500));
        assert!(get(&fetcher, "/_/https://img.example/a.png").cache_put.is_none());
        assert!(get(&fetcher, "/bogus=1/https://img.example/a.png").cache_put.is_none());
    }

    // AC-R8: a matching If-None-Match is a 304 on both misses and hits.
    #[test]
    fn matching_etag_is_not_modified_ac_r8() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let cache = FakeCache::default();
        let path = "/r=4/https://img.example/a.png";
        let first = run_with(Some(ALLOWED), &fetcher, &cache, &request("GET", path, None));
        let etag = first.response.header("ETag").unwrap().to_string();

        let miss = run_with(
            Some(ALLOWED),
            &fetcher,
            &FakeCache::default(),
            &request("GET", path, Some(&etag)),
        );
        cache.store(&first);
        let hit = run_with(Some(ALLOWED), &fetcher, &cache, &request("GET", path, Some(&etag)));
        let star = run_with(Some(ALLOWED), &fetcher, &cache, &request("GET", path, Some("*")));
        for response in [&miss.response, &hit.response, &star.response] {
            assert_eq!(response.status, 304);
            assert!(response.body.is_empty());
            assert_eq!(response.header("ETag"), Some(etag.as_str()));
            assert!(response.header("Cache-Control").is_some());
        }
        // A 304 still stores the full response on a miss.
        let (_, entry) = miss.cache_put.as_ref().unwrap();
        assert_eq!(stored(&miss, entry).status, 200);
        let other = run_with(
            Some(ALLOWED),
            &fetcher,
            &cache,
            &request("GET", path, Some("\"other\"")),
        );
        assert_eq!(other.response.status, 200);
    }

    // AC-R9: HEAD matches GET without a body.
    #[test]
    fn head_matches_get_without_body_ac_r9() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let cache = FakeCache::default();
        let path = "/r=4/https://img.example/a.png";
        let get = run_with(Some(ALLOWED), &fetcher, &cache, &request("GET", path, None)).response;
        let head = run_with(
            Some(ALLOWED),
            &fetcher,
            &FakeCache::default(),
            &request("HEAD", path, None),
        )
        .response;
        assert_eq!(head.status, get.status);
        assert_eq!(head.headers, get.headers);
        assert!(head.body.is_empty());
        let head_error = run_with(Some(ALLOWED), &fetcher, &cache, &request("HEAD", "/bogus=1/x", None)).response;
        assert_eq!(head_error.status, 400);
        assert!(head_error.body.is_empty());
    }

    // AC-R11: a GET miss stores the sent response itself; a HEAD or 304 miss stores a separate
    // 200 that holds the body the client didn't get.
    #[test]
    fn cache_miss_holds_one_body_ac_r11() {
        let fetcher = png_fetcher("https://img.example/a.png");
        let path = "/r=4/https://img.example/a.png";
        let get = run_with(
            Some(ALLOWED),
            &fetcher,
            &FakeCache::default(),
            &request("GET", path, None),
        );
        assert_eq!(get.cache_put.as_ref().unwrap().1, CacheEntry::Sent);
        assert_eq!(get.response.status, 200);

        let etag = get.response.header("ETag").unwrap().to_string();
        for (method, if_none_match) in [("HEAD", None), ("GET", Some(etag.as_str()))] {
            let outcome = run_with(
                Some(ALLOWED),
                &fetcher,
                &FakeCache::default(),
                &request(method, path, if_none_match),
            );
            assert!(outcome.response.body.is_empty(), "{method}");
            let Some((_, CacheEntry::Separate(entry))) = &outcome.cache_put else {
                panic!("{method}: expected a separate entry");
            };
            assert_eq!(entry.status, 200, "{method}");
            assert_eq!(entry.body, get.response.body, "{method}");
        }
    }

    // AC-R10: other methods are 405 with Allow.
    #[test]
    fn other_methods_are_not_allowed_ac_r10() {
        for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
            let outcome = run_with(
                Some(ALLOWED),
                &FakeFetcher::default(),
                &FakeCache::default(),
                &request(method, "/r=4/https://img.example/a.png", None),
            );
            assert_eq!(outcome.response.status, 405, "{method}");
            assert_eq!(outcome.response.header("Allow"), Some("GET, HEAD"));
        }
    }

    // AC-E3: error responses carry the plain-text error headers.
    #[test]
    fn errors_have_plain_text_headers_ac_e3() {
        let fetcher = FakeFetcher::default().with("https://img.example/a.png", Fake::Status(500));
        for path in [
            "/bogus=1/https://img.example/a.png",
            "/_/https://evil.example/a",
            "/_/https://img.example/a.png",
        ] {
            let response = get(&fetcher, path).response;
            assert_eq!(
                response.header("Content-Type"),
                Some("text/plain; charset=utf-8"),
                "{path}"
            );
            assert_eq!(response.header("Cache-Control"), Some("no-store"), "{path}");
            assert_eq!(response.header("X-Content-Type-Options"), Some("nosniff"), "{path}");
            assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"), "{path}");
        }
    }

    // AC-E4: error bodies don't echo long request input.
    #[test]
    fn errors_do_not_echo_long_input_ac_e4() {
        let long = "x".repeat(1000);
        for path in [
            format!("/{long}=1/https://img.example/a.png"),
            format!("/w={long}/https://img.example/a.png"),
            format!("/_/https://{long}.example/a.png"),
            format!("/_/https://img.example/a.png{long}%"),
        ] {
            let body = body_text(&get(&FakeFetcher::default(), &path).response);
            assert!(
                !body.contains(&"x".repeat(201)),
                "{} echoed too much: {body}",
                &path[..20]
            );
            assert!(body.len() < 400, "{body}");
        }
    }
}

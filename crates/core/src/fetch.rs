//! Fetching a source with manual redirects and a body size limit (spec §4.2, §4.3).

use url::Url;

use crate::allowlist::AllowList;
use crate::error::ProxyError;
use crate::route::validate_source_url;

/// The largest source body the proxy reads (AC-S13).
pub const MAX_SOURCE_BYTES: u64 = 20 * 1024 * 1024;
/// The most redirects one request follows (AC-S9).
pub const MAX_REDIRECTS: usize = 3;
/// The `Accept` header sent upstream (AC-S7).
pub const UPSTREAM_ACCEPT: &str = "image/png,image/jpeg,image/gif,image/webp,image/*;q=0.8";

/// Why an upstream exchange failed before producing a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// A network failure (AC-S11).
    Network(String),
    /// The whole upstream exchange took longer than the platform's deadline (AC-S12).
    Timeout,
}

impl From<FetchError> for ProxyError {
    fn from(error: FetchError) -> Self {
        match error {
            FetchError::Network(message) => {
                ProxyError::BadGateway(format!("the source could not be fetched: {message}"))
            }
            FetchError::Timeout => ProxyError::GatewayTimeout,
        }
    }
}

/// A response body read in chunks, so the size limit holds without buffering past it.
// Workers run each request on one thread, so these futures need no `Send` bound.
#[allow(async_fn_in_trait)]
pub trait Body {
    /// The next chunk, or `None` at the end of the body.
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, FetchError>;
}

/// The parts of an upstream response the proxy uses.
pub struct UpstreamResponse<B> {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub body: B,
}

/// Sends one `GET` without following redirects. The platform implements it, and enforces the
/// 10-second deadline for the whole exchange, returning [`FetchError::Timeout`] (AC-S12).
#[allow(async_fn_in_trait)]
pub trait Fetcher {
    type Body: Body;
    async fn fetch(&self, url: &Url, headers: &[(&str, &str)]) -> Result<UpstreamResponse<Self::Body>, FetchError>;
}

/// A fetched source body and where it finally came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The URL after redirects, for redirecting the client to the original (AC-E2).
    pub url: Url,
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

fn too_big() -> ProxyError {
    ProxyError::Unprocessable(format!(
        "the source is larger than {} MiB",
        MAX_SOURCE_BYTES / 1024 / 1024
    ))
}

async fn read_body<B: Body>(response: UpstreamResponse<B>) -> Result<Vec<u8>, ProxyError> {
    // AC-S13: a declared oversize body is never read.
    if response.content_length.is_some_and(|length| length > MAX_SOURCE_BYTES) {
        return Err(too_big());
    }
    let mut body = response.body;
    // Chunks are kept as they arrive and joined once, at the exact size, so the body never sits in
    // a doubling buffer (spec §4.4).
    let mut chunks = Vec::new();
    let mut total = 0;
    while let Some(chunk) = body.next_chunk().await? {
        total += chunk.len();
        if total as u64 > MAX_SOURCE_BYTES {
            return Err(too_big());
        }
        chunks.push(chunk);
    }
    let mut bytes = Vec::with_capacity(total);
    for chunk in chunks {
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Fetches the source, re-checking every redirect target against §3.2 and the allowlist (AC-S8).
///
/// Only `User-Agent` and `Accept` go upstream; no client header is forwarded (AC-S7, D5).
pub async fn fetch_source<F: Fetcher>(
    fetcher: &F,
    source: &Url,
    allowlist: &AllowList,
    own_host: &str,
    origin: &str,
) -> Result<Fetched, ProxyError> {
    let user_agent = format!("image-proxy (+{origin})");
    let headers = [("User-Agent", user_agent.as_str()), ("Accept", UPSTREAM_ACCEPT)];
    let mut url = source.clone();

    for redirects in 0..=MAX_REDIRECTS {
        let response = fetcher.fetch(&url, &headers).await?;
        match response.status {
            200 => {
                let content_type = response.content_type.clone();
                let bytes = read_body(response).await?;
                return Ok(Fetched {
                    url,
                    bytes,
                    content_type,
                });
            }
            301 | 302 | 303 | 307 | 308 => {
                if redirects == MAX_REDIRECTS {
                    return Err(ProxyError::BadGateway(format!(
                        "the source redirected more than {MAX_REDIRECTS} times"
                    )));
                }
                let Some(location) = response.location else {
                    return Err(ProxyError::BadGateway(
                        "the source redirected without a Location".to_string(),
                    ));
                };
                let next = url.join(&location).map_err(|e| {
                    ProxyError::BadRequest(format!("the source redirected to a URL that could not be parsed: {e}"))
                })?;
                validate_source_url(&next)?;
                allowlist.check(&next, own_host)?;
                url = next;
            }
            404 => return Err(ProxyError::NotFound("the source returned 404".to_string())),
            410 => return Err(ProxyError::Gone),
            status => return Err(ProxyError::BadGateway(format!("the source returned HTTP {status}"))),
        }
    }
    unreachable!("the loop returns on its last iteration")
}

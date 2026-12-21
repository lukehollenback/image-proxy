//! The Cloudflare Workers entry point: thin glue between `workers-rs` and the core handler.
//!
//! All behavior lives in `image-proxy-core` (spec §2.2). This crate only implements its
//! `Fetcher` and `ResponseCache` traits with Workers `fetch` and the Cache API, reads the
//! deployment's configuration (spec §2.3), and stores cacheable responses after responding.

use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{Either, select};
use image_proxy_core::{
    ALLOWED_SOURCES, AllowList, Body, CacheEntry, FetchError, Fetcher, ProxyRequest, ResponseCache, UpstreamResponse,
    handle,
};
use worker::{
    ByteStream, Cache, Context, Date, Delay, Env, Fetch, Headers, Request, RequestInit, RequestRedirect, Response,
    Result, console_error, event,
};

/// The deadline for the whole upstream exchange, redirects and body included (AC-S12).
const UPSTREAM_TIMEOUT_MS: u64 = 10_000;

/// Races `future` against the time left before `deadline_ms`.
async fn before_deadline<T>(deadline_ms: u64, future: impl Future<Output = T>) -> std::result::Result<T, FetchError> {
    let remaining = deadline_ms.saturating_sub(Date::now().as_millis());
    if remaining == 0 {
        return Err(FetchError::Timeout);
    }
    let delay = Delay::from(Duration::from_millis(remaining));
    match select(std::pin::pin!(future), delay).await {
        Either::Left((value, _)) => Ok(value),
        Either::Right(_) => Err(FetchError::Timeout),
    }
}

struct WorkerBody {
    stream: Option<ByteStream>,
    deadline_ms: u64,
}

impl Body for WorkerBody {
    async fn next_chunk(&mut self) -> std::result::Result<Option<Vec<u8>>, FetchError> {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(None);
        };
        match before_deadline(self.deadline_ms, stream.next()).await? {
            None => Ok(None),
            Some(Ok(chunk)) => Ok(Some(chunk)),
            Some(Err(error)) => Err(FetchError::Network(error.to_string())),
        }
    }
}

/// Workers `fetch` with manual redirects and one deadline shared by every hop (spec §4.2).
struct WorkerFetcher {
    deadline_ms: u64,
}

impl Fetcher for WorkerFetcher {
    type Body = WorkerBody;

    async fn fetch(
        &self,
        url: &url::Url,
        headers: &[(&str, &str)],
    ) -> std::result::Result<UpstreamResponse<WorkerBody>, FetchError> {
        let network = |error: worker::Error| FetchError::Network(error.to_string());
        let outgoing = Headers::new();
        for (name, value) in headers {
            outgoing.set(name, value).map_err(network)?;
        }
        let mut init = RequestInit::new();
        init.with_headers(outgoing).with_redirect(RequestRedirect::Manual);
        let request = Request::new_with_init(url.as_str(), &init).map_err(network)?;

        let fetch = Fetch::Request(request);
        let mut response = before_deadline(self.deadline_ms, fetch.send())
            .await?
            .map_err(network)?;

        let status = response.status_code();
        let header = |name: &str| response.headers().get(name).ok().flatten();
        let location = header("Location");
        let content_type = header("Content-Type");
        let content_length = header("Content-Length").and_then(|v| v.parse().ok());
        let stream = if status == 200 {
            Some(response.stream().map_err(network)?)
        } else {
            None
        };
        Ok(UpstreamResponse {
            status,
            location,
            content_type,
            content_length,
            body: WorkerBody {
                stream,
                deadline_ms: self.deadline_ms,
            },
        })
    }
}

/// The Workers Cache API in this data center (spec §2.1, §6.2).
struct WorkerCache;

impl ResponseCache for WorkerCache {
    async fn get(&self, key: &str) -> Option<image_proxy_core::Response> {
        let mut cached = match Cache::default().get(key, false).await {
            Ok(Some(response)) => response,
            Ok(None) => return None,
            Err(error) => {
                console_error!("cache lookup failed, treating it as a miss: {error}");
                return None;
            }
        };
        let body = match cached.bytes().await {
            Ok(body) => body,
            Err(error) => {
                console_error!("cached body could not be read, treating it as a miss: {error}");
                return None;
            }
        };
        Some(image_proxy_core::Response {
            status: cached.status_code(),
            headers: cached.headers().entries().collect(),
            body,
        })
    }
}

fn to_worker_response(response: image_proxy_core::Response) -> Result<Response> {
    let headers = Headers::new();
    for (name, value) in &response.headers {
        headers.set(name, value)?;
    }
    // A null body is required for 304 and fine for empty bodies (HEAD).
    let base = if response.body.is_empty() {
        Response::empty()?
    } else {
        Response::from_bytes(response.body)?
    };
    Ok(base.with_status(response.status).with_headers(headers))
}

#[event(fetch)]
async fn fetch(request: Request, env: Env, context: Context) -> Result<Response> {
    let config = AllowList::parse(env.var(ALLOWED_SOURCES).ok().map(|v| v.to_string()).as_deref());
    let proxy_request = ProxyRequest {
        method: request.method().to_string(),
        url: request.url()?.to_string(),
        if_none_match: request.headers().get("If-None-Match")?,
    };
    let fetcher = WorkerFetcher {
        deadline_ms: Date::now().as_millis() + UPSTREAM_TIMEOUT_MS,
    };

    let outcome = handle(&proxy_request, &config, &fetcher, &WorkerCache).await;

    let mut response = to_worker_response(outcome.response)?;
    if let Some((key, entry)) = outcome.cache_put {
        // AC-R11: the sent 200 is converted once and teed to the cache.
        let stored = match entry {
            CacheEntry::Sent => response.cloned()?,
            CacheEntry::Separate(stored) => to_worker_response(stored)?,
        };
        // Stored after responding, without delaying the response (spec §6.2).
        context.wait_until(async move {
            if let Err(error) = Cache::default().put(key.as_str(), stored).await {
                console_error!("cache store failed: {error}");
            }
        });
    }
    Ok(response)
}

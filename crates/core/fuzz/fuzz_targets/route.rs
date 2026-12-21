//! AC-E5: no request path makes route parsing panic; malformed paths are errors.

#![no_main]

use image_proxy_core::route::parse_route;
use libfuzzer_sys::fuzz_target;
use url::Url;

fuzz_target!(|path: &str| {
    if let Ok(url) = Url::parse(&format!("https://proxy.example/{path}")) {
        let _ = parse_route(&url);
    }
});

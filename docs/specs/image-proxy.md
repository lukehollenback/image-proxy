# Image Proxy Spec

Status → draft, not yet implemented. This spec is the single source of truth for the image proxy's behavior. Code and tests cite its sections (`§5.3`) and acceptance-criterion ids (`AC-T7`).

## 1. Goals and Non-Goals

### 1.1 Goals

- **Transform images by URL.** A page, README, or email references `https://{deployment}/{options}/{source-url}` (for example `https://image-proxy.example.com/r=16/https://…`) and gets back the source image with rounded corners, resizing, and format or quality changes applied, with no build step. The primary use case is rounded corners on images in GitHub READMEs, where GitHub strips `style` attributes and CSS `border-radius` is unavailable.
- **Cache well everywhere.** Every successful response is cacheable by browsers, GitHub's image proxy (camo), email image proxies, and Cloudflare's edge, so a given transform runs rarely.
- **Be fast and cheap.** Rust compiled to WebAssembly on Cloudflare Workers. A cache hit fetches nothing upstream and decodes nothing. Target (measured by the verify skill, not an acceptance criterion) → a 1600×900 PNG with `w=800,r=16` transforms in under 50 ms of Worker CPU.
- **Be safe on a personal domain.** It fetches only from allowlisted sources and only ever returns images or short plain-text errors.
- **Be deployable by anyone.** The repository is public and holds no deployment-specific values. Each deployment supplies its own allowlist and domain (§2.3). Examples in this spec use `example.com` hosts and an `example-user` GitHub account.

### 1.2 Non-Goals

- **Guaranteeing every transform on the Workers Free plan.** The proxy runs there, but nothing is tuned to stay within its documented 10 ms of CPU per request (see Appendix A, D1).
- **Proxying arbitrary hosts.** An open proxy lets anyone serve abusive images from the deployment's domain and damages that domain's reputation with spam filters and safe-browsing lists (D4).
- **Signed URLs.** Deferred → the allowlist covers hand-written markdown. Add them when a non-allowlisted source is needed (D4).
- **Forwarding client request headers upstream.** Forwarding cookies or credentials to third-party origins leaks them, and GitHub's and email providers' image proxies strip them anyway (D5).
- **Choosing the format from the `Accept` header.** Image proxies in front of this service make `Accept` unreliable, and `Vary: Accept` fragments caches. Format is an explicit option instead (D6).
- **Lossy WebP and AVIF output.** The pure-Rust WebP encoder is lossless-only, pure-Rust AVIF encoding is slow, and C codecs are painful to build for `wasm32-unknown-unknown`. Revisit if output size becomes a problem.
- **Transforming animated images.** Per-frame processing multiplies CPU cost. Animated sources are redirected to the original (§7, D8).
- **Rasterizing SVG sources.** It adds bundle size and CPU for little gain. SVG sources are redirected to the original, and the proxy never serves SVG from its own origin (D11).
- **User-supplied shaders or code.** It's a denial-of-service and security risk. Fixed effects such as blur, grayscale, and drop shadow are future additions, each with new criteria.
- **Color management.** Output carries no ICC profile. Wide-gamut sources may shift slightly in color. Revisit if it shows up in practice.
- **Revalidating sources against their origin.** Fixed TTLs plus the `v` cache-busting option are enough (D10).

## 2. Architecture

### 2.1 Hosting

The service is one Cloudflare Worker, on either the Free or the Paid plan (D1). Each deployment binds it to a custom domain of its own choosing in the Cloudflare dashboard. It caches results in the Workers Cache API (`caches.default`) of the data center that serves the request.

### 2.2 Crates

A Cargo workspace with two crates:

- `crates/core` → all behavior in this spec: URL and option parsing (§3), source policy (§4), transforms (§5), response headers and caching decisions (§6), and errors (§7). It is plain Rust with no Workers dependency. It reaches the network and the cache only through two traits, `Fetcher` and `ResponseCache`, so tests run natively with `cargo test` against in-memory fakes.
- `crates/worker` → a thin `workers-rs` entry point that implements `Fetcher` with Workers `fetch` and `ResponseCache` with the Cache API, reads configuration (§2.3), and hands each request to the core handler. It contains no behavior beyond that glue.

### 2.3 Configuration

The committed `wrangler.toml` holds only what every deployment shares: the Worker's entry point, build command, and compatibility date. It sets `keep_vars = true` so variables set in the dashboard survive deploys, and `workers_dev = false` with no `routes` so each deployment attaches its own custom domain in the dashboard. It carries no `vars` and no `routes`.

Each deployment sets one required variable:

- `ALLOWED_SOURCES` → a comma-separated list of allowlist entries (§4.1). There is no default, because any default would either be someone else's sources or an open proxy (D12).

A deployment sets it as a variable in the Cloudflare dashboard, or with `wrangler deploy --var`. Local development reads it from a git-ignored `.dev.vars` file. The repository ships `.dev.vars.example` as a starting point.

An example value for a deployment that serves one GitHub user's README images:

```
raw.githubusercontent.com/example-user/,
github.com/example-user/,
github.com/user-attachments/,
private-user-images.githubusercontent.com,
avatars.githubusercontent.com,
example.com,
*.example.com
```

Acceptance criteria:

- **AC-C1** → When `ALLOWED_SOURCES` is missing or empty, every request except `GET /` returns 500 with a body that names `ALLOWED_SOURCES`.
- **AC-C2** → When an `ALLOWED_SOURCES` entry is malformed, every request except `GET /` returns 500 with a body that quotes the bad entry. An entry is malformed when it is empty after trimming, contains a scheme, port, query, or fragment, has a wildcard anywhere but a leading `*.`, has a host with characters other than letters, digits, dots, and hyphens, or has a path prefix that does not end in `/`.
- **AC-C3** → The committed `wrangler.toml` has `keep_vars = true` and `workers_dev = false`, and has no `vars`, `route`, or `routes` keys.

### 2.4 Deployment

A deployment can be made by hand with `wrangler deploy`, or by the repository's `deploy` GitHub Actions workflow. The workflow runs on every push to `main` and on demand. It runs the `lint` and `tests` workflows first and deploys only if both pass. It runs only in a repository that sets the `CLOUDFLARE_ACCOUNT_ID` Actions variable, so forks and copies skip it until their owner opts in. It authenticates with a `CLOUDFLARE_API_TOKEN` Actions secret.

`ALLOWED_SOURCES` can live in either of two places, and a deployment picks one (D16):

- **An Actions variable named `ALLOWED_SOURCES`.** Each deploy applies it, so the repository settings are the source of truth.
- **The Cloudflare dashboard.** When the Actions variable is unset, deploys leave the dashboard value alone (`keep_vars = true`, §2.3).

### 2.5 Quality Checks

GitHub Actions grades every push with tools the industry already trusts, and the README shows each result as a badge (D19):

- **`lint`** → `rustfmt` and Clippy with warnings as errors, for the core crate natively and the Worker for WebAssembly.
- **`tests`** → the core crate's tests. The `deploy` workflow runs `lint` and `tests` first.
- **`coverage`** → the same tests under `cargo-llvm-cov`, LLVM's source-based coverage. It fails below the line-coverage floor in the workflow. On `main`, it publishes the percentage as a Shields endpoint file on the `badges` branch, which it rewrites each time as a single commit.
- **`dependencies`** → `cargo-deny` checks every dependency against the RustSec advisory database, an allowlist of licenses compatible with Apache-2.0, duplicate and wildcard versions, and registries other than crates.io. It also runs daily, so a new advisory surfaces without a push.
- **`CodeQL`** → GitHub's static analysis for Rust and for the workflows themselves, uploaded to code scanning. It runs on pushes to `main`, pull requests, and weekly.
- **`fuzz`** → cargo-fuzz runs libFuzzer against route parsing, option parsing, and sniffing and transforming source bytes (AC-E5), seeded with a tiny image of each format. Pull requests and pushes to `main` fuzz each target for a minute, and a weekly run fuzzes longer.
- **OpenSSF Scorecard** → grades the repository's security practices from 0 to 10, publishes the result to the OpenSSF's public API, and uploads findings to code scanning. It runs on pushes to `main`, weekly, and when branch protection changes.
- **OpenSSF Best Practices** → the project's entry at <https://www.bestpractices.dev/projects/18458>, at the metal series' passing level (D20). Its answers live in `.bestpractices.json` at the repository root, with the URL to each answer's evidence. A change that makes an answer untrue updates the file in the same pull request.

Every workflow's token is read-only at the top level. Jobs that need more ask for it themselves. Dependabot keeps Cargo dependencies and Actions versions current. `SECURITY.md` says how to report a vulnerability privately and what timeline to expect.

## 3. Request URL

### 3.1 Shape

A request path is `/{options}/{source}`. The first path segment is the options segment (§3.3). Everything after it, plus the request's query string, is the source (§3.2). The proxy never reads its own options from the query string, so a source URL's query string passes through untouched.

- **AC-U1** → `GET /` returns 200 `text/plain` usage text that lists the options in §3.3.
- **AC-U2** → A path with an options segment but no source (`/r=16` or `/r=16/`) returns 404 `text/plain` with the usage text.
- **AC-U3** → For `/r=16/https://avatars.githubusercontent.com/u/1?v=4`, the source URL is `https://avatars.githubusercontent.com/u/1?v=4`, including the query string.

### 3.2 Source URL

The source is an absolute `https` URL, written either raw or percent-encoded. It is parsed with WHATWG URL rules, which resolve dot segments (`..`, `%2e%2e`) before any allowlist check (§4.1).

- **AC-U4** → A raw source that starts with `https://` is used as written.
- **AC-U5** → A raw source that starts with `https:/` followed by a character other than `/` is repaired to `https://`, because some intermediaries collapse `//` in paths.
- **AC-U6** → A source that starts with `https%3A` (case-insensitive) is percent-decoded once and then parsed. If the request also carries a query string, the response is 400, because it is ambiguous which URL the query belongs to.
- **AC-U7** → A source using `http://` or any other scheme returns 400 with a body that says only `https` sources are accepted.
- **AC-U8** → A source with user info (`https://user:pass@host/`) or an explicit port other than 443 returns 400.
- **AC-U9** → A source that cannot be parsed as a URL returns 400.

### 3.3 Options

The options segment is either `_`, meaning no options, or a comma-separated list of `key=value` pairs. Keys have a short form and a long alias. The two are interchangeable.

| Key | Alias | Values | Default | Meaning |
| --- | --- | --- | --- | --- |
| `w` | `width` | integer 1–4096 | source width | Output width in CSS pixels (§5.2). |
| `h` | `height` | integer 1–4096 | source height | Output height in CSS pixels (§5.2). |
| `fit` | `fit` | `contain`, `cover`, `fill` | `contain` | How `w` and `h` are both honored (§5.2). |
| `filter` | `filter` | `lanczos3`, `mitchell`, `catmull-rom`, `bilinear`, `hamming`, `gaussian`, `box`, `nearest` | `lanczos3` | Resampling algorithm (§5.2). |
| `dpr` | `dpr` | number 1–4, at most two decimals | `1` | Device pixel ratio. Multiplies `w`, `h`, and a pixel `r` (§5.2, §5.3). |
| `r` | `radius` | integer 0–4096 (pixels) or `<n>p` with n 0–50 (percent of the shorter side) | `0` | Corner radius (§5.3). |
| `bg` | `background` | 3- or 6-digit hex RGB, no `#` | none | Flatten onto this color (§5.4). |
| `f` | `format` | `auto`, `png`, `jpeg`, `webp` | `auto` | Output format (§5.5). |
| `q` | `quality` | integer 1–100 | `85` | JPEG quality (§5.5). |
| `v` | `version` | 1–32 characters of `[A-Za-z0-9._-]` | none | Cache-busting token. It affects only the cache key (§6.2). |

- **AC-U10** → `/_/{source}` is a request with no options.
- **AC-U11** → An unknown key returns 400 with a body that names the key.
- **AC-U12** → A key given twice, including once as its short form and once as its alias, returns 400.
- **AC-U13** → A value outside its range or not in its enumeration returns 400 with a body that names the key and its accepted values.
- **AC-U14** → An empty options segment (`//https://…`) or a pair without `=` returns 400.
- **AC-U15** → `w` or `h` multiplied by `dpr` and rounded to the nearest integer above 4096 returns 400.
- **AC-U16** → `q` with `f=png` or `f=webp` returns 400, because those formats have no quality setting here.
- **AC-U17** → `f=jpeg` with `r` above 0 and no `bg` returns 400 with a body saying JPEG cannot hold transparent corners and suggesting `bg`.

### 3.4 Canonical Form

Every request maps to one canonical URL: the request's origin, then `/{canonical-options}/{source}`. Canonical options use short keys, drop options equal to their defaults, sort by key, and become `_` when none remain. The source is serialized by the WHATWG URL serializer.

- **AC-U18** → `/radius=16,w=800/{s}`, `/w=800,r=16/{s}`, and `/r=16,fit=contain,w=800/{s}` share the canonical URL `/r=16,w=800/{s}`.
- **AC-U19** → `/r=0/{s}`, `/r=0p/{s}`, and `/_/{s}` share the canonical URL `/_/{s}`, and all three pass the source through (§5.6).

## 4. Source Policy and Fetching

### 4.1 Allowlist

Each `ALLOWED_SOURCES` entry is one of:

- `host` → matches exactly that host, any path.
- `*.domain` → matches any subdomain of `domain`, but not `domain` itself.
- `host/path-prefix/` → matches that host when the URL path starts with the prefix. The prefix ends with `/`, so `/example-user/` does not match `/example-users/`.

Hosts match case-insensitively. Paths match case-sensitively after dot-segment resolution.

- **AC-S1** → A source whose host and path match no entry returns 403 with a body that names the host.
- **AC-S2** → With the entry `raw.githubusercontent.com/example-user/`, the source `https://raw.githubusercontent.com/example-user/x/main/a.png` is allowed, and `https://raw.githubusercontent.com/someoneelse/x/main/a.png` returns 403.
- **AC-S3** → With the same entry, `https://raw.githubusercontent.com/example-user/../evil/a.png` resolves to `/evil/a.png` and returns 403.
- **AC-S4** → With the entry `*.example.com`, `https://cdn.example.com/a.png` is allowed and `https://example.com/a.png` is not, unless `example.com` is its own entry.
- **AC-S5** → A source whose host equals the proxy's own request host returns 403, even when an allowlist entry matches it, so the proxy never fetches itself.
- **AC-S6** → A source whose host is an IP literal returns 403.

### 4.2 Fetching

The proxy fetches the source with `GET`, following redirects manually.

- **AC-S7** → The upstream request carries only `User-Agent: image-proxy (+{origin})`, where `{origin}` is the proxy request's origin, and `Accept: image/png,image/jpeg,image/gif,image/webp,image/*;q=0.8`. No header from the client request is forwarded (D5).
- **AC-S8** → On a 301, 302, 303, 307, or 308 response with a `Location` header, the proxy resolves `Location` against the current URL, applies every check in §3.2 and §4.1 to it, and fetches it. A redirect target that fails a check returns the same status that check gives for a direct request.
- **AC-S9** → A fourth redirect in one request returns 502.
- **AC-S10** → An upstream 404 or 410 returns the same status to the client.
- **AC-S11** → Any other upstream status except 200, or a network failure, returns 502.
- **AC-S12** → When the whole upstream exchange, redirects included, takes more than 10 seconds, the response is 504.

### 4.3 Validating the Source Image

The proxy identifies the source format by its leading bytes, never by the upstream `Content-Type`, with one exception for SVG below.

- **AC-S13** → A source body larger than 20 MiB returns 422. When `Content-Length` declares more than 20 MiB, the body is not read.
- **AC-S14** → PNG, JPEG, GIF, and WebP sources are supported.
- **AC-S15** → AVIF, HEIC, BMP, TIFF, and ICO sources (recognized by their leading bytes) and SVG sources (recognized by an upstream `Content-Type` of `image/svg+xml` or a body starting with `<svg` or `<?xml`) are recognized but unsupported, and redirect per §7.
- **AC-S16** → A source that is not a recognized image returns 422 with a body saying the source is not a supported image.
- **AC-S17** → A supported source returns 422, before its pixel buffer is allocated, when it declares a width or height above 16384 or when the pixels the proxy would decode exceed 16 megapixels. The pixels decoded are the source's own size, or its reduced size when §5.7 decodes it smaller. A baseline JPEG or non-interlaced PNG may declare up to 100 megapixels, as long as its reduced size is within 16. A progressive JPEG counts its full size even when decoded smaller, because its decoder holds every coefficient at full size (D14).
- **AC-S18** → A supported source that fails to decode returns 422.

### 4.4 Memory Budget

A Worker has 128 MB for everything, and WebAssembly memory never shrinks once grown, so a request's cost is the most it ever holds at once. The proxy keeps each request within a budget of 88 MiB of heap (D18). Before decoding, it estimates the request's peak from the source's header, the decode plan (§5.7), and the output's size and format. The estimate is the largest of these stages, plus two host-side copies of the encoded body, for the sent response and the cache's copy:

- Fetching → the source bytes, twice, while its chunks are joined.
- Decoding → the source bytes, the decoded image, and the decoder's own buffers.
- Resizing → the decoded image, the resampler's intermediate buffer, and the output.
- Encoding → the output image, the encoder's buffers, and the encoded bytes, then the encoded bytes twice while their chunks are joined.

The encoded size isn't known until the encoder finishes, so the encoder may use only what the budget leaves after everything else.

- **AC-S19** → When the estimate without any encoded bytes already exceeds the budget, the proxy returns 422 saying the request needs too much memory, before allocating a pixel buffer.
- **AC-S20** → The estimate is an upper bound. For PNG, interlaced PNG, JPEG, grayscale JPEG, GIF, and WebP sources, at full size and resized, with and without rounding and a background, and for each output format, the heap measured during the transform never exceeds the estimate for the encoded size it produced.
- **AC-S21** → When the encoded output would grow past what the budget leaves, encoding stops and the proxy returns 422 saying the output is too large.
- **AC-S22** → After decoding, the proxy never holds two full-size copies of the image. It releases the source bytes once decoded, premultiplies alpha in place for resizing, rounds corners and flattens in place, and encodes a rounded PNG from an opaque image row by row. Rounding an opaque 2000×1500 image at full size peaks below the source bytes, plus the decoded RGB image, plus the encoded bytes, plus 4 MiB.

## 5. Transforms

### 5.1 Pipeline

When any option other than `v` is present, the proxy transforms the source in this order: decode, at reduced size where §5.7 allows → apply EXIF orientation → resize (§5.2) → round corners (§5.3) → flatten onto background (§5.4) → encode (§5.5). With no such option, it passes the source through (§5.6).

- **AC-T1** → A JPEG with EXIF orientation 6 (rotate 90°) is rotated before resizing, so `w=100` applies to the upright image's width.
- **AC-T2** → Transformed output contains no EXIF, XMP, or ICC metadata.

### 5.2 Resize

`w`, `h`, and a pixel `r` are CSS pixels. The proxy multiplies each by `dpr` and rounds to the nearest integer, with a minimum of 1, to get output pixels.

- With neither `w` nor `h`, the output keeps the source size.
- With only one of them, the other follows the source's aspect ratio. `fit` has no effect.
- With both:
  - `contain` → scales the image to fit inside `w`×`h`, preserving aspect ratio. The output is the scaled image, not padded, so one side may be smaller than requested.
  - `cover` → scales the image to fill `w`×`h`, preserving aspect ratio, and crops the overflow equally from both sides. The output is exactly `w`×`h`.
  - `fill` → stretches the image to exactly `w`×`h`.
- Upscaling is allowed. The caller asked for that size.

The resample uses the `filter` algorithm, with alpha premultiplied during resampling.

- **AC-T3** → `w=800` on a 1600×900 source yields 800×450.
- **AC-T4** → `w=400,dpr=2` on a 1600×900 source yields 800×450.
- **AC-T5** → `w=400,h=400,fit=contain` on a 1600×900 source yields 400×225.
- **AC-T6** → `w=400,h=400,fit=cover` on a 1600×900 source yields 400×400 cropped from the horizontal center.
- **AC-T7** → `w=400,h=400,fit=fill` on a 1600×900 source yields 400×400.
- **AC-T8** → Downscaling an image whose left half is opaque white and whose right half is fully transparent black yields no partially transparent pixel with any RGB channel below 250, so there are no dark halos.
- **AC-T26** → With only `w` or only `h`, a side derived from the source's aspect ratio that comes out above 4096 pixels returns 422, so a tall, narrow source can't produce an enormous output.
- **AC-T9** → Each `filter` value produces output (no filter is rejected after parsing), and with `nearest` every output pixel equals some source pixel exactly.

### 5.3 Rounded Corners

The radius applies to the output image after resizing, in output pixels. A pixel `r` is multiplied by `dpr`. A percent `r` (`10p`) is that percentage of the output's shorter side. The radius is clamped to half the shorter side, so `r=50p` gives a circle on a square image and a pill on a rectangle.

Each pixel's alpha is multiplied by how much of that pixel the rounded rectangle covers, computed analytically or by supersampling at 4×4 or finer, so corners are anti-aliased.

- **AC-T10** → With `r=16` on a 200×100 opaque image, pixel (0,0) has alpha 0, pixel (100,50) is unchanged, and some pixel on the corner arc has alpha strictly between 0 and 255.
- **AC-T11** → Every pixel outside the four r×r corner squares is byte-for-byte unchanged by rounding.
- **AC-T12** → `r=16,dpr=2` rounds with a 32-pixel radius.
- **AC-T13** → `r=50p` on a 100×100 image has alpha 0 at (0,0), (99,0), (0,99), and (99,99) alpha of at least 250 at (50,0) and (0,50), and alpha 255 at (50,50).
- **AC-T14** → `r=500` on a 100×40 image rounds with a 20-pixel radius.

### 5.4 Background

With `bg`, the image is composited over that opaque color after rounding, so the output is fully opaque and the corners take the background color.

- **AC-T15** → `r=16,bg=fff` on an opaque image yields pixel (0,0) equal to white with alpha 255.
- **AC-T16** → `bg=000` on a fully transparent source yields an all-black opaque image.

### 5.5 Output Format

- `f=auto` → JPEG when the source is JPEG and the output is fully opaque. Otherwise PNG, which keeps screenshots and text crisp (D9).
- `f=png` → PNG.
- `f=jpeg` → baseline JPEG at quality `q`. A source with transparency and no `bg` is flattened onto white, because JPEG has no alpha channel.
- `f=webp` → lossless WebP.

Acceptance criteria:

- **AC-T17** → `f=auto` on a JPEG source with `w=100` yields JPEG.
- **AC-T18** → `f=auto` on a JPEG source with `r=16` yields PNG.
- **AC-T19** → `f=auto` on an opaque PNG source with `w=100` yields PNG.
- **AC-T20** → `f=auto` on a WebP or static GIF source yields PNG.
- **AC-T21** → `f=jpeg,q=50` yields a smaller body than `f=jpeg,q=95` for the same photographic source.
- **AC-T22** → `f=jpeg` on a source with transparent pixels and no `bg` yields white where the source was fully transparent.
- **AC-T23** → `f=webp` yields a WebP that decodes to exactly the same pixels as the PNG output for the same request.

### 5.6 Passthrough

With no options, or only `v`, the proxy returns the source bytes unchanged. That includes animated GIF, animated WebP, and APNG sources, after the source validation in §4.3.

- **AC-T24** → `/_/{png-source}` returns a body byte-for-byte equal to the source, with `Content-Type: image/png`.
- **AC-T25** → `/_/{animated-gif-source}` returns the animated GIF unchanged.

### 5.7 Decoding at Reduced Size

When the output is much smaller than the source, the proxy doesn't decode every source pixel at full size. It first computes the output size and crop from the source's full, upright size (§5.2), so decoding smaller never changes the output's size. Then it picks a reduction factor → the largest whole number that leaves the decoded region at least twice the output's size on each axis, so the final resample still has detail to work with (D17). The region is the crop for `fit=cover` and the whole image otherwise.

- JPEG → decoded at 1/8 or 1/4 scale by the decoder's reduced inverse DCT, the smallest the factor allows. This is shrink-on-load. Half scale is used for a progressive JPEG, but for a baseline JPEG only when its full size would exceed the decode limit, because the decoder's half-scale path measured slower than a full decode for baseline images (D17).
- Non-interlaced PNG → streamed a row at a time, with each k×k block of source pixels averaged into one pixel, alpha premultiplied, where k is the factor. The full-size image is never in memory.
- Interlaced PNG, GIF, and WebP → decoded at full size.
- `filter=nearest` → decoded at full size, so every output pixel is still a source pixel (AC-T9).

Acceptance criteria:

- **AC-T27** → A 1600×1200 baseline JPEG is decoded at 1/8 scale (200×150) for `w=100`, at 1/4 scale (400×300) for `w=200`, and at full size for `w=400` and `w=500`. Under a 1-megapixel decode limit, it is decoded at 1/2 scale (800×600) for `w=400`. A progressive JPEG of that size is decoded at 1/2 scale for `w=400`.
- **AC-T28** → A non-interlaced 1000×600 PNG is decoded as 200×120 for `w=100`, by 5×5 block averages.
- **AC-T29** → For `w`, `fit=contain`, and `fit=cover` requests, a reduced decode yields the same output size as a full-size decode, and its pixels differ from the full-size result by a mean of at most 3 levels per channel.
- **AC-T30** → `filter=nearest`, an interlaced PNG, a GIF, and a WebP are decoded at full size, whatever the output size.
- **AC-T31** → AC-T8 holds through PNG block averaging → shrinking the half-white, half-transparent image tenfold leaves no partially transparent pixel with any RGB channel below 250.

## 6. Responses and Caching

### 6.1 Success Headers

Every 200 response carries:

- `Content-Type` → `image/png`, `image/jpeg`, `image/gif`, or `image/webp`, matching the body.
- `Content-Length`.
- `Cache-Control: public, max-age=86400, stale-while-revalidate=604800`.
- `ETag` → a strong tag derived from the body bytes.
- `X-Content-Type-Options: nosniff`.
- `Content-Security-Policy: default-src 'none'; sandbox`.
- `Access-Control-Allow-Origin: *`.
- `Cross-Origin-Resource-Policy: cross-origin`.
- `X-Cache` → `HIT` or `MISS` (§6.2).

It carries no `Set-Cookie` and no `Vary`.

- **AC-R1** → A 200 response has every header listed above with the stated values, and neither `Set-Cookie` nor `Vary`.
- **AC-R2** → Two requests with the same canonical URL and the same source bytes return the same `ETag`, and different output bytes give different `ETag` values.

### 6.2 Edge Cache

The cache key is the canonical URL (§3.4). Only 200 responses are stored. They are stored after the response is built, without delaying it.

- **AC-R3** → A request whose canonical URL is in the cache is served from it with `X-Cache: HIT`, and the fetcher is not called.
- **AC-R4** → A request whose canonical URL is not in the cache fetches the source, stores the result, and returns `X-Cache: MISS`.
- **AC-R5** → Requests that differ only in option order, aliases, or default-valued options (AC-U18) share one cache entry.
- **AC-R6** → Requests that differ only in `v` use different cache entries.
- **AC-R7** → Error responses and redirects are never stored.
- **AC-R11** → A cache miss holds one copy of the response body. When the sent response is the 200 itself, the cache stores that same response. When the sent response has no body (`HEAD` or 304), the cache gets a separate 200 (§4.4).

### 6.3 Conditional Requests

- **AC-R8** → A request with an `If-None-Match` that contains the response's `ETag`, or `*`, returns 304 with `ETag` and `Cache-Control` and no body. This holds for both cache hits and misses.

### 6.4 Methods

- **AC-R9** → `HEAD` returns the same status and headers as `GET` for the same URL, with no body.
- **AC-R10** → Any other method returns 405 with `Allow: GET, HEAD`.

## 7. Errors

Errors are `text/plain; charset=utf-8` with a one-line body that says what went wrong and, where it helps, what to change. They carry `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, and `Access-Control-Allow-Origin: *`.

| Status | When |
| --- | --- |
| 302 | The source is a valid image the proxy cannot transform: an animated source when transforms are requested, or a recognized but unsupported format (AC-S15). `Location` is the final source URL after redirects, so the original still displays. Carries `Cache-Control: public, max-age=3600` instead of `no-store`. |
| 400 | Malformed options or source URL (§3). |
| 403 | Source not allowed (§4.1). |
| 404 | No source in the path (AC-U2), or the upstream returned 404 (AC-S10). |
| 405 | Method not allowed (AC-R10). |
| 410 | The upstream returned 410 (AC-S10). |
| 422 | The source is too large, not an image, or corrupt (§4.3). |
| 500 | Misconfiguration (§2.3). |
| 502 | Upstream failure or too many redirects (§4.2). |
| 504 | Upstream timeout (AC-S12). |

- **AC-E1** → An animated GIF source with `r=16` returns 302 to the source URL with `Cache-Control: public, max-age=3600`.
- **AC-E2** → When the source redirected before the proxy found it unsupported, the 302 `Location` is the final URL, not the original.
- **AC-E3** → Every error response other than 302 has the `Content-Type`, `Cache-Control`, `X-Content-Type-Options`, and `Access-Control-Allow-Origin` headers listed above.
- **AC-E4** → An error response body never echoes more than 200 characters of request input, so the proxy cannot be used to serve attacker-chosen text.
- **AC-E5** → No request URL, options segment, or source bytes make the proxy panic or hang. Malformed input of any kind ends in an error response. Fuzz targets check this for route parsing, option parsing, and the sniff-and-transform path (§2.5).

## Appendix A. Resolved Decisions

- **D1. Workers Free is supported, and Paid is the fallback (2026-12-20, amended 2026-12-27).** This first required Paid, on the reasoning that the Free plan's documented 10 ms of CPU per request cannot fit image decode and encode. In practice the author's deployment has run on Free since release without issues. That is experience with one deployment's traffic, not a measurement of Worker CPU, and the native timings in the README are mostly over 10 ms, so Cloudflare may still stop a heavy request with error 1102. Paid costs $5 a month and allows up to 5 minutes per request, with 30 million CPU-ms included each month.
- **D2. Rust on Workers, not the Cloudflare Images binding.** Cloudflare Images can round corners with overlay masks and is cheap at low volume. But it offers no choice of resampling algorithms and no path to custom effects, and its binding is shaped for JavaScript. Rust gives full control and fits the CPU budget.
- **D3. Options in the path before the source, not in a query string.** A source URL's own query string would make a trailing `?options` ambiguous. Options first and source last keeps the source verbatim, as imgproxy and Cloudflare Images do.
- **D4. Allowlist instead of an open proxy, with signed URLs deferred.** Hand-written README markdown can't easily carry signatures, and the allowlist covers the primary use case. Entries can be path-scoped so that `raw.githubusercontent.com` is limited to the owner's own repositories. `github.com/user-attachments/` and `avatars.githubusercontent.com` are not owner-scoped. That's accepted, because both serve only GitHub-hosted uploads and avatars.
- **D5. Client headers are not forwarded.** Forwarding cookies or authorization to third-party origins leaks them, and the image proxies in front of this service strip them anyway.
- **D6. Explicit format, no `Accept` negotiation.** See §1.2.
- **D7. Radius in output pixels after resizing, scaled by `dpr`.** A 2400-pixel screenshot shown at 800 pixels would otherwise get corners a third the intended size. Callers think in display pixels.
- **D8. Valid but untransformable images redirect to the source.** A README still shows the original image, just without the transform. Broken or disallowed requests still fail loudly, and redirects go only to sources that passed the allowlist, so the proxy is never an open redirector.
- **D9. `f=auto` keeps PNG for non-JPEG sources.** Turning PNG screenshots into JPEG would blur text.
- **D10. TTL caching with the `v` option, no origin revalidation.** It's simpler and cheaper. A changed source shows up within a day, or immediately with a new `v`. GitHub's camo has its own cache, which `v` also busts because it changes the URL.
- **D11. Never serve SVG from the proxy's origin.** SVG can carry script. Even with a sandbox CSP, the safest SVG is one the proxy never serves.
- **D12. Configuration is per deployment, with no default allowlist (2026-12-20).** The repository is public so others can deploy their own instance. A committed allowlist would either point at one person's sources or, if empty-means-everything, make every fresh deployment an open proxy. Requiring `ALLOWED_SOURCES` fails fast instead. Dashboard variables with `keep_vars = true` keep deployment values out of the repository and survive Git-connected deploys.
- **D14. Decoding is capped at 16 megapixels (2026-12-20).** It bounds the CPU a decode can take and gives a limit callers can reason about. The cap applies to what is decoded, not to what the source declares, so a larger baseline JPEG or non-interlaced PNG still works when the output is small enough to decode it smaller (§5.7). A progressive JPEG's decoder keeps a 16-bit coefficient for every source sample until the last scan, so it can't benefit, and counts its full size. The cap alone doesn't bound memory: measured in WebAssembly, rounding a 16-megapixel JPEG at full size peaked at 192 MB. The memory budget (§4.4, D18) does that.
- **D15. PNG output uses fast compression (2026-12-20).** Measured on a 3840×1725 photo: `w=800,r=16` takes 50 ms natively instead of 152 ms with default compression, for 4.5% more bytes. Full-size `r=16` takes about 0.1 s instead of 2.1 s, for 22% more bytes. Outputs are cached, but a slow first request costs latency and CPU on every cache miss at every edge.
- **D16. Deploys from GitHub Actions are opt-in per repository (2026-12-20).** The deploy job is gated on an Actions variable rather than a secret, because GitHub can't evaluate secrets in a job's `if`. The account ID isn't sensitive, so it doubles as the opt-in switch. `ALLOWED_SOURCES` may come from GitHub or the dashboard, so deployers who prefer configuration in the repository's settings and those who prefer the dashboard are both served, and neither puts values in the repository's files.
- **D17. Reduced-size decoding keeps a 2× margin and stops at 100 megapixels (2026-12-20).** Decoding straight to the output size would be fastest, but the result would be only as sharp as the reduced decode, a box-like filter. Leaving at least twice the output size lets the requested `filter` do the final resample, which is the same trade Pillow makes with its default `reducing_gap` of 2. PNG uses whole-number block averages because they need one row of column sums, whatever the source's height. Measured natively on a 3840×1725 4:2:0 photo, a baseline decode took 31 ms at full size, 38 ms at 1/2, 24 ms at 1/4, and 18 ms at 1/8, and 4:2:2 and 4:4:4 encodings showed the same slow half scale. Progressive decodes got faster at every scale, 101 ms at full size to 90 ms at 1/2. The 100-megapixel ceiling bounds the CPU a small, highly compressed source can demand, since every row still has to be inflated.
- **D18. An 88 MiB heap budget, checked before decoding and while encoding (2026-12-20).** Counting allocations natively gives the same peak as in WebAssembly, and the wasm heap measured 2–18% above that peak, from fragmentation. With the budget at 88 MiB, a request's heap stays under about 104 MiB, leaving room for the runtime within 128 MB. The host copies of the body count twice because the Worker hands one buffer to both the response and the cache, and nothing guarantees the runtime's tee shares it. Estimating from the header refuses impossible requests before they cost anything. Capping the encoder catches outputs that compress worse than expected, without assuming a ratio. The estimate's per-stage byte counts are calibrated against measured peaks, and AC-S20's test keeps them honest.
- **D13. Licensed Apache-2.0 alone (2026-12-20, revised 2026-12-20).** The repository started as MIT OR Apache-2.0, the Rust ecosystem's convention for libraries. But under a dual license a user can choose MIT and step outside Apache-2.0's patent grant and its patent-retaliation clause, and the dual license's main benefit, GPLv2 compatibility, matters for libraries that others link, not for a service that people deploy. Apache-2.0 alone keeps the explicit patent grant binding on everyone. The repository has no NOTICE file, so redistributors only keep the license and mark files they change.
- **D19. Quality grades come from standard tools, with no third-party accounts (2026-12-21).** Scorecard, CodeQL, cargo-deny, and cargo-llvm-cov are what OpenSSF, GitHub, and the Rust ecosystem use, and none needs a sign-up, so forks get the same checks for free. Coverage is published to a branch of this repository rather than to Codecov for the same reason, and the job that writes it holds `contents: write` alone, at the job level. Actions are pinned to full commit SHAs, with the version they resolve to in a trailing comment, and Dependabot keeps both current (amended 2026-12-21). A tag can be moved to different code after review, and a SHA can't, which is what Scorecard's Pinned-Dependencies check measures. Where a tag also chose a toolchain or tool (`dtolnay/rust-toolchain@stable`, `taiki-e/install-action@cargo-llvm-cov`), that choice moves to the action's input. Performance has no comparable standard grade. Speed and memory are covered by the memory tests (§4.4) and the profiling steps in the verify skill instead.
- **D20. The coding agent keeps the Best Practices answers current, and the maintainer saves them (2026-12-21).** The badge site can't be written from CI: only a signed-in maintainer can save an entry, so it's the one quality grade tied to an account (an exception to D19), and a fork needs its own entry. The answers live in `.bestpractices.json` so they're reviewed and versioned like code, and Claude, the coding agent that maintains this repository, updates them whenever a change affects one. It turns the file into proposal URLs (the site's documented way for tools to suggest answers), and the maintainer opens them, reviews, and saves. Two passing criteria, `know_secure_design` and `know_common_errors`, ask what the maintainer knows, so they're left out of the file and answered by the maintainer directly. The project deploys continuously from `main` with no numbered releases, so `release_notes` is answered N/A and `version_semver` and `version_tags` are Unmet. Cutting tagged releases with notes would meet all three.

<div align="center">
  <img src="assets/icon.svg" alt="Image Proxy logo" width="64" height="64">
  <h1>Image Proxy<br><sub>Image Transforms by URL on Cloudflare Workers</sub></h1>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/tests.yml"><img src="https://img.shields.io/github/actions/workflow/status/lukehollenback/image-proxy/tests.yml?branch=main&amp;label=tests" alt="Tests"></a>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/lint.yml"><img src="https://img.shields.io/github/actions/workflow/status/lukehollenback/image-proxy/lint.yml?branch=main&amp;label=lint" alt="Lint"></a>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/coverage.yml"><img src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Flukehollenback%2Fimage-proxy%2Fbadges%2Fcoverage.json" alt="Coverage"></a>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/dependencies.yml"><img src="https://img.shields.io/github/actions/workflow/status/lukehollenback/image-proxy/dependencies.yml?branch=main&amp;label=dependencies" alt="Dependencies"></a>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/fuzz.yml"><img src="https://img.shields.io/github/actions/workflow/status/lukehollenback/image-proxy/fuzz.yml?branch=main&amp;label=fuzz" alt="Fuzz"></a>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/codeql.yml"><img src="https://img.shields.io/github/actions/workflow/status/lukehollenback/image-proxy/codeql.yml?branch=main&amp;label=CodeQL" alt="CodeQL"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/lukehollenback/image-proxy"><img src="https://img.shields.io/ossf-scorecard/github.com/lukehollenback/image-proxy?label=openssf%20scorecard" alt="OpenSSF Scorecard"></a>
  <a href="https://www.bestpractices.dev/projects/18458"><img src="https://img.shields.io/cii/level/18458?label=openssf%20best%20practices" alt="OpenSSF Best Practices"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/lukehollenback/image-proxy?label=license" alt="License"></a>
</div>

Image Proxy fetches an image from an allowed source and returns it with rounded corners, resizing, or a format change, all chosen in the URL. READMEs, web pages, and emails can use transformed images with no build step, including on GitHub, where CSS `border-radius` isn't available.

It's written in Rust, compiled to WebAssembly, and runs on Cloudflare Workers. Every result is cached by Cloudflare's edge, by browsers, and by image proxies like GitHub's camo, so each transform runs rarely.

Anyone can deploy their own instance with their own allowlist of image sources. The behavior is specified in [`docs/specs/image-proxy.md`](docs/specs/image-proxy.md), and every acceptance criterion there has a test.

## Using It

Put the options first and the source URL last, exactly as it is, query string included:

```
https://{your-deployment}/{options}/{source-url}
```

For example, rounded corners on a screenshot in a GitHub README, where CSS `border-radius` isn't available:

```markdown
![Screenshot](https://image-proxy.example.com/r=16,w=800/https://raw.githubusercontent.com/you/repo/main/docs/screenshot.png)
```

Options are comma-separated `key=value` pairs, or `_` for none. Each has a short and a long key.

| Key | Long Key | Values | Default | What It Does |
| --- | --- | --- | --- | --- |
| `w` | `width` | 1–4096 | source width | Output width in CSS pixels. |
| `h` | `height` | 1–4096 | source height | Output height in CSS pixels. |
| `fit` | `fit` | `contain`, `cover`, `fill` | `contain` | How `w` and `h` are both honored: fit inside, fill and crop the center, or stretch. |
| `filter` | `filter` | `lanczos3`, `mitchell`, `catmull-rom`, `bilinear`, `hamming`, `gaussian`, `box`, `nearest` | `lanczos3` | Resampling algorithm. |
| `dpr` | `dpr` | 1–4 | `1` | Device pixel ratio. Multiplies `w`, `h`, and a pixel `r`, for sharp images on high-density screens. |
| `r` | `radius` | 0–4096, or `0p`–`50p` | `0` | Corner radius in CSS pixels, or percent of the shorter side. `50p` makes a circle or pill. |
| `bg` | `background` | `fff`, `1a2b3c` | none | Flattens onto this color, so corners are colored instead of transparent. |
| `f` | `format` | `auto`, `png`, `jpeg`, `webp` | `auto` | Output format. `auto` keeps opaque JPEGs as JPEG and makes everything else PNG. WebP is lossless. |
| `q` | `quality` | 1–100 | `85` | JPEG quality. |
| `v` | `version` | short token | none | Changes only the cache key, to force a refresh. |

A few behaviors worth knowing:

- **The radius applies after resizing.** `r=16,w=800` gives 16-pixel corners on the 800-pixel output, and `dpr=2` doubles both, so corners look the same at display size.
- **Rounded corners need transparency.** Without `bg`, the output is PNG even when the source is a JPEG. `f=jpeg` with a radius needs a `bg` color.
- **Some images redirect to the original.** SVG, AVIF, and other formats the proxy can't decode always redirect to the source, so the page still shows something. Animated GIFs, animated WebP, and APNG pass through unchanged with no options (`_`) and redirect when you ask for a transform.
- **Results are cached for a day.** When a source changes, add or bump `v` (`v=2`) to see it right away. That also busts GitHub's camo cache, because the URL changes.

`GET /` on a deployment lists the options.

## How It Fits Together

```
browser / camo / email proxy
        │  GET /r=16,w=800/https://raw.githubusercontent.com/…
        ▼
Cloudflare Worker (Rust → WebAssembly)
        ├─ parse options and source URL, check the allowlist
        ├─ edge cache hit? → return it (no fetch, no decode)
        ├─ fetch the source (redirects re-checked, 20 MiB cap, 10 s deadline)
        ├─ decode (smaller when it can) → orient → resize → round corners → flatten → encode
        └─ respond, and store in the edge cache in the background
```

| Piece | What It Holds |
| --- | --- |
| `crates/core` | All behavior: URL and option parsing, the allowlist, fetching with redirects, the transform pipeline, headers, caching decisions, and errors. Plain Rust with no Workers dependency, so it tests natively. |
| `crates/worker` | Thin `workers-rs` glue that plugs Workers `fetch` and the Cache API into the core handler. |
| `docs/specs/image-proxy.md` | The spec: goals, behavior, acceptance criteria, and resolved decisions. Code and tests cite it. |

## Big Images

A Worker has 128 MB of memory, and a decoded 16-megapixel image already takes 48 to 64 MB of it. So the proxy caps what it decodes at 16 megapixels, not what the source declares. When the output is much smaller than the source, two techniques decode it smaller, which is how a 45-megapixel photo can still become a README thumbnail.

- **Shrink-on-load for JPEG.** A JPEG stores each 8×8 block of pixels as frequencies. The decoder can rebuild each block at 4×4, 2×2, or 1×1 instead, from the same data, so a 1/4- or 1/8-scale image comes straight out of the file and the full-size one never exists. The proxy uses the smallest scale that still leaves twice the output's size, then the requested `filter` does the final resample. Half scale is used only when a full decode wouldn't fit, because measured, the decoder's half-scale path is slower than a full decode.
- **Streaming for PNG.** A PNG is compressed rows. The proxy inflates one row at a time and adds it into running sums, one per column, then averages each k×k block into one pixel, with alpha premultiplied so transparent edges don't darken. Only one row of sums and the small result are ever in memory. Interlaced PNGs store pixels out of order, so they decode at full size.

Each one reads the source's header first, so the output's size and crop are computed from the full image and come out the same either way. `filter=nearest` always decodes at full size, so its output pixels stay exact copies of source pixels. Progressive JPEGs still shrink, but their decoder holds every coefficient at full size, so they count toward the 16-megapixel cap at full size. Baseline JPEG and non-interlaced PNG sources may declare up to 100 megapixels, which also bounds how much inflating a small, highly compressed file can demand.

Both are mostly about memory, and speed follows the pixel count. Measured natively, best of 7 runs, with peak memory for the whole process:

| Source | Request | Before | After |
| --- | --- | --- | --- |
| 3840×1725 JPEG | `w=200,r=16` | 31 ms, 27 MB | 18 ms, 8 MB |
| 3840×1725 JPEG | `w=800,r=16` | 33 ms, 33 MB | 34 ms, 33 MB (full decode, by design) |
| 3840×1725 progressive JPEG | `w=200,r=16` | 105 ms, 47 MB | 88 ms, 26 MB |
| 3840×1725 PNG | `w=200,r=16` | 57 ms, 34 MB | 50 ms, 15 MB |
| 3840×1725 PNG | `w=800,r=16` | 60 ms, 41 MB | 62 ms, 25 MB |
| 7680×3450 JPEG, 26 MP | `w=800,r=16` | refused, too large | 82 ms, 28 MB |
| 7680×3450 PNG, 26 MP | `w=800,r=16` | refused, too large | 248 ms, 40 MB |

Inflating every row is most of a PNG's cost, so streaming saves memory more than time. WebAssembly in a Worker runs two to three times slower than these numbers, and an uncached request also waits for the fetch. A 45-megapixel Wikimedia original to `w=800` took about 1 second end to end in local workerd, most of it downloading the file.

### A Memory Budget per Request

Capping decoded pixels wasn't enough. Measured in WebAssembly, a rounded 16-megapixel photo at full size peaked at 192 MB, because the pipeline held several full-size copies at once: the decoded RGB image and an RGBA copy for the corners, a premultiplied copy for resizing, a growing buffer for the encoded PNG, and the response body twice, once to send and once to cache. A Worker that goes over 128 MB is killed along with whatever else it was serving.

Now each request holds one copy of the image at a time, and the proxy checks a budget before decoding anything:

- **One copy at a time.** The source bytes are freed once decoded. Alpha is premultiplied in place, corners are cut and backgrounds flattened in place, and an opaque image's rounded PNG gets its alpha channel row by row as it's written. The encoder writes into fixed-size chunks rather than a doubling buffer, and the response body exists once, teed to the cache.
- **A budget, checked up front.** From the header alone, the proxy estimates the request's peak: the largest of fetching, decoding, resizing, and encoding, plus the host's copies of the body. Over 88 MiB, it returns 422 before allocating a pixel. The encoder may only use what the budget leaves, and stops with a 422 if the output outgrows it. The estimate's per-stage byte counts are calibrated against measured peaks, and a test checks it stays above the real peak across every source format, size, and output format.

Measured in WebAssembly under wasmtime, the heap's high-water mark (which also includes the profiler's own copy of the source file):

| Source | Request | Before | After |
| --- | --- | --- | --- |
| 3840×1725 JPEG | `r=16` (full size) | 88 MB | 35 MB |
| 4900×3240 JPEG | `w=800,r=16` | 67 MB | 63 MB |
| 4900×3240 JPEG | `w=2000,r=16` | not measured | 81 MB |
| 4900×3240 JPEG | `w=4096,r=16` | 129 MB | 422, needs about 117 MiB |
| 4900×3240 JPEG | `r=16` (full size) | 192 MB | 422, the PNG would be over the 13 MiB left |
| 4900×3240 progressive JPEG | `w=800,r=16` | 136 MB | 422, needs about 133 MiB |
| 4900×3240 transparent PNG | `w=4096,r=16` | 256 MB | 422, needs about 155 MiB |

Every request over 128 MB before is now a clear 422 instead of a crashed Worker, and asking for a smaller `w` makes it work. A README image rarely needs more than 2000 pixels across.

## Safety

The proxy is built to run on a personal domain without becoming an open relay:

- **It fetches only allowlisted sources.** Each deployment sets `ALLOWED_SOURCES`, and there's no default. Entries can be scoped to a path, so `raw.githubusercontent.com/you/` allows only your own repositories. Redirects are re-checked against the list, and the proxy never fetches itself.
- **It only returns images.** Sources are identified by their bytes, not their `Content-Type`. Anything that isn't PNG, JPEG, GIF, or WebP is rejected or redirected, and SVG is never served from the proxy's domain.
- **It forwards nothing from the visitor.** Upstream requests carry only a fixed `User-Agent` and `Accept`, never cookies or credentials.
- **It has hard limits.** Sources must be under 20 MiB and at most 16384 pixels per side, a decode holds at most 16 megapixels, and outputs are at most 4096 pixels per side. Each request must also fit an 88 MiB memory budget, estimated before decoding, so no request can exhaust a Worker's 128 MB. Big Images above explains how larger sources still fit.

## Deploy Your Own

You need a Cloudflare account. The free plan works: the author's own deployment has run on it since release without issues. Cloudflare does document a [limit of 10 ms of CPU per request](https://developers.cloudflare.com/workers/platform/limits/#cpu-time) there, and decoding a large image can take longer than that, so if uncached requests start failing with Cloudflare's error 1102, move to the Workers Paid plan ($5 a month). You also need Rust with the `wasm32-unknown-unknown` target and Node.js.

```bash
git clone https://github.com/lukehollenback/image-proxy.git
```

```bash
cd image-proxy && rustup target add wasm32-unknown-unknown
```

```bash
npx wrangler login
```

```bash
npx wrangler deploy
```

`wrangler deploy` runs the build (it installs `worker-build` and compiles the Worker) and uploads it. Then, in the Cloudflare dashboard:

1. **Set `ALLOWED_SOURCES`.** In the Worker's settings, under Variables and Secrets, add `ALLOWED_SOURCES` as a text variable. Until it's set, every request except `GET /` returns a 500 that says so. `wrangler.toml` has `keep_vars = true`, so later deploys keep it.
2. **Attach a domain.** Under Domains & Routes, add a Custom Domain such as `image-proxy.example.com`. `wrangler.toml` has `workers_dev = false` and no routes, so the domain you add in the dashboard stays put.

`ALLOWED_SOURCES` is a comma-separated list. Whitespace and line breaks around entries are fine.

| Entry | Allows |
| --- | --- |
| `example.com` | Exactly that host, any path. |
| `*.example.com` | Any subdomain of `example.com`, but not `example.com` itself. |
| `raw.githubusercontent.com/you/` | That host, only under the path prefix. The prefix must end in `/`. |

A typical value for README images on GitHub:

```
raw.githubusercontent.com/you/,github.com/you/,github.com/user-attachments/,private-user-images.githubusercontent.com,avatars.githubusercontent.com
```

Keep deployment values out of `wrangler.toml`: a test fails if it gains `vars` or `routes`.

### Deploying From GitHub Actions

The `deploy` workflow runs the tests and then deploys on every push to `main`, or when you run it by hand from the Actions tab. It does nothing until you opt in, so forks don't try to deploy. In your repository's settings, under Secrets and variables → Actions, add:

| Name | Kind | Value |
| --- | --- | --- |
| `CLOUDFLARE_API_TOKEN` | Secret | An API token made from Cloudflare's "Edit Cloudflare Workers" template. |
| `CLOUDFLARE_ACCOUNT_ID` | Variable | Your Cloudflare account ID. Setting it turns deploys on. |
| `ALLOWED_SOURCES` | Variable, optional | Your allowlist. When set, every deploy applies it, so GitHub becomes the place you edit it. When unset, the value in the Cloudflare dashboard is kept. |

You still attach the custom domain once in the dashboard.

## Quality Grades

Every push is graded by tools the industry already relies on, and the badges above show the latest result on `main` (spec §2.5):

| Badge | Tool | What it grades | Green when |
| --- | --- | --- | --- |
| tests | `cargo test` | Every acceptance criterion in the spec has a test, including the memory-budget tests. | Every test passes on `main`. |
| lint | `rustfmt`, Clippy | Formatting, and Clippy for the core crate natively and the Worker for WebAssembly. | `rustfmt` would change nothing, and neither crate has a single warning. |
| coverage | cargo-llvm-cov | Lines of the core crate the tests run, measured by LLVM. | It shows the percentage, brightgreen from 90%. CI fails below 95%, so a change that drops under it can't merge. |
| dependencies | cargo-deny | RustSec security advisories, licenses compatible with Apache-2.0, and crates only from crates.io. It also runs daily. | No dependency has an open advisory (one unmaintained-crate notice is ignored, with its reason in `deny.toml`), every license is on the allowlist, and every crate comes from crates.io. |
| fuzz | cargo-fuzz (libFuzzer) | Random and mutated URLs, options, and image bytes, checking that nothing panics or hangs. It found its first bug in under a minute: `r=0p` shared the passthrough's cache key. | Each target runs for a minute on pull requests and `main`, and 30 minutes weekly, without a crash or a 10-second hang. |
| CodeQL | GitHub CodeQL | Static analysis of the Rust code and of the workflows, for injection and other flaws. | Both analyses complete. Alerts go to code scanning, and `main` refuses a pull request that adds a high-severity alert. |
| openssf scorecard | OpenSSF Scorecard | The repository's security practices: token permissions, pinned actions, dependency updates, static analysis, fuzzing, branch protection, code review, and more. | A score from 0 to 10, not pass or fail. Three checks hold it down for now. Code-Review needs a second person to approve pull requests, Maintained scores 0 until the repository is 90 days old, and Contributors counts people from several organizations. |
| openssf best practices | OpenSSF Best Practices | The project's own answers to the OpenSSF's checklist of open source practices, kept in `.bestpractices.json`. | "Passing" once every MUST criterion is met, every SHOULD is met or justified, and every SUGGESTED is answered. Until then it shows "in progress". Silver and gold add stricter criteria, and gold needs more than one maintainer. |

There is no comparably standard grade for performance. Speed and memory are covered by the memory-budget tests and the profiler described in Big Images.

## Development

```bash
cargo test -p image-proxy-core
```

```bash
cargo clippy -p image-proxy-core --all-targets -- -D warnings
```

```bash
cargo clippy -p image-proxy-worker --target wasm32-unknown-unknown -- -D warnings
```

The dependency and coverage checks need `cargo install --locked cargo-deny cargo-llvm-cov` once.

```bash
cargo deny check
```

```bash
cargo llvm-cov -p image-proxy-core --ignore-filename-regex 'fixtures\.rs$'
```

Fuzzing needs nightly Rust and `cargo install --locked cargo-fuzz`. Run a target (`route`, `options`, or `transform`) from `crates/core`:

```bash
cargo +nightly fuzz run transform fuzz/corpus/transform fuzz/seeds/transform -- -max_total_time=60
```

To run the Worker locally, copy `.dev.vars.example` to `.dev.vars` (git-ignored), set your allowlist, and start the dev server. Restart it after changing `.dev.vars`.

```bash
npx wrangler dev
```

To time the transform pipeline on a local image (native, so WebAssembly on Workers runs somewhat slower):

```bash
cargo run --release -p image-proxy-core --example profile -- path/to/image.jpg w=800,r=16
```

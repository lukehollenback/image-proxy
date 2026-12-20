<div align="center">
  <img src="assets/icon.svg" alt="Image Proxy logo" width="64" height="64">
  <h1>Image Proxy<br><sub>Image Transforms by URL on Cloudflare Workers</sub></h1>
  <a href="https://github.com/lukehollenback/image-proxy/actions/workflows/tests.yml"><img src="https://img.shields.io/github/actions/workflow/status/lukehollenback/image-proxy/tests.yml?label=tests" alt="Tests"></a>
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License: MIT OR Apache-2.0"></a>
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
        ├─ decode → orient → resize → round corners → flatten → encode
        └─ respond, and store in the edge cache in the background
```

| Piece | What It Holds |
| --- | --- |
| `crates/core` | All behavior: URL and option parsing, the allowlist, fetching with redirects, the transform pipeline, headers, caching decisions, and errors. Plain Rust with no Workers dependency, so it tests natively. |
| `crates/worker` | Thin `workers-rs` glue that plugs Workers `fetch` and the Cache API into the core handler. |
| `docs/specs/image-proxy.md` | The spec: goals, behavior, acceptance criteria, and resolved decisions. Code and tests cite it. |

## Safety

The proxy is built to run on a personal domain without becoming an open relay:

- **It fetches only allowlisted sources.** Each deployment sets `ALLOWED_SOURCES`, and there's no default. Entries can be scoped to a path, so `raw.githubusercontent.com/you/` allows only your own repositories. Redirects are re-checked against the list, and the proxy never fetches itself.
- **It only returns images.** Sources are identified by their bytes, not their `Content-Type`. Anything that isn't PNG, JPEG, GIF, or WebP is rejected or redirected, and SVG is never served from the proxy's domain.
- **It forwards nothing from the visitor.** Upstream requests carry only a fixed `User-Agent` and `Accept`, never cookies or credentials.
- **It has hard limits.** Sources must be under 20 MiB and 16 megapixels, and outputs at most 4096 pixels per side, so no request can exhaust a Worker's 128 MB of memory.

## Deploy Your Own

You need a Cloudflare account on the Workers Paid plan ($5 a month). The free plan's 10 ms of CPU per request is too little for image decoding. You also need Rust with the `wasm32-unknown-unknown` target and Node.js.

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

To run the Worker locally, copy `.dev.vars.example` to `.dev.vars` (git-ignored), set your allowlist, and start the dev server. Restart it after changing `.dev.vars`.

```bash
npx wrangler dev
```

To time the transform pipeline on a local image (native, so WebAssembly on Workers runs somewhat slower):

```bash
cargo run --release -p image-proxy-core --example profile -- path/to/image.jpg w=800,r=16
```

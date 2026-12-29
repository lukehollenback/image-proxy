---
name: verify
description: How to build, test, and runtime-verify a change to image-proxy, including the local Workers smoke test and what was learned the hard way. Use before committing or reporting a change as done.
---

# Verify a Change

The spec in `docs/specs/image-proxy.md` is the source of truth. A change is verified when every step below passes.

## Static Checks and Tests

Run from the repository root:

```bash
cargo fmt --check
```

```bash
cargo clippy -p image-proxy-core --all-targets -- -D warnings
```

```bash
cargo clippy -p image-proxy-worker --target wasm32-unknown-unknown -- -D warnings
```

```bash
cargo test -p image-proxy-core
```

Then the dependency and coverage gates, as CI runs them (spec §2.5). Install the tools once with `cargo install --locked cargo-deny cargo-llvm-cov` and `rustup component add llvm-tools-preview`.

```bash
cargo deny check
```

```bash
cargo llvm-cov -p image-proxy-core --ignore-filename-regex 'fixtures\.rs$' --fail-under-lines 95
```

`cargo deny check` fails on any RustSec advisory, including "unmaintained" notices. Ignore one in `deny.toml` only when no upgrade exists, with the reason and when to drop it, as for chrono through `worker`. A new dependency with a license missing from `deny.toml`'s allow list fails too; add the license only if it is compatible with Apache-2.0.

When a change touches parsing, sniffing, decoding, or the transform, fuzz the affected targets for a minute each (AC-E5). It needs `rustup toolchain install nightly --profile minimal` and `cargo install --locked cargo-fuzz`. Run from `crates/core`; the corpus directory comes first so new inputs go there, not into the committed seeds:

```bash
cargo +nightly fuzz run transform fuzz/corpus/transform fuzz/seeds/transform -- -max_total_time=60 -timeout=10
```

A crash leaves its input in `fuzz/artifacts/<target>/`; `cargo +nightly fuzz run <target> <that file>` replays it. Turn each crash into a unit test that cites the criterion it broke, then fix the code. The fuzz crate is its own workspace, so `cargo fmt --manifest-path crates/core/fuzz/Cargo.toml` formats it.

The worker crate is `cdylib`-only glue and has no native tests. Lint it for `wasm32-unknown-unknown`, because that is the only target it builds for.

## Acceptance-Criterion Coverage

Every criterion id in the spec is cited by at least one test. This lists any that aren't (empty output → full coverage):

```bash
comm -23 <(grep -oE "AC-[A-Z]+[0-9]+" docs/specs/image-proxy.md | sort -u) <(grep -rhoiE "ac[-_][a-z]+[0-9]+" crates | tr 'a-z_' 'A-Z-' | sort -u)
```

## Runtime Smoke Test in workerd

1. Copy `.dev.vars.example` to `.dev.vars` and list hosts the test will fetch from, such as `raw.githubusercontent.com,avatars.githubusercontent.com,github.com`.
2. Start the dev server. It runs the `[build]` command first, which takes about a minute.

```bash
npx -y wrangler@4 dev --port 8787 --ip 127.0.0.1
```

3. Check, against `http://127.0.0.1:8787`:
   - `GET /` → 200 usage text.
   - `/r=24,w=200,bg=e03030/https://github.com/<user>.png` → 200 PNG. This also exercises a redirect from `github.com` to `avatars.githubusercontent.com`. Open the PNG and look at the corners.
   - The same URL again → `X-Cache: HIT` (Cache API round trip).
   - A non-allowlisted host → 403. An unknown option → 400.

## Performance

`cargo run --release -p image-proxy-core --example profile -- <image> [options]` times the pipeline natively and reports the best of 7 runs. WebAssembly in workerd runs about two to three times slower. Reference points (2026-12-20, spec D15 and D17): a 3840×1725 JPEG with `w=800,r=16` takes about 34 ms natively and 0.17 s end to end in local workerd including the fetch, and with `w=200,r=16` about 18 ms. A 7680×3450 JPEG with `w=800,r=16` takes about 82 ms. The README's Big Images table has the full set.

To compare against the previous commit, build the profiler in a worktree of it (`git worktree add <dir> HEAD~1`), copy the current `examples/profile.rs` in, and run both on the same files. ImageMagick's `convert` is installed and makes test sources: `-interlace JPEG` for progressive, `-sampling-factor 1x1` for 4:4:4, and `-resize 200%` for big ones.

### Memory

A Worker gets 128 MB, and WebAssembly memory only grows, so a request's peak is the wasm heap's high-water mark. Measure it by building the profiler for WASI and running it under wasmtime, which reports the memory size after the run. Use the `wasm32-wasip1` target, which is the same allocator family as the Worker:

```bash
rustup target add wasm32-wasip1 && cargo build --release -p image-proxy-core --example profile --target wasm32-wasip1
```

Then run it with this script, saved anywhere outside the repository (`uv run --no-project --with wasmtime python -I wasm-memory.py <profile.wasm> <dir> <file> <options>`):

```python
import sys, wasmtime
wasm, d, f, o = sys.argv[1:5]
engine = wasmtime.Engine(); store = wasmtime.Store(engine)
cfg = wasmtime.WasiConfig(); cfg.argv = ["profile", "/d/" + f, o]; cfg.preopen_dir(d, "/d"); cfg.inherit_stdout()
store.set_wasi(cfg)
linker = wasmtime.Linker(engine); linker.define_wasi()
instance = linker.instantiate(store, wasmtime.Module.from_file(engine, wasm))
try:
    instance.exports(store)["_start"](store)
except wasmtime.ExitTrap:
    pass
print(f"wasm memory {instance.exports(store)['memory'].data_len(store) / 1048576:.0f} MB")
```

The profiler prints the transform's peak heap, counted by `crates/core/tests/support/peak_alloc.rs`, beside the memory estimate's figure for the same encoded size (spec §4.4). The counted peak is the same natively and in wasm; the wasm heap's high-water mark runs 2–18% above it from fragmentation, plus the profiler's own copy of the source file. A request over the 88 MiB budget fails with its 422; pass a third argument, a budget in MiB such as `1000`, to run it anyway and see how far over it is.

When a change touches decoding, resizing, or encoding, run the profiler natively on a few large sources and check the estimate stays above the measured peak. `crates/core/tests/memory_budget.rs` (AC-S20) checks the same across a matrix of small sources, so a stage the estimate misses shows up there first. Native peak RSS is not a substitute: it read 22% low for a full-size rounded 16-megapixel JPEG.

## Learned the Hard Way

- **The options fuzzer found a cache-key bug in its first minute.** `r=0p` canonicalized to `_` but still counted as a transform, so it could cache a re-encoded image under the passthrough's key. Property checks inside fuzz targets, such as the canonical form parsing back to the same options, catch bugs that a no-panic check alone misses.

- **Workflow actions are pinned to commit SHAs (D19).** A new or changed `uses:` takes a 40-character SHA with the version in a trailing comment (`@<sha> # v4`), or Scorecard's Pinned-Dependencies drops. Resolve a tag with `gh api repos/OWNER/REPO/commits/TAG --jq .sha`. This session can't read other repositories, so ask the user to run it. Where the tag picked a toolchain or tool, pass it as an input instead (`toolchain: stable`, `tool: cargo-llvm-cov`).
- **Keep `.bestpractices.json` true (D20).** When a change makes an answer untrue (releases start, a crypto dependency appears, a check is removed), update the file in the same pull request. After it merges, give the maintainer proposal URLs to review and save. This prints them, split in two to keep each URL near 6 KB (the site documents no limit, but servers commonly cap a request line at 8 KB), with `overrides=*` so they replace earlier answers:
  `jq -r '[to_entries[] | "\(.key)=\(.value|@uri)"] | [range(0; length; 66) as $i | .[$i:$i+66] | join("&")] | .[] | "https://www.bestpractices.dev/en/projects/18458/passing/edit?overrides=%2A&" + .' .bestpractices.json`
- **Badges and Scorecard read `main`.** GitHub's license detection, the workflow badges (`?branch=main`), the coverage file on the `badges` branch, and Scorecard's published score all come from the default branch. On a feature branch they show nothing new until it merges. Licensee (`gem install licensee`, then `licensee detect .`) checks the license locally the way GitHub does.

- **CI lints with the latest stable Rust, which can be newer than the local toolchain.** Clippy 1.100 flagged `chunks_exact` with a constant size that 1.97 accepted, and failed CI. When the local `rustc --version` is older than CI's (the "Run dtolnay/rust-toolchain" step of the tests log prints it), install that version with `rustup toolchain install <version> --profile minimal -c clippy -t wasm32-unknown-unknown` and run both clippy commands with `cargo +<version>`.

- **Unoptimized tests take minutes.** The memory and transform tests run codecs and pixel loops on real images, so the workspace's dev profile builds at `opt-level = 1` and dependencies at 3. Without that, `memory_budget.rs` alone took 145 s; with it, about 7.
- **fast_image_resize's filter weights are real memory.** It keeps each output pixel's weights per axis as `f64` plus normalized copies, up to a megabyte for a large downscale. The estimate's resize stage missed them by 0.3–0.7 MiB until it counted them.
- **The png crate's `into_stream_writer` needs a `'static` writer.** To stream into a borrowed writer, use `stream_writer_with_size` on the `Writer`, then call the `Writer`'s own `finish`.

- **`.dev.vars` is read only at startup.** Restart `wrangler dev` after editing it, or requests keep the old allowlist.
- **Cargo's resolver honors `rust-version`.** With `resolver = "3"`, a low `rust-version` silently holds dependencies back. A `rust-version` of 1.85 kept `worker` at 0.8, which `worker-build` 0.9 refuses to build. Keep `rust-version` at the toolchain actually used.
- **`worker` and `worker-build` move together.** `worker-build` 0.9 refuses to build `worker` 0.10, and pull request checks don't run the wrangler build, so a Dependabot bump of `worker` passes CI and then fails the deploy. Change the `worker-build` version in `wrangler.toml` in the same pull request, and run the smoke test above.
- **Wikimedia returns 429 to `curl`'s default User-Agent** but serves the Worker's fetch. Its original-size files are often over 16 megapixels, so they return 422 at full size and work with a small `w` (spec §5.7). `Fronalpstock_big.jpg` (45 MP) is a good large-source test. Use its `/thumb/…/1280px-…` URLs for ordinary photo tests.
- **Default PNG compression was the bottleneck,** about 2 s for a full-size rounded photo. Check encoding time before blaming decode or resize.
- **Smaller decodes aren't always faster.** zune-jpeg's half-scale path measured slower than a full decode for baseline JPEGs in every chroma subsampling, so §5.7 uses it only to fit the memory cap. Time each decode stage before assuming a reduction pays.
- **Single timings on this machine vary by 30%.** Compare best-of-several runs, which the profile example already does.
- **Node's WASI runner segfaults** on some of these runs (Node 22), whatever the V8 flags. Use wasmtime.

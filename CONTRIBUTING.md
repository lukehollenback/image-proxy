# Contributing to Image Proxy

Bug reports, feature ideas, and pull requests are welcome. Discussion happens in English, in GitHub issues and pull requests.

## Reporting a Bug or Asking for a Feature

Open an issue at <https://github.com/lukehollenback/image-proxy/issues/new>. For a bug, include the proxy URL you requested, what you expected, and what came back (the status code, and the image or error body). If the source image is private, say what format and size it is instead.

Security problems are the exception → report them privately, as [SECURITY.md](SECURITY.md) describes, not in an issue.

## How a Change Lands

1. Fork the repository, and make your change on a branch.
2. Open a pull request against `main`. Every change reaches `main` through a pull request, and nothing merges until the required checks pass on a branch that is up to date with `main`: `lint`, `tests`, `coverage`, `dependencies`, `CodeQL`, and `fuzz`. The [README's Quality Grades](README.md#quality-grades) says what each one checks.
3. Keep each commit to one logical change, with a message that says why it was made, so the history reads as a log and any commit can be reverted alone.

The [README's Development section](README.md#development) has the commands to run every check locally.

## Requirements for a Contribution

- **The spec comes first.** [docs/specs/image-proxy.md](docs/specs/image-proxy.md) is the source of truth for what the proxy does. New behavior adds or amends acceptance criteria, each with an id like `AC-U19`, before the code changes. A bug fix says whether the spec was wrong, silent, or just not implemented.
- **Every acceptance criterion has a test that names its id.** New functionality comes with tests, and a failing test is fixed, never skipped or weakened. The core crate's line coverage stays at or above 95%.
- **Code passes `rustfmt` and Clippy with warnings as errors**, for the core crate natively and the Worker for WebAssembly.
- **No input makes the proxy panic or hang (AC-E5).** A change to route parsing, option parsing, or decoding gets a local run of the matching fuzz target.
- **New dependencies pass `cargo deny check`** → no open security advisories, licenses compatible with Apache-2.0, and crates only from crates.io.
- **Workflow actions are pinned to full commit SHAs**, with the version in a trailing comment (D19 in the spec).
- **Contributions are licensed under Apache-2.0**, the same as the project, as section 5 of the [LICENSE](LICENSE) says.

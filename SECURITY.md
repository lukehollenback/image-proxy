# Security Policy

## Reporting a Vulnerability

Report a vulnerability privately at https://github.com/lukehollenback/image-proxy/security/advisories/new (the repository's **Security** tab → **Report a vulnerability**), not in a public issue. Include the request URL or options that trigger it, the source image if one is involved, and what happens.

## What to Expect

- **Within 7 days** → an acknowledgment, and whether the report is accepted as a vulnerability.
- **Within 30 days** → a fix on `main` for an accepted vulnerability, or a plan with a date if it needs longer.
- **Disclosure** → once the fix is deployed, the advisory is published with credit to the reporter unless they prefer otherwise. Disclosure happens at 90 days at the latest, fixed or not, unless we agree on another date.

## Supported Versions

Only the latest commit on `main` is supported. Deployments update by redeploying from it.

## Scope

The proxy's security model is specified in [`docs/specs/image-proxy.md`](docs/specs/image-proxy.md) (§4 and Appendix A): the source allowlist, which headers go upstream, never serving SVG, and the memory and size limits. Reports that break any of these are in scope, as is any input that makes the proxy panic, hang, or exhaust a Worker's memory.

# Cloudflare Release download channel

Production Worker: `firmme-release-proxy`, custom domain `https://github.212900.xyz`. No token, environment variable, storage bucket, or GitHub App is needed. Only public GitHub release metadata and versioned release assets owned by `firmme` are reachable. No generic fetch endpoint or private repository credentials. `GET`/`HEAD` only; explicit single-byte Range supported; redirects followed internally only to permitted GitHub release asset hosts; cookies, credentials and Location are not relayed. Metadata is cached briefly; installation packages still use the existing client SHA-256, size, version, and applicable platform signing checks.

- `GET /repos/firmme/gdesk-client/releases/latest`
- `GET /firmme/gdesk-client/releases/download/v0.6.9/GDesk-Windows-x64.zip`
- `node --test worker.test.mjs` exercises allowlist, headers, redirects, ranges and errors.

Dashboard deployment: paste `worker.mjs` into `worker.js`, deploy, and add the custom domain in Domains. The live endpoint can be verified by downloading a public release and checking SHA-256 against the GitHub metadata. GitHub/Cloudflare client update source is independent of direct/system-proxy routing. iOS/iPadOS checks public release metadata only; distribution remains through the existing signed installation workflow.

2026-12-26 production check: HTTP 200 metadata v0.6.9; Windows ZIP 12,932,568 bytes, SHA256 `381f6a2b68642cd76027562195b56ccae0b48119342a4c07975ed538e0fe4ca2`, download 2.239 s on GUI7 (home global proxy enabled); Android Range 0-1023 HTTP 206, full length 6,222,464; foreign-owner metadata HTTP 403. Owner separately tested mobile data without Wi-Fi and reported fast speed.
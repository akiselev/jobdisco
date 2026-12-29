# Networkless public Chromium renderer (experimental)

The ordinary public HTTP path remains the first choice. A successful HTTP
response that is a JavaScript shell may need rendering. Do not switch the
public crawler to a persistent or user-authenticated Chrome profile, or
reinterpret an HTTP denial, robots restriction or outage as a JavaScript
requirement.

This prototype uses the host's Chromium and Node with bubblewrap on Linux.
Chromium is started with its own sandbox, a temporary profile, and a fresh
networkless namespace; the supervisor and browser have no user home or
project mount, no host network or browser connection, and no inherited
environment. The CDP pipe intercepts text requests and asks the host Rust
process for the response. The host uses the same public-only HTTPS/DNS
validator, robots policy, host pacing, interstitial detection and bounded
HTTP fetcher as the rest of jobdisco.

- Allow the registered document and same-origin public GET script, stylesheet,
  and data resources; a small explicit static code-CDN list is permitted.
- Block private destinations, alternate navigation, POST/form submissions,
  account paths, credential-like query strings, WebSockets, images and
  other unnecessary resource types. No clicks, automatic cookie consent,
  persistent cookies or arbitrary caller scripts.
- Do not follow unverified resource redirects. Require all non-analytics
  executable/data resources to succeed before returning a rendered DOM.
  Rendering is not by itself a complete listing receipt; the existing
  adapter must still validate job scope, count, identity and description.
- Limit events, concurrent mediated requests, response sizes and elapsed
  time. Keep the existing public-only session-mode rejection.

The experimental switch `JOBDISCO_PUBLIC_CHROME=1` enables this only for a
public-only Auto-mode HTML shell after the initial guarded HTTP request
has succeeded. It defaults off. Do not enable in production until the
target site's real public rendering, extraction completeness and
deployment isolation have been verified. This does not override any
access or robots decision.

## Tests

```sh
cargo test --locked
python tests/public_chrome_smoke.py
cargo test --locked live_public_chrome_ -- --ignored --nocapture
```

The synthetic smoke starts a host-loopback sentinel, verifies that the same
bubblewrap network namespace cannot connect, then supplies synthetic
public HTML and JavaScript to actual Chromium. The script renders a
listing, requests a private URL, and the broker denies it. No external
network request is made during the synthetic test. Real tests use the
public HTTP fetcher and temporary DBs; an unsupported site is a refusal,
not a verified empty list.

The user-facing app should keep normal source review/registration,
successful scan receipts and safe manual alternatives; no browser
fallback on the major iCIMS outage or ADP robots-login redirect.

## December 28 verification

- Synthetic Chromium JavaScript and private-loopback namespace smoke passed.
- Real public HTTPS smoke (`https://example.com/`) passed through the
  guarded host HTTP broker: 2 approved requests, 2,540 bytes.
- Toole Design's ordinary ApplicantPro JavaScript board did **not** complete:
  it exceeded the budget of 64 approved resource requests. Therefore this
  is a prototype, not a production-supported arbitrary-JS adapter. The
  next step is instrument resource multiplicity and implement per-render
  caching/deduplication of identical safe GET resources (including failed
  ones); then verify counts and pagination on an actual employer board.
  Do not increase request limits blindly, switch to a personal session or
  weaken robots/access checks. Existing direct HTML and JSON adapters
  remain the default.

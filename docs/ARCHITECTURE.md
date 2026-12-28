# Architecture

## Boundary

`jobdisco` is the discovery/corpus subsystem. It stops at a normalized, reviewable job record plus workflow metadata. Resume tailoring and application submission belong in `ai-job-search` and consume jobdisco through the CLI/JSON contract.

This separation is intentional: discovery is a long-running data maintenance problem, while tailoring/submission is a human-gated workflow problem.

## Process topology

One executable has two roles:

```text
agent / shell
    |
    | jobdisco CLI
    v
+--------------------+
| daemonkit client   |
+---------+----------+
          | authenticated local byte stream
          v
+------------------------------------------------+
| same jobdisco executable, daemon bootstrap     |
|                                                |
|  RPC dispatcher      periodic due scanner      |
|       |                     |                  |
|       +----------+----------+                  |
|                  v                             |
|              Scanner                          |
|        /         |          \                  |
|  ATS APIs    HTTP/generic   Playwright pool   |
|                  |             |               |
|                  +------+------|               |
|                         v                      |
|                       SQLite                   |
+------------------------------------------------+
```

`daemonkit` owns start/attach/restart/stop/repair and authenticated local transport. `jobdisco` owns the application protocol: one length-prefixed JSON request and one response per stream.

## Discovery layers

### 1. Common Crawl bootstrap

Common Crawl is for discovering tenant identifiers, not for continuously refreshing every job.

`ccdl` provides the index/columnar query and streaming capture model. The scanner searches known ATS host/domain families, runs each captured URL through the same URL detector used for live pages, and upserts `(ats, tenant_key)`.

The columnar backend is preferred for large host/domain families. CDX remains available for debugging/small scans.

### 2. Stable ATS adapters

A known tenant uses its cheapest stable public surface. Adapters return a complete `Vec<JobDraft>` for the current active set. Only after the adapter completes successfully does SQLite deactivate old unseen postings.

### 3. Generic static pages

Custom career sites are fetched with ordinary HTTP. `robots.txt` is consulted, the DOM is parsed, and schema.org JobPosting JSON-LD is preferred. Detail pages reached from job-like listing links have a conservative HTML fallback using canonical URL, heading, main content, and location metadata when JSON-LD is absent.

### 4. Browser rendering

If static HTML contains too little useful content and SPA indicators, `auto` promotes the request to Playwright. Explicit `browser` and `session` modes skip this heuristic.

The Node sidecar exists because Playwright's Node implementation is the most direct compatibility layer. It is not an application service: it is a small NDJSON subprocess supervised lazily by the Rust daemon.

## Browser session model

There are two Playwright modes:

- **managed**: worker launches Playwright Chromium headless;
- **session**: worker attaches to an already-running Chromium browser using CDP.

For session mode the browser's default context contains the logged-in cookies/local storage. Each request creates a new page in that context. The worker closes its page afterward but never closes the CDP-attached browser.

The built-in Chrome launcher uses a dedicated persistent profile and loopback debugging port. This avoids Chrome's restriction on remote-debugging the default profile and narrows the blast radius if an automation process is compromised.

## Scheduling

The daemon ticks every 30 seconds by default and selects tenants whose:

- `active = 1`;
- `next_scan_at` is null or due;
- `blocked_until` is null or expired.

A normal success schedules the tenant for the standard refresh interval (30 minutes by default). Failures exponentially back off. `429`/`403` also create host-level backoff, so several tenants sharing the same service host do not immediately repeat the failure.

## Concurrency

There are three concurrency controls:

1. scanner/global semaphore: number of tenant scans progressing at once;
2. HTTP global semaphore: total live target requests;
3. per-host semaphore + per-host request-start clock.

The final one is the important anti-blocking invariant. Global parallelism does not translate into burst traffic against a single site.

## Data semantics

A job has two orthogonal state axes:

- `active`: does the latest successful source snapshot still contain this posting?
- `status`: what is the user's workflow state for this opportunity?

A successful source poll may change `active`, normalized fields, raw payload, and content hash. It never overwrites `status`, tags, notes, or `first_seen_at`.

This means a submitted job can disappear from the employer's site without losing the fact that an application was submitted.

## Failure atomicity

A tenant poll follows:

```text
fetch all pages -> normalize all postings -> sanity-check completeness
    -> single SQLite transaction -> mark scan success
```

A mid-pagination network failure returns an error and leaves the prior active set intact. Generic crawling similarly rejects a pass when a detail fetch/parse fails, a page/job cap is exhausted, or the board yields no verifiable postings. A blank/challenged page is not an authoritative empty board. Explicit empty lists from valid complete ATS feeds remain acceptable; missing/malformed arrays or malformed required posting records are not. Incomplete scans preserve the last accepted active set and workflow metadata, and must not be presented as current availability.

## Extension points

Add a new ATS in three places:

1. `AtsKind`;
2. URL detection in `ats::detect_tenant`;
3. a complete list adapter in `ats::list_vendor_jobs`.

If the source does not have a stable public machine-readable contract, prefer `Generic` + browser extraction rather than adding a brittle undocumented API adapter.

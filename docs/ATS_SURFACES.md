# ATS discovery and polling surfaces

This file records the contracts implemented by `src/ats.rs`. The goal is to make pagination and source assumptions explicit so an agent can reason about coverage.

| ATS | Tenant fingerprint | Polling surface | Pagination | Notes |
|---|---|---|---|---|
| Greenhouse | `boards.greenhouse.io/{token}` / `job-boards.greenhouse.io/{token}` | `GET https://boards-api.greenhouse.io/v1/boards/{token}/jobs?content=true` | None documented for the public board list | Public GET. Full description/department data requested with `content=true`. |
| Lever | `jobs.lever.co/{site}` or EU host | `GET {api}/v0/postings/{site}?mode=json&skip=N&limit=100` | `skip` + `limit`, loop until short/empty page | Global and EU bases handled separately. |
| Ashby | `jobs.ashbyhq.com/{board}` | `GET https://api.ashbyhq.com/posting-api/job-board/{board}?includeCompensation=true` | Response is the current `jobs[]` list | Filters `isListed=false`; preserves apply URL and compensation summary. |
| Recruitee | `{tenant}.recruitee.com` | `GET https://{tenant}.recruitee.com/api/offers/` | Current observed endpoint returns offers collection | Ported from the existing `ai-job-search` tenant registry; treat as an observed public careers surface rather than a hard vendor API guarantee. |
| Teamtailor | `*.teamtailor.com` | `{careers-origin}/jobs.rss?per_page=500` | Feed size requested at 500 | If the feed reaches 500 rows, jobdisco refuses to treat it as a complete snapshot and falls back to the generic page crawler. |
| Personio | `{tenant}.jobs.personio.de` | `GET https://{tenant}.jobs.personio.de/xml?language=en` | XML is the open-position feed | Reads position id, office, department, descriptions, employment type and related fields. |
| Workable | `apply.workable.com/{subdomain}` | `GET https://www.workable.com/api/accounts/{subdomain}?details=true` | Public account endpoint returns `jobs[]` | `details=true` includes descriptions. |
| SmartRecruiters | `careers.smartrecruiters.com/{company}` | `GET /v1/companies/{company}/postings?limit=100&offset=N` then posting detail | `offset` + `limit=100` | Posting API uses `X-SmartToken`; when `JOBDISCO_SMARTRECRUITERS_TOKEN` is absent, jobdisco falls back to generic public careers-page extraction instead of failing the tenant. |
| Workday | `*.myworkdayjobs.com` | Generic rendered-page path | HTML links / JSON-LD / bounded page traversal | No undocumented CXS contract is embedded. |
| Generic | arbitrary career URL | HTTP or Playwright-rendered HTML | `rel=next`, visible Next links, load-more buttons, detail links | schema.org `JobPosting` is the normalization source when available. |

## Common Crawl discovery families

`scan common-crawl` searches these patterns with `ccdl`:

```text
boards.greenhouse.io          host
job-boards.greenhouse.io      host
jobs.lever.co                 host
jobs.eu.lever.co              host
jobs.ashbyhq.com              host
apply.workable.com            host
careers.smartrecruiters.com   host
recruitee.com                 domain
jobs.personio.de              domain
teamtailor.com                domain
myworkdayjobs.com             domain
```

The URL itself is enough to recover the tenant identifier for these hosted boards. Captures are not treated as current jobs; they only seed the live tenant registry.

## Normalized job schema

Every adapter produces:

```text
external_id
canonical_url
apply_url
company
title
description
location?
remote?
department?
employment_type?
compensation?
published_at?
raw
```

`raw` preserves the vendor payload when available. `content_hash` is computed from user-relevant normalized content at persistence time so future work can cheaply identify changed postings.

## Source references

Public contracts used by the implementation:

- Greenhouse Job Board API: `https://developers.greenhouse.io/job-board.html`
- Lever Postings API: `https://github.com/lever/postings-api`
- Ashby public Job Postings API: `https://developers.ashbyhq.com/docs/public-job-posting-api`
- Personio open positions XML: `https://developer.personio.de/docs/retrieving-open-job-positions`
- Workable public account jobs: `https://workable.readme.io/reference/jobs-1`
- Playwright `connectOverCDP`: `https://playwright.dev/docs/api/class-browsertype#browser-type-connect-over-cdp`
- Chrome remote-debugging profile change: `https://developer.chrome.com/blog/remote-debugging-port`

Recruitee and Teamtailor are retained from the already-working surfaces in `ai-job-search`; their adapter boundaries are intentionally isolated so they can be replaced without changing the corpus schema.

## Local public HTML adapters (December 28, 2026)

`public_boards.rs` recognizes explicit public employer endpoints before the
generic crawler:

- **Fuser** (`https://fuser.studio/careers`): the employer's own server-rendered
  role cards include a stable UUID, first-party detail URL and matching Ashby
  application form. Fetch only the same-origin first-party details and require
  one corresponding JobPosting JSON-LD record, employer, description and
  location. Do not call the denied Ashby API or the application form.
- **SAP SuccessFactors**: the official Teradyne and AMETEK search pages render
  job rows and an advertised count in the results table. This pilot is
  deliberately local: Teradyne Agoura Hills and AMETEK Rosemead, not global
  canvassing. It checks the count, contiguous pages, query scope, unique
  requisition IDs, and same-origin detail microdata/canonical identity.
  Any failed detail, count mismatch or missing page rejects the entire
  snapshot, keeping previous jobs active. Source location and actual posting
  location remain distinct. A confirmed 0-results layout is not yet handled;
  unknown/empty pages fail safely.
- The scanner still uses the same guarded HTTP fetcher, robots, DNS and
  interstitial detection; no credential or browser fallback. Explicit HTTP
  401/403 and 429 responses have a minimum host backoff, and error receipts
  preserve the causal reason instead of only an outer context string.

`cargo test --locked` runs offline tests. Opt in to the isolated live pilot
with `cargo test --locked live_public_board_adapters -- --ignored --nocapture`.
It creates a temporary SQLite database and calls the production Scanner with
public-only mode, one request per host at a time and at least a second
between same-host requests. It never uses or changes the deployed database.

Observed scope limitations in the December 28 investigation: five Workday
hosts (Huntington Health, Huntington Library, Labcorp, Crane, Danaher)
returned HTTP 429 for robots.txt; Taleo's robots URL returned a 404 page
explicitly stating access denied; the Paycom public career portal returned
a JS shell and its advertised detail API returned 401 without authentication;
the Ashby posting API robots URL returned 401. These are access-policy
failures, not evidence of no jobs. Do not bypass, substitute a different
credential, retry through another identity, or replace snapshots with empty
results. Public first-party employer listings may be used when independently
accessible; require genuine full job evidence before marking a scan successful.

Live pilot on December 28: Fuser 10, Teradyne Agoura Hills search 35,
AMETEK Rosemead search 4; all 49 returned complete detail records and were
stored in the isolated test database. Search-scoped counts are not necessarily
all local openings; rely on each posting's actual location and eligibility.

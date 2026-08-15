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

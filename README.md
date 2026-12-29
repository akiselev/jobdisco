# jobdisco

`jobdisco` is a local-first Rust CLI + background daemon for the discovery half of an AI job-search system.
It owns the durable corpus of ATS tenants and job postings; an agent can use the CLI as its stable interface instead of knowing how Common Crawl, Greenhouse, Lever, browser rendering, pagination, retries, or SQLite work.

The same `jobdisco` executable is both CLI and daemon. `daemonkit` owns lifecycle/authenticated local transport. SQLite lives in the platform/XDG application data directory and runs in WAL mode.

## What it does

- discovers ATS tenants from URLs and from Common Crawl using `ccdl` directly;
- polls public ATS job surfaces and normalizes postings;
- crawls generic/custom career pages using HTML + schema.org `JobPosting` JSON-LD;
- follows bounded pagination and job-detail links;
- escalates SPA/JS pages to Playwright only when static HTTP is insufficient;
- can attach Playwright to a Chrome/Chromium session that the user has logged into;
- maintains active/inactive posting state without destroying the user's workflow status;
- supports job status, tags, notes, search, export, and event history;
- runs a polite parallel scheduler in the background.

## Build

The project pins the exact `ccdl` and `daemonkit` revisions used during implementation.

```bash
cargo install --path .
jobdisco --help
```

## First run

For reviving an existing database and a cautious employer-first pilot, see [the revival guide](docs/REVIVE.md). Use `JOBDISCO_AUTO_SCAN=0` when starting a fresh daemon to keep background polling off while reviewing and importing sources.

Any command that needs the corpus transparently starts/attaches to the daemon:

```bash
jobdisco stats
jobdisco daemon status
jobdisco paths
```

Useful bootstrap sequence:

```bash
# 1. Mine recent Common Crawl captures for ATS tenant identifiers.
jobdisco scan common-crawl --crawl latest --only greenhouse,lever,ashby,workable

# 2. See what was found.
jobdisco tenant list

# 3. Poll due tenants immediately.
jobdisco scan due --limit 64

# 4. Give an agent the active job corpus as JSONL.
jobdisco job export --limit 100000 > jobs.ndjson
```

For a wider archive pass:

```bash
jobdisco scan common-crawl --crawl latest-4 --limit-per-family 500000
```

The Common Crawl command uses `ccdl`'s columnar Parquet backend by default. `--cdx` selects the CDX backend for smaller/debug queries.

## Agent-facing CLI contract

Machine-readable commands use `--json`; `job export` is always JSONL:

```bash
jobdisco --json tenant list --limit 10000
jobdisco --json job list --status new --limit 5000
jobdisco job export --status new --limit 100000
jobdisco --json job get job_...
jobdisco --json job status accepted job_a job_b job_c
jobdisco --json job tag job_a job_b --add interesting --add frontend
jobdisco --json job note job_a --text "Review compensation/location manually"
jobdisco --json stats
jobdisco --json events --limit 100
```

Workflow statuses are deliberately broader than discovery state:

`new -> accepted/rejected/deferred -> tailoring -> ready -> applying -> submitted`

with `blocked`, `closed`, and `withdrawn` available as terminal/exception states. A posting becoming inactive does **not** change its workflow status.

## Tenant commands

Known ATS URL:

```bash
jobdisco tenant add-url https://jobs.lever.co/acme --source manual
```

Manual/custom tenant:

```bash
jobdisco tenant put --ats generic --key careers.acme.com \
  --url https://careers.acme.com/jobs --company Acme
```

Discover ATS embeds/links from an employer career page and, if none is found, optionally keep the page as a generic tenant:

```bash
jobdisco discover https://www.acme.com/careers --register-generic
```

Import a newline-delimited list of ATS URLs:

```bash
jobdisco tenant import ats-urls.txt
```

Force a refresh:

```bash
jobdisco tenant scan greenhouse:acme lever:otherco
# or by tenant UUID
jobdisco scan tenant tenant_...
```

## Browser setup and logged-in sessions

Playwright is an intentionally isolated Node runtime materialized under the jobdisco data directory. Rust owns the scheduler, persistence and process protocol; the worker only renders pages.

```bash
jobdisco browser setup
```

For ordinary JS-heavy pages, `fetch_mode=auto` uses HTTP first and then a managed headless Playwright browser when the HTML looks like an SPA shell.

For authenticated pages, launch a dedicated persistent Chrome profile:

```bash
jobdisco browser launch
```

A visible Chrome window opens using jobdisco's persistent profile. Log in normally. The session survives process restarts because the profile is on disk. Then make a tenant use that session:

```bash
jobdisco tenant mode generic:careers.example.com session
jobdisco scan tenant generic:careers.example.com
```

You can also start Chrome yourself and point jobdisco at its CDP endpoint:

```bash
jobdisco browser use http://127.0.0.1:9222
jobdisco browser status
```

Chrome 136+ ignores `--remote-debugging-port` for the normal default profile. `jobdisco browser launch` therefore always uses a separate `--user-data-dir`. This is also preferable operationally: the browsing identity is persistent and human-login capable without exposing the user's everyday profile.

The Playwright worker calls `chromium.connectOverCDP`, opens a fresh page in the existing default context, scrapes it, closes only that page, and **never calls `browser.close()` on the attached session browser**.

## Fetch modes

Each tenant has one of four modes:

- `auto`: static HTTP first; browser only if the response looks JS-dependent.
- `http`: static HTTP only.
- `browser`: managed headless Playwright.
- `session`: Playwright attached to the configured logged-in CDP Chrome.

Public ATS adapters bypass this switch because their documented/public feed is the cheaper and more stable source of truth. Workday and `generic` use the generic page pipeline.

## Politeness and parallelism

Defaults are deliberately host-aware rather than globally serial:

- global concurrency: 24;
- per-host concurrency: 2;
- at least 850 ms between request starts for the same host, plus jitter;
- `robots.txt` respected for generic website crawling;
- public ATS APIs/RSS/XML are treated as their intended machine-readable surface;
- `429`, `502`, `503`, and `504` retry with exponential backoff;
- `Retry-After` is honored when present;
- `403`/`429` create persistent host backoff in SQLite; the optional access-interstitial signals observed by the pinned passive `wafkit-detector` dependency also stop the request and back off the host, including HTTP 200 challenge pages and queues. This does not perform challenge solving, login, or alternate transport retries;
- repeated tenant failures get exponential scan backoff up to 24 hours.

Tune with:

```bash
JOBDISCO_GLOBAL_CONCURRENCY=32
JOBDISCO_PER_HOST_CONCURRENCY=1
JOBDISCO_MIN_HOST_DELAY_MS=1200
JOBDISCO_SCAN_INTERVAL_SECS=1800
JOBDISCO_SCHEDULER_TICK_SECS=30
JOBDISCO_AUTO_SCAN=1
JOBDISCO_BROWSER_WORKERS=2
```

The important scaling property is that 100 different employer hosts can progress concurrently while any one employer gets only a small, jittered request stream.

## Generic career-site extraction

The generic engine:

1. fetches the listing with HTTP or Playwright according to tenant mode;
2. parses schema.org `JobPosting` JSON-LD, including `@graph` and arrays;
3. extracts likely job-detail links;
4. discovers embedded links to supported ATS tenants;
5. follows `rel=next` / visible “Next” links, bounded by `JOBDISCO_MAX_GENERIC_PAGES`;
6. in Playwright mode, repeatedly activates visible `Load more` / `Show more` style buttons;
7. fetches detail pages with bounded per-host concurrency;
8. falls back to conservative detail-page HTML extraction when a known job-like link has no `JobPosting` JSON-LD;
9. normalizes and deduplicates jobs;
10. refuses to treat failed detail pages, exhausted caps, or an unverified empty board as a complete snapshot, preventing false deactivation.

## Storage

Run `jobdisco paths` to see exact paths. On Linux the defaults are equivalent to:

- DB: `$XDG_DATA_HOME/jobdisco/jobdisco.sqlite` (fallback `~/.local/share/jobdisco/...`)
- browser runtime: `$XDG_DATA_HOME/jobdisco/browser-runtime/`
- persistent Chrome profile: `$XDG_DATA_HOME/jobdisco/chrome-profile/`
- cache root: `$XDG_CACHE_HOME/jobdisco/`

SQLite tables:

- `tenants`: ATS identity, source, scan schedule/health, fetch mode;
- `jobs`: normalized posting + raw payload + workflow state;
- `host_state`: persistent request backoff;
- `events`: append-only corpus/workflow event log;
- `settings`: local configuration such as CDP endpoint.

See `docs/ARCHITECTURE.md` and `docs/ATS_SURFACES.md` for the subsystem and adapter contracts.


## Validation

See `docs/VALIDATION.md` for packaging-time checks and the first local `cargo check`/test commands.

### Guarded employer pages

In public-only mode the generic scanner accepts structured JobPosting records
with titles, HTTPS URLs and substantive descriptions. Unstructured navigation
and page titles cannot create jobs. The public Rippling board reader checks
that every listing fits on the first page (maximum 20), then verifies each
public detail URL. Arrowhead Pharmaceuticals is scoped to the Pasadena office
facet, and Luxima to job cards on the careers page. Both use the configured
generic limit up to 30. Empty, incomplete and oversized snapshots fail before
replacement. All requests go through the existing guarded HTTP fetcher.

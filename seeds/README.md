# Public employer-source seed: Los Angeles and San Gabriel Valley

Discovery/check date: 2026-12-28. The manifest contains 48 employer records: 18 documented public-feed boards (Ashby, Greenhouse, Lever and Workable), 5 Workday boards that use the existing rendered-page pipeline, 19 generic/other career sources, and 6 manual-only prospects. These are public employer/careers metadata only, not a job applicant profile, credential, or a claim of job availability or qualification.

- `la-engineering-biotech-20261228.tsv`: complete source manifest, with observed official-source evidence (source URL, kind, local-area hint, discovery date, notes). `tenant_key` follows current detector for documented ATS boards, and is a deliberately explicit company key for generic boards sharing an ATS host. `local_area` indicates a site, listed job or regional territory, not proof that every role is local. Missing company domains are not guessed.
- `la-engineering-biotech-ats.txt`: newline-only public-feed URLs, consumable directly by existing `tenant import`.
- `la-engineering-biotech-workday.txt`: recognized Workday URLs, isolated from public feed list because these need rendered extraction and may have much wider/global corpus.

## Evidence and status

`employer-board-live` means a current listing page with readable content was retrieved; `employer-board-link` means an official linked board or identifiable employer page was found, possibly requiring JS; `employer-board-index` or `employer-posting-index` means employer-hosted search index showed a board/posting, not an independently verified live application screen. `employer-page` indicates a recruiting/interest page, not necessarily an active vacancy. `access-challenge` means blocked; do not bypass. Employers can have many degree-required or non-local jobs; filter using verified job descriptions later, not from this manifest. A current employer source can legitimately have zero jobs. Do not infer historical or active postings from this file: a successful source scan supplies those.

## Pilot: no changes to an existing corpus

Run only in a disposable dedicated user/container/VM with separate daemon state/IPC and an empty data path until validated; `jobdisco paths` and `jobdisco daemon status` can help confirm state. Import reactivates duplicate ATS keys, so review existing tenant state and deduplicate before applying to a live corpus. Do not point a fresh daemon at existing durable data. Never use an authenticated session for these sources, never submit applications, and leave blocked sites blocked.

Set conservative defaults before starting this test daemon (adjust upward only after measured success):

```sh
export JOBDISCO_GLOBAL_CONCURRENCY=3
export JOBDISCO_PER_HOST_CONCURRENCY=1
export JOBDISCO_MIN_HOST_DELAY_MS=2000
export JOBDISCO_SCAN_INTERVAL_SECS=86400
export JOBDISCO_SCHEDULER_TICK_SECS=86400
export JOBDISCO_MAX_GENERIC_PAGES=3
export JOBDISCO_MAX_GENERIC_JOBS=30
jobdisco --json stats
jobdisco --json tenant import seeds/la-engineering-biotech-ats.txt --source la-engineering-biotech-20261228
jobdisco --json tenant list --limit 100
jobdisco --json tenant scan ashby:oratomic workable:molecular-instruments greenhouse:parallel
jobdisco --json stats
jobdisco job export --limit 100 > jobs-pilot.ndjson
```

Record per-source attempts, errors, jobs_seen, jobs_changed and elapsed time. Observe per-host rate limits, robots directives, authentication and denial/challenge responses; no undocumented WAF bypasses or high-volume retries. Validate the first few jobs against official postings and assess complete snapshot semantics before growing scans.

For the five Workday boards, explicitly import `jobdisco tenant import seeds/la-engineering-biotech-workday.txt --source la-engineering-biotech-20261228-workday` separately only after reviewing scope and enabling ordinary permitted browser rendering, since they are not public feed adapters.

## Generic and manual sources

Generic entries are prospective adapter work, not verified end-to-end ingestion. Review and register individually (the manifest preserves a stable explicit generic key, avoiding collisions for multiple Paycom/Rippling employers on the same hostname), e.g.:

```sh
jobdisco tenant put --ats generic --key terray-rippling \
  --url https://ats.rippling.com/terraytx/jobs \
  --company 'Terray Therapeutics' --domain terraytx.ai \
  --source la-engineering-biotech-20261228 --mode http
jobdisco tenant scan generic:terray-rippling
```

Do not automatically register manual-only rows; treat as leads for human review, with no assumption of openings. Test each unsupported ATS family before marking coverage complete (Paycom and Rippling in particular). Browser-dependent pages can use existing `browser setup` and ordinary authorized rendering only; do not solve challenges or sign in for public job listing discovery. A scan that cannot establish complete pagination should report an incomplete scan rather than deactivate old jobs. No credentials, applicant details, job application actions, or outreach are included.

See [ATS polling contracts](../docs/ATS_SURFACES.md) and [README](../README.md) for details.

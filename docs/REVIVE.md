# Revive the local job corpus

Keep one local daemon and one SQLite database; let agents discover and verify
sources while jobdisco performs fetching, parsing and persistence. Do not
replace the corpus, create parallel crawler daemons, or bulk apply. Agent
source discoveries should include a public employer career page or ATS link,
evidence of employer identity, a source identifier/URL and observation date.
Registration is **not** evidence of an active vacancy.

Public starting points:

- [LA employer seed manifest and starter import](https://github.com/akiselev/jobdisco/tree/seed/la-engineering-biotech-20261228/seeds)
  (review the per-source evidence and status rather than treating every URL
  as a confirmed current vacancy).
- Existing private ai-job-search historical extractor
  [PR #2](https://github.com/akiselev/ai-job-search/pull/2), [PR #3](https://github.com/akiselev/ai-job-search/pull/3).
  Historical records are discovery hints only. Never import their old job
  status/title as a fresh active posting and do not publish private history.

## Validate without touching your live data

Run `cargo test --locked`. The opt-in live pilot uses the same importer,
scanner and database APIs as the CLI/RPC without starting a daemon. It writes
a **new** directory, refusing an existing database:

```bash
export JOBDISCO_PILOT_DIR="$(mktemp -d)"
cargo test --locked --test discovery live_public_ats_pilot -- --ignored --nocapture
# Review scan.json, jobs.ndjson and jobdisco.sqlite in $JOBDISCO_PILOT_DIR.
```

Never copy the pilot database over a production corpus. Keep partial scans
and failures visible. For a real host executable, build/install with
`cargo install --locked --path .`. Verify `jobdisco --help`.

## Restart the existing daemon carefully (Linux)

Before installing a new binary or running imports, identify the existing data
path, stop the existing daemon on the actual host, and take a SQLite-consistent
backup. The commands below use the same XDG environment your live daemon uses;
check the printed path and **do not** continue if it is unexpected. With the
daemon stopped, SQLite's backup API includes WAL-persisted transactions.

```bash
jobdisco paths
jobdisco daemon stop
DB="${XDG_DATA_HOME:-$HOME/.local/share}/jobdisco/jobdisco.sqlite"
if [ -f "$DB" ]; then
  python3 - "$DB" <<'PY'
import sqlite3, sys, datetime
p = sys.argv[1]
stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
with sqlite3.connect(p) as src, sqlite3.connect(p + "." + stamp + ".backup") as dst:
    src.backup(dst)
print("Backup saved:", p + "." + stamp + ".backup")
PY
fi
cargo install --locked --path .
# Configuration is captured by the daemon when it starts. Keep scheduling off
# initially; import only reviewed sources and scan specific tenants manually.
JOBDISCO_AUTO_SCAN=0 JOBDISCO_GLOBAL_CONCURRENCY=4 JOBDISCO_PER_HOST_CONCURRENCY=1 \
  JOBDISCO_MIN_HOST_DELAY_MS=1500 jobdisco daemon start
jobdisco --json stats
jobdisco --json tenant list
```

## Small useful first batch

```bash
printf '%s\n' https://jobs.ashbyhq.com/oratomic https://jobs.ashbyhq.com/revel \
    https://apply.workable.com/molecular-instruments/ | \
  jobdisco --json tenant import - --source official-la-careers
jobdisco --json scan tenant ashby:oratomic ashby:revel workable:molecular-instruments
jobdisco --json tenant list
jobdisco --json stats
jobdisco job export --limit 100000 > jobs.ndjson
```

Check which tenants were actually imported and review `results[].error` and
`jobs_seen`; a scan command completing does not imply each tenant succeeded.
Review job title/location, requirements and current employer posting before
making a recommendation. The corpus does not decide degree eligibility.
Do not mark a job submitted unless a real submission is confirmed.

Register other verified public ATS boards in reviewed batches; for custom
careers pages use `discover URL --register-generic` or
`tenant put --ats generic --key UNIQUE_ID --url URL --company NAME`. Use
the underlying official ATS feed whenever available. If generic scanning
needs JavaScript, the managed public Playwright runtime can be installed
with `jobdisco browser setup`; do not attach login sessions or attempt to solve
or bypass an access interstitial. Access barriers and queue pages fail the
scan and trigger backoff (the detector is conservative; false positives are
possible); a failed/partial snapshot never means the employer has no jobs.

If the old corpus contains many stale tenants, retain scheduler-off and
refresh only a reviewed subset during triage. Once the active tenant corpus
is reviewed and the throughput budget suits its size, stop and start with
`JOBDISCO_AUTO_SCAN=1 JOBDISCO_PER_HOST_CONCURRENCY=1 JOBDISCO_MIN_HOST_DELAY_MS=1500 JOBDISCO_SCAN_INTERVAL_SECS=86400 jobdisco daemon start`.
The first tick can be immediate, so do **not** enable it immediately after
importing a broad historical seed list. Do not run separate agents fetching
the same boards concurrently; let the daemon manage per-host budgets. Avoid
polling hundreds of boards per vendor in one burst.

Afterwards agents can prioritize new employer sources, inspect `job export`
and `events`, verify current postings and requirements, and pass reviewed
jobs to the existing private matching/application workflows. No applications,
contact, or deployment are automatic.

## December 28 validation

Rust 1.101, locked dependencies: eight non-network tests passed, one live
test ignored by default. The local HTTP fixture verified that a 200 response
marked as a WAF challenge and a one-of-two failed generic detail crawl both
retain the prior active job and its accepted workflow status. The separately
invoked live pilot completed three public vendor feed scans at approximately
17:23 UTC, yielding 52 observed postings: Oratomic 18, Revel 34, Molecular
Instruments 0 (schema-valid empty response, not proof no jobs exist on other
sources). These are all feed postings, not 52 degree-compatible local jobs.
SQLite and NDJSON record counts agreed. Data remained in the isolated
workspace, not committed to the repo.
The executable built successfully; the cloud CLI daemon bootstrap was not
verified because its local transport returned OS error 1 (Operation not
permitted). The pilot exercised existing RPC dispatch, scanner and SQLite
in-process. Actual host daemon startup, browser rendering, and the full
source corpus remain to be tested. Passive detector signals can be incomplete
or conservative; browser responses are checked using available HTML/status,
not response headers. A missing detection is not proof of authorization or
a structurally valid board.

## App mode for arbitrary external career URLs

For a webapp or agent taking URL inputs, use a separate public-only daemon and
separate XDG data/cache/config directories. **Do not share a live SQLite
database between the trusted daemon and public-only daemon.** Apply these
environment variables to every invocation (including daemon start, ping and
stop), and use an absolute app-owned path:

```sh
export JOBDISCO_PUBLIC_ONLY=1 JOBDISCO_AUTO_SCAN=0
export XDG_DATA_HOME="$HOME/.local/share/jobs-app"
export XDG_CACHE_HOME="$HOME/.cache/jobs-app"
export XDG_CONFIG_HOME="$HOME/.config/jobs-app"
jobdisco --json daemon start
jobdisco --json daemon ping
# Verify public_only=true, scheduler_enabled=false, and db equals
# $XDG_DATA_HOME/jobdisco/jobdisco.sqlite before allowing agent actions.
jobdisco --json tenant put --ats generic --key example --url https://example.com/jobs \
    --source reviewed-career-link --mode http
jobdisco --json scan tenant generic:example
```

The public-only mode has its own daemon identity. It only fetches public HTTPS
port 443 URLs without credentials, rejects special-use literal IPs and DNS
answers (including mixed public/private sets), disables environment proxies,
and uses the vetted DNS answers directly for the connection. Redirects are
handled one hop at a time, with fresh URL checks and normal robots/rate/WAF
policy at each hop; custom API headers are cleared on origin changes. Robots
is checked even for vendor APIs in this mode; redirects of robots itself fail
closed. Managed browsers, attached browser sessions, and Common Crawl bulk
discovery are intentionally disabled. Unsupported JavaScript sites remain
adapter candidates rather than being silently marked empty. This is a
request-layer SSRF barrier, not a substitute for host network isolation: use
an egress-restricted container/node for untrusted code or environments with
private routes through globally numbered addresses. The intended app surface
does not execute arbitrary scraper code on the laptop. Agent-authored adapters
need review and must use the same constrained fetcher. The ordinary trusted
CLI mode remains unchanged for its existing explicit local workflows.

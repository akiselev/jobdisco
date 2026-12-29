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

## Hybrid and custom boards

Breezy HR and JazzHR now have hosted HTML adapters and discovery patterns. They
remain `generic` on the wire so existing Jobs registrations (including OffWorld)
do not need an ATS migration. A discovered board carries `metadata.surface`
(`breezy` or `jazzhr`). Deduplicate by canonical board and existing tenant before
registering, not only by key. Common Crawl queries can target these two domains.
The scanner checks every card and detail, rejects unexpected pagination, and
deduplicates Breezy positions repeated under different locations. Breezy
requires matching canonical URL, position ID and a public role-specific apply
link. When structured posting data is absent, the expected canonical page,
heading, actual visible location, complete description and matching apply link
are required; malformed structured data fails closed.

Unknown first-party sites with inline job descriptions can be added to the
small version-controlled `assets/inline-boards.json` recipe registry. Recipes
select job cards, title, location, description, apply links and pagination;
optionally validate a title attribute and identify a shared application modal.
SiLC is the first real example: no public per-job URL or ID, so exact
title/location provides provisional stable identity. The canonical URL
uses a browser text-fragment to highlight role/location (which may not scroll
in all browsers); this remains a link to the official board, not a fabricated
posting path. Title/location changes require human reconciliation. No individual
description is inferred from list summaries. A missing per-role application
link opens the official board instead of inventing an application endpoint.

Generic HTML extraction also supports Schema.org JobPosting microdata and
unique explicitly labelled HTTPS application anchors on a single matching
detail page. The employer listing and application URL remain separate: a valid
description may point to a known ATS or a custom form page. Ambiguous links,
credential-like query keys, private hosts and inline form actions are not
treated as application destinations. Recognized ATS iframe links are surfaced
as discovery candidates. A bare list of external job links is not a complete
posting snapshot; discover/register those boards separately rather than
automatically following arbitrary external links. No submission or application
form crawl is performed.

Run `cargo test --locked live_expanded_boards -- --ignored --nocapture` to test
real public boards using the production Scanner and temporary database.
Second pilot returned 16 SiLC, 12 Voltify, 19 Throne Labs and 10 OffWorld
postings. Counts are observations on Dec 28, not fixed expected counts.
SmartRecruiters' official [public Posting API](https://developers.smartrecruiters.com/docs/posting-api)
is documented, but its robots.txt disallows ordinary crawlers; the hosted
career-board robots response was a redirect, which the guarded fetcher does
not follow for policy. API coverage was not enabled or claimed.

## Pinpoint, Paylocity, ApplicantPro iframe

These adapters retain the `generic` wire type and carry a separate recognized
surface marker, so existing Jobs source registration can remain compatible.

- **Pinpoint** (`<tenant>.pinpointhq.com/`): read the server-rendered
  `External::Jobs` public component JSON, require its advertised
  `/postings.json` URL, explicit disabled pagination and null page size. The
  feed supplies title, UUID-based public posting URL, description,
  responsibilities, qualifications, benefits, location and workplace type.
  Publish compensation only when the feed marks it visible. Retain only
  selected job fields, not hiring-manager, configuration or internal metadata.
  Unknown/paginated envelopes fail; the listing URL is the manual application
  destination when the feed does not explicitly advertise a form link.
- **Paylocity** (`recruiting.paylocity.com/Recruiting/Jobs/All/<UUID>`):
  parse the public `window.pageData` JSON bootstrap without evaluating JS.
  Require `ShowInternal=false` and each `IsInternal=false`. The job ID
  identifies the standard public detail route; fetch it and require an
  explicit link back to the requested parent board plus matching title and
  role-specific apply link. Use the actual visible employer and location,
  not the parent company's name or mailing address in JSON-LD (these can
  differ substantially when a holding company lists subsidiaries).
  An individual Paylocity detail URL does **not** identify the company UUID;
  discover the actual board links before registering. Closed, redirected,
  missing or ambiguous details fail the snapshot.
- **ApplicantPro public iframe** (`<tenant>.applicantpro.com/iframe/`):
  extract the explicitly advertised iframe's role links, verify path IDs,
  title and location on each detail, and only ingest the posting description
  scope. Explicit general-applicant pools are not vacancies. Application is
  usually an inline form, so the detail page remains the manual destination.
  The ordinary `/jobs/` listing is not automatically mapped to an iframe:
  inspect a publicly advertised iframe independently, or retain as an
  unsupported dynamic board.

The new public JSON fetch uses the existing guarded HTTP path with robots
enabled. Each board is bounded to the configured generic job cap (and at
most 100), refuses incomplete data and never replaces a prior successful
snapshot with an uncertain one. No separate application endpoints are requested or submitted.

Initial discovery also probed BambooHR (Zenlayer: normal public JS shell,
no validated public posting feed), iCIMS (E2 and Kyocera host DNS failed on
the test machine), and Applied Composites' employer careers site (robots 403;
no ADP capture verified). Treat those as pending research, not supported
or verified empty. A normal Paylocity detail for two older indexed results
redirected to JobNotFound, reinforcing that search-index results are
not current vacancy proof.

Run `cargo test --locked live_platform_boards -- --ignored --nocapture` for
isolated production Scanner verification using explicit public hosts, one
same-host request per second or slower, and an empty temporary database.

Observed December 28: Astrolab 40, Votaw/Vaylent 31, Bastion 51 (one
general applicant submission excluded). All three complete snapshots
were stored in the isolated database. These include non-LA openings and
are not counts of suitable jobs.

## BambooHR and currently unavailable ATS families (December 28)

BambooHR's employer-specific public career UI calls `/careers/list` and
`/careers/<numeric ID>/detail`. These are frontend data routes, not a
documented employer integration API. The adapter independently verifies
the public board and JSON list, requires `meta.totalCount` to match every
row, rejects duplicate IDs and oversized snapshots, and requires each
detail to be explicitly Open with matching same-origin share URL and
title. It reads only the jobOpening record and never retains application
formFields. Detail location, department, date, compensation and full text
are used when present. Remote type 1 is read as remote; other unknown
values are not silently called onsite. No session cookies, credentials
or browser required. The default shared jobdisco wire type remains generic,
with a specific BambooHR discovery marker.

Observed complete isolated production Scanner snapshots:
Zenlayer 20 (Diamond Bar/Los Angeles and other locations), U10 Mathnasium
3 (used as a second independent board, not a claim of software fit).
`cargo test --locked live_bamboohr_boards -- --ignored --nocapture`
reproduces the guarded test.

iCIMS: [official incident status](https://icimsstatuspage.statuspage.io/)
December 28 6pm ET confirms an unauthorized-access security incident and
company systems offline since December 17. The planned earliest December 29
restoration has been canceled; recovery will be in waves after independent
security validation. DNS for E2, Kyocera, Concentra and BrightSpring portal
hosts failed during this pass. This is an outage, not evidence of zero jobs.
The [employer-facing API](https://developer-community.icims.com/applications/applicant-tracking/job-portal)
is a separate authorized integration; wait for public career portals to
recover before implementing and validating their HTML listing pagination.

ADP Workforce Now: the public career-center UI URL located in search was
not accessed because the host robots.txt returned a redirect to a login
page. The [ADP job requisitions integration API](https://marketplace-cdn.adp.com/dev-portal/pdf/Job_Requisitions_API_Guide_for_ADP_Workforce_Now)
is not evidence of public unauthenticated access. No public adapter was
verified. Do not switch identities, browser sessions or endpoints to evade
an explicit access decision. The employer's own alternative recruiting
page can be considered independently if public and permitted.

## Explicit closure beats stale listing (TriNet Hire)

On December 28 the official [Prolacta careers page](https://www.prolacta.com/en-us/about/careers/)
advertised ten roles. A separate bounded public GET verification retrieved
all ten linked TriNet details successfully (HTTP 200); **all ten explicitly
said applications were closed**, despite retaining full descriptions.
The [process mechanic detail](https://app.trinethire.com/companies/16057-prolacta-bioscience/jobs/125937-process-mechanic-technician-ii)
is a concrete negative control. Six details had the exact status
`This job is currently not open for applications.`, four
`This position has been filled.`; both were standalone div.row status
texts. Recognize this explicit vendor-specific closure before structured
or fallback extraction. Generic unknown/unreadable pages still fail
snapshot validation; no broad phrase-matching or assumption that empty
means closed. A complete cross-origin employer-to-TriNet adapter is
still pending; do not convert Prolacta's ten stale job links into ten
vacancies or claim a full ATS snapshot. Preserve its employer source
for later rechecks.

### Jobvite (public hosted HTML)

The unfiltered `https://jobs.jobvite.com/<tenant>/jobs` board exposes
server-rendered `jv-job-list` tables, with title, location and stable posting
ID. The adapter refuses ambiguous, over-limit, empty, cross-tenant, duplicate,
or visibly paginated lists and requires every linked posting's visible
title, JSON-LD identifier/title and advertised application link to agree.
Description comes from the visible posting body; application forms are not
fetched. A textual location such as "Long Beach, United States" is retained
as published, rather than inferring state or remote eligibility. Other
Jobvite variants (filtered search, custom view-all, pagination) are not
claimed supported.

Actual isolated public-only Scanner test, Dec 28 2026: Laserfiche 12
jobs, Funko 11 jobs, all 23 written to a disposable SQLite database.
Internet Brands listing returned 41 unique detail URLs in the same
table template but was not fully scanned. Dayforce (Crafty Apes / Xencor)
returned public JavaScript shells without job rows in initial HTML;
PageUp Cal State LA returned 20 distinct listing rows with an explicit
"More Jobs" link to page 2 and 116 remaining indicated. Both remain source
candidates, not supported snapshots.

### PageUp (public hosted HTML)

Unfiltered desktop board `https://careers.pageuppeople.com/<client>/<site>/<lang>/listing/`
is scoped by the three path components; filtered searches and mobile/custom
variants are not presumed equivalent. Follow the explicit same-board
`#search-results a.more-link` href, page number/size and remaining job count.
The first page's unique rows plus remaining count must equal every following
page's cumulative count; duplicate identities, changing counts and caps
abort without replacing prior jobs. The two responsive copies of listing
tables are not two postings. Every detail must match its listing title and
the numeric posting/client identity in its actual public PageUp Apply link;
never request the form. Explicit expired detail dates abort the snapshot.

2026-12-28 evening observed: Cal State LA 136 unique links across seven
complete pages (detail sample only, not 136 ingested); Universal Studios
Hollywood 7 fully ingested by an isolated Scanner. Pepperdine initial
20+58 remaining; CSU Fullerton 20+151 remaining. For these campus boards,
the configured job/page caps must cover the whole source (e.g. 200 jobs and
12 pages), without reducing pacing or automatically widening board scope.
A UTF-8 BOM in PageUp's robots policy is handled before parsing directives.

### Dayforce (individual public detail, not full board coverage)

The public detail route `https://jobs.dayforcehcm.com/[en-US/]<client>/<board>/jobs/<id>`
contains Next JSON bootstrap with explicit anonymous session, job posting
identity, board identity, canonical job URL, status/start/expiry and full
description. Match the job record and hydrated query data; accept status 1
only within the published date range, reject unfamiliar states, recognize
status 4 as closed. Never retain session or other bootstrap keys. Direct
registered posting URLs represent exactly one source; a confirmed closed
post is an authoritative empty snapshot only for that individual URL.
Observed Cosm 6132 open vs Crafty Apes 276 and Xencor 991 closed despite
all three being HTTP 200 with full descriptions. The public client uses a
read-only search POST, but anonymous requests to Crafty Apes and Xencor
returned 403. Official alternative anonymous JobFeeds documentation
(https://help.dayforce.com/r/documents/Dayforce-Web-Services-Introduction-Guide/RESTful-Get-Job-Feeds)
points to www.dayforcehcm.com, whose robots policy disallows all paths.
No alternate listing endpoint requested; leave employer boards unsupported.

### Paycom (manual detail evidence only)

Public Gill/AMADA career page shells link the frontend search API but
robots explicitly excludes the listing-search paths. The listed allowed
sitemap returned 404. Known individual URL under
`/v4/ats/web.php/portal/<32-hex-client-key>/jobs/<numeric-id>` can expose
JSON-LD with job title, description, employer, requisition and location/pay.
Gill 561707 and Fulgent 433433 had no validThrough or active status; allowed
detail API returned 401, so no further access attempted. The guard rejects
Paycom as an active generic snapshot (including tracked URLs) rather than
ingesting stale SEO markup; a matching past expiry is explicit negative
evidence, not permission to infer positive status otherwise.

### Jobvite view-all extension

Some employers publish a marketing `/jobs` page with an actual same-tenant
`/jobs/viewall` link, then use public HTML cards instead of legacy tables.
The adapter follows that explicit link only; both templates use stable
posting IDs and the same detail identity checks. Actual isolated Scanner
test 2026-12-28 evening: FASHIONPHILE (card template) 28, Internet Brands
41, Laserfiche 12, Funko 11: **92 total** successfully scanned. COPE Health
32, IGN 2, Avid Bioservices 34 listing links (not complete detail scans).
Dayforce isolated single-posting Scanner separately committed one open
Cosm posting and accepted an explicitly closed Crafty Apes posting as a
zero result for that single source, not its employer board.

### NEOGOV / GovernmentJobs (public agency careers)

The external, unfiltered board is `https://www.governmentjobs.com/careers/<agency>`
(not a promotional or transfer listing). Its public HTML identifies the agency,
the AgencyPages frontend and default sort; the frontend explicitly uses
`GET /careers/home/index?agency=<agency>&page=N&sort=<field>&isDescendingSort=<bool>`
to retrieve listing HTML. This is an observed public UI endpoint, not an
employer integration API. Follow the agency's declared sort: Pasadena's
unparameterized pages repeated six records across two pages despite reporting
19 total, while its default PositionTitle ascending order gave 19 unique
records across two pages. Require a stable advertised total, exact 10-row
page sizes (except final page), matching agency/page/sort marker, next-page
state and distinct identities. Only `li.list-item[data-job-id]` counts, not
the duplicate responsive table. Never fetch the pager's application-UI URL.

Each linked detail must independently match the listing ID, title and
location, its public agency printing identity and one JobPosting record.
The normalized description comes from visible `#details-info`, not escaped
JSON-LD. Require actual Apply controls and current opening/closing status;
when no closing date is published, the listing must agree and CTA controls
must still be present. A stale Pasadena Police Trainee bulletin retained
JSON-LD directApply=true and appeared in the list, but both CTA controls were
absent and the first bold detail notice explicitly said applications were
not currently accepted; the adapter excludes only this verified closure
pattern, not unknown or malformed details. The city also publishes future
application windows: its Executive Assistant bulletin had datePosted Dec 24,
but an explicit leading underlined notice said applications would only be
accepted Dec 31–Jan 14, and both Apply controls were absent. The adapter
excludes only that exact, parsed future-window notice when its closing date
and structured deadline agree. Unknown missing CTAs still fail.
Canonical detail is the manual
application destination (never fetch forms). Unrecognized dates, changing
pagination, unknown empty boards or failed details reject the snapshot.
All requests use the guarded HTTP fetcher; the public robots file returned
404 (ordinary missing), not a login or access-denied response.

### TalentBrew: Sony Pictures and Cedars-Sinai category boards

Two employer-hosted, server-rendered public category surfaces have been
verified independently of their application systems:

- [Sony Pictures Technology/InfoSec](https://www.sonypicturesjobs.com/category/technology-infosec-jobs/22978/8857024/1)
  (16 listings: 15 + 1 at the next advertised page);
- [Cedars-Sinai Information Technology](https://careers.cshs.org/category/information-technology-jobs/252/8196432/1)
  (21 listings: 15 + 6 at the next advertised page).

Both expose a TalentBrew `#search-results` element with organization,
facet, current page, advertised total, page count and page size. The
adapter requires those fields to match the configured category, exact
same-board Next link, all rows and unique numeric posting URLs. It does
not treat the category as the entire employer or infer category membership
from a single role. No Ajax search endpoint is accessed: only the public
HTML category and its announced page/detail links. Sony's robots policy
contains no restrictions; Cedars' robots disallows `/search-jobs/` and
that path is never requested. Other categories/organizations and dynamic
variants remain unverified.

Every detail must have a matching canonical URL, TalentBrew ID/org markers,
visible title and requisition, structured JobPosting with matching company,
title and location, and one consistent, actual public Apply destination.
Sony uses Workday requisition IDs (`JR...`) in the announced external
application path, with a verified optional numeric variant suffix such as
`JR115360-1`; Cedars uses a numeric Oracle requisition in the announced
public application URL fragment. The adapter does not fetch either
application surface, especially not use TalentBrew to evade a denied
Workday API. It imports the employer's own published description and
qualifications as visible clean text. Sony's visible local posting date can
differ by one day from the structured date; retain visible date and record
structured date in selected provenance. Unknown or incomplete pages,
missing Apply link, mismatched requisitions and expired explicit dates
fail closed. No credential/session work.

Isolated production Scanner tests on December 28/29 saved all 16 Sony
and all 21 Cedars postings in temporary databases, respectively. The
initial Sony run safely rejected its numeric Workday variant suffix;
after validating the actual employer detail and adding that narrow case,
the complete scan passed. Counts are observed category sizes, not a
claim about eligibility or all employer vacancies. Reproduce with
`cargo test --locked --lib live_talentbrew_sony -- --ignored --nocapture`
and `cargo test --locked --lib live_talentbrew_cedars -- --ignored --nocapture`.

### JobAps (LACCD external recruitment)

The [Los Angeles Community College District board](https://www.jobapscloud.com/laccd/jobboard.asp)
is server-rendered. The public `Jobs Open To All` quick link advertises the
number of external recruitments (5 at December 28 sampling); the separate
promotional-only list is not an external vacancy source. Scope this pilot
to the LACCD board URL and exact external table: require advertised count,
same-tenant bulletin links with a three-part numeric recruitment ID,
matching title and hidden public row properties, and an explicit application
available indicator. Unknown empty/partial boards do not replace snapshots.

Each bulletin must match recruitment/title, salary, location and deadline,
be explicitly Open Only, Open & Promotional (Dual), or Open and Promotional, and have its
actual Apply Online button/terms URL with the same recruitment ID. The
advertised application URL is recorded but never fetched or invoked.
Continuous applications and exact dated Pacific deadlines are distinguished;
future or expired openings and unknown/ambiguous status fail the scan.
Only the visible bulletin body is normalized. Reject the explicit active-employees-only notice observed on an older LACCD bulletin. A missing declared campus
is kept unknown rather than inventing a vacancy location. The public
robots policy returned ordinary HTTP404. No promotional, sign-in,
questionnaire, or application request is performed.

### Phenom (research only, December 28/29)

The public WBD California/Los Angeles category and JPL search pages returned
HTML shells with no ordinary role links. Their literal
`phApp.ddo.eagerLoadRefineSearch` object contains anonymous listing results:
WBD 9 hits / 9 total, explicit California state selection (a Remote Utah
primary location can also list Remote California); JPL 10 hits / 162 total.
The rows contain IDs, titles, locations and external Workday apply URLs,
but no advertised public detail URL. Public employer detail routes were
independently identified in search: WBD `/global/en/job/R000107473` and
JPL `/job/R6435` returned HTTP200 with matching canonical slug URLs and
full JobPosting structured data. However both initial documents also expose
a `data-ph-at-id="job-completion-info"` element saying the job has been
filled, and WBD simultaneously has `postingStatus=OPEN` in its embedded
job object. The initial HTML may be an unhydrated conditional template;
an apparent positive JSON record or this message alone does not establish
current status. No positive complete adapter is enabled. Both hosts'
robots policies prohibit application/auth paths; do not fetch those.
An ordinary rendered public UI and complete agency pagination proof are
the next checks, not a Workday API workaround. Never retain bootstrap
session/CSRF metadata.

JobAps live production Scanner verification: all 5 advertised LACCD
external openings were committed to a disposable database, with 2 seconds
minimum same-host pacing. The observed page duplicates the
`BeginJobListing` ID on an empty anchor div and real table; only the
actual JobListing table is parsed. Reproduce with
`cargo test --locked --lib live_jobaps_laccd -- --ignored --nocapture`.

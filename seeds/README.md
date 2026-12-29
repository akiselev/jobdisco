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

## Employer-first discovery, December 28, 2026

The goal is to discover companies before jobs, including small employers without
an ATS, rather than make another aggregator. Two independent research outputs:

- `la-employer-discovery-20261228.jsonl`: 56 directory-linked employer domains
  (44 ordinary website GETs returned 200, 6 returned 403, 1 returned 406 and 5
  failed transport). Distinct URLs, not necessarily unique or new companies
  relative to the existing corpus. Unknown openings and ATS status are retained
  as unknown, including firms whose current local office needs checking.
- `la-ats-discovery-20261228.json`: 18 public ATS leads reviewed against the
  current Jobs source list. CCDL index metadata was reachable but the
  bounded enumeration and exact index queries timed out; zero Common Crawl
  captures verified. The leads came from independent public web search, not
  Common Crawl. A board URL is not a successful live scan.

Prioritize independent sources in this order:

| Source | Inputs/signals | Caveat |
|---|---|---|
| [IATSE Local 44 signatory shops](https://local44.org/signatory-shops) | Film fabrication, props, animatronics, shop location, employer website | Direct niche leads; many no ATS |
| [Caltech-linked startups](https://local.caltech.edu/economic-impact/local-startups) | Engineering and biotech firms, website, technology | Confirm current local office |
| [SoCal Manufacturers Group](https://thescmg.com/southern-california-manufacturers/) | Manufacturers, location, website, capabilities, certification | Membership sample |
| [Pasadena Chamber](https://www.pasadena-chamber.org/directory) | Member names, business categories, address, website | Membership sample |
| [Pasadena BioCollaborative](https://pasadenabiosci.org/companies/) | Biotech tenants and graduates | Validate status |
| [SBA SBIR/STTR](https://www.sbir.gov/data-resources) | Company URL, ZIP, UEI, award history; bulk CSV | API under maintenance; recent funding is a lead, not hiring |
| [LA active business dataset](https://data.lacity.org/Administration-Finance/Listing-of-Active-Businesses/6rrh-rzua) | Public business identity, NAICS, commercial location | API count 647,214 location records; 25,147 in selected technical prefixes; no websites, not distinct employers |
| [Pasadena business licenses](https://www.cityofpasadena.net/finance/licenses/business-licenses/) | DBA, commercial city/ZIP, business type and application date | XLSX normal request 403; use available official PDF; drop owner/mailing fields |
| [FDA device registrants](https://open.fda.gov/apis/device/registrationlisting/) | Device establishment, physical manufacturing site; weekly public bulk files | Distinguish actual manufacturer from importer |
| [CMS clinical labs](https://data.cms.gov/provider-characteristics/hospitals-and-other-facilities/provider-of-services-file-clinical-laboratories) | Lab site, certificate and capabilities | Filter clinical-office noise |
| [LA County procurement](https://camisvr.co.la.ca.us/LACoBids/) | Commodity-specific vendors and closed awards | Bulk schema not verified |
| [California DGS certified firms](https://www.dgs.ca.gov/PD/Services/Page-Content/Procurement-Division-Services-List-Folder/Search-For-State-Certified-Small-And-Diverse-Businesses) | Small engineering/service suppliers | Use public search/export |
| [USAspending API](https://api.usaspending.gov/docs/endpoints) | Recent award, recipient UEI, NAICS, location | Distinguish recipient address and performance site |
| [OpenStreetMap data extracts](https://wiki.openstreetmap.org/wiki/Databases_and_data_access_APIs) | Physical office/industrial POI, optional website | Offline regional PBF and ODbL; no bulk public geocoding |

For LA active businesses the verified Socrata query used the
`6rrh-rzua.json` endpoint with `$select=count(*) as n` and
`$where=council_district > 0 AND (naics like '5415%' OR naics like '5413%' OR
naics like '5417%' OR naics like '334%' OR naics like '333%' OR naics like
'3391%' OR naics like '512%' OR naics like '6215%')`.

Keep a separate employer discovery queue: source identifier and provenance,
company name/current site, commercial location, industry, discovery timestamp,
candidate website and verification status. Deduplicate using registrant ID,
official domain, name/location, and parent/subsidiary relationships rather than
blindly merging business names. Agents resolve official career pages and ATS
board identifiers, then hand validated URLs to the existing bounded crawler.
If a small business has no ATS, retain its official career or company site
for human review; never fabricate a vacancy. Avoid personal contact/owner
information in bulk corpora. No external outreach or application actions.

Additional high-quality employer-first source (discovered Dec 28):
[California Competes tax credit awardee list](https://business.ca.gov/awardee-list/)
and [grant awardee list](https://business.ca.gov/grant-awardee-list/).
The tables publish agreement date, company, location, industry, promised net
employment increase, investment, award and recapture. Use final approvals
and follow recapture/termination, never equate commitments with current job
openings or headcount. The [Dec 2 final approval notice](https://business.ca.gov/wp-content/uploads/CCTC-Meeting-Approval-12-2-26-2.pdf#page=2)
records K2 Space's Torrance expansion (1,161 net employment commitment);
its official [Greenhouse board](https://job-boards.greenhouse.io/k2spacecorporation)
is a separate vacancy-source candidate. The awardee table page was retrieved
but its displayed table requires rendering/data discovery; no bulk extraction
or live hiring verification is claimed.

## Additional local employer boards, December 28 (evening)

`la-employer-ats-expansion-20261228.json` records 25 additional employer
source leads saved to the Jobs source queue, deduplicated against its
then-current inventory. This includes Jobvite, Dayforce, PageUp, existing
public ATS families, and independent first-party career pages. The source
evidence is discovery, not a claim every board contains current or eligible
vacancies. A source whose stated local area needs confirmation is explicitly
labelled. Wider commute candidates remain secondary to Pasadena/SGV.

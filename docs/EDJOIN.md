# EDJOIN (public district portals)

Verified scope (2026-12-28 PST): Pasadena Unified School District (311)
and South Pasadena Unified School District (307). This is not yet a general
EDJOIN adapter. Official district portals:

- https://www.edjoin.org/pasadenaunified
- https://www.edjoin.org/spusd

The anonymous page declares the district ID, name, category zero and login ID
zero. Its public listing bundle uses the same-origin GET
`/Home/LoadJobsPortalList?rows=10&page=N&catID=0&districtID=ID`; robots allows
these paths. The scanner uses the normal public endpoint, no authentication,
session manipulation, form submissions or application requests. It verifies
district and paging identity, advertised totals, all distinct posting IDs,
each canonical detail, employer, title, location, Apply button, and deadline.
The list's date-only posting value is UTC midnight while JSON-LD stores local
midnight converted to UTC (7 or 8 hours later); deadlines matched exactly.
Unsupported districts, missing/closed details, unstable totals and ambiguous
empty lists fail closed rather than retiring existing jobs.

On Dec 28, isolated production Scanner passes: Pasadena Unified 30/30 and
South Pasadena Unified 10/10 (98.47s combined with 2s host pacing); no writes to
the production database. Captured pages also reproduced all four list pages
and actual electronics technician posting 2305155, $31.40/hr, with negative
Apply fixture. These are source counts, not qualification matches.

Reproduce live with `cargo test --locked live_edjoin -- --ignored --nocapture`.

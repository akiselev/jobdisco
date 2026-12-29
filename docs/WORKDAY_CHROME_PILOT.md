# Workday public Chrome listing pilot

December 28, 2026: system Chromium in a disposable profile rendered USC's
public ExternalUSCCareers page (680 advertised jobs, 20 first-page cards).
The actual browser Next button then produced HTTP 429 on a same-origin Fetch.
A separate Sony Pictures Entertainment board returned HTTP 429 on its initial
document. Neither is a complete scan or evidence of zero jobs. No alternate
identity, browser fingerprint override, or further retries were attempted.

The prior public-only HTTP failures were at robots-policy discovery; the
browser experiment establishes that JavaScript rendering itself can work,
but does not establish sustained access to Workday.

Use a local terminal, not the public MCP service:

```sh
node scripts/workday-chrome.mjs 'https://usc.wd5.myworkdayjobs.com/ExternalUSCCareers'
node --test --test-concurrency=1 tests/workday_chrome*.test.mjs
```

The pilot starts a real installed Chromium process with a fresh disposable
profile and remote debugging **pipe** (not a network listener). It only clicks
the explicit public Next control. It requires same-board job URLs, displayed
requisition and title, stable advertised totals, exact cumulative count, current
page, unique posting URLs, and bounded jobs/pages. A 401/403/429/503 stops the
pilot without retry. No application links, credentials or forms are operated.
No data is written to the database, and the returned listing metadata is
explicitly NOT a full posting snapshot.

The first-page USC DOM supplied the observed selectors; local browser fixtures
exercise genuine Chromium-rendered pagination and abort-on-429. The mock
tests also reject count changes, duplicate/cross-board links and cap exhaustion.

Still needed: a real, independently accessible small board with a successful
full pagination and detail fetch; narrow search scopes using observed UI; exact
detail/title/requisition/description/active-status verification; and isolated
browser networking before any public-only daemon integration. Do not deploy
this branch as a public agent-triggerable browser. The existing production
guard, renderer branch and plain HTTP adapters remain unchanged.

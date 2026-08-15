import readline from 'node:readline';
import { chromium } from 'playwright';

let managedBrowser = null;
let managedContext = null;
const sessions = new Map();

// Several job boards (notably Workday) serve an empty shell to Playwright's
// default HeadlessChrome UA. Present a current desktop Chrome instead.
const BROWSER_UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36';

async function contextFor(req) {
  if (req.mode === 'session') {
    if (!req.cdpUrl) throw new Error('session mode requires cdpUrl');
    let browser = sessions.get(req.cdpUrl);
    if (!browser || !browser.isConnected()) {
      browser = await chromium.connectOverCDP(req.cdpUrl);
      sessions.set(req.cdpUrl, browser);
    }
    const contexts = browser.contexts();
    if (!contexts.length) throw new Error('CDP browser exposes no browser context');
    return contexts[0];
  }
  if (!managedBrowser || !managedBrowser.isConnected()) {
    managedBrowser = await chromium.launch({ headless: true });
    managedContext = await managedBrowser.newContext({
      userAgent: BROWSER_UA,
      viewport: { width: 1366, height: 900 },
      locale: 'en-US',
      timezoneId: 'America/Los_Angeles',
    });
  }
  return managedContext;
}

// Bounded cookie/GDPR consent handling. Only clicks clearly affirmative
// labels; never dismisses "settings" or "decline" buttons.
async function acceptConsent(page, maxAttempts = 3) {
  const labels = /^(accept( all)?( cookies)?|i accept|consent|agree|i agree|allow all|ok(ay)?|got it|i understand|continue to site|acknowledge)$/i;
  for (let i = 0; i < maxAttempts; i++) {
    const candidate = page.locator('button, [role="button"], input[type="button"], input[type="submit"]')
      .filter({ hasText: labels })
      .first();
    if (!(await candidate.count())) return;
    if (!(await candidate.isVisible().catch(() => false))) return;
    await candidate.click({ timeout: 3000 }).catch(() => null);
    await page.waitForTimeout(400);
    await page.waitForLoadState('networkidle', { timeout: 1500 }).catch(() => null);
  }
}

// Wait until the page has rendered meaningful content, up to maxMs.
// Workday-style SPAs need several seconds after networkidle; a plain
// fixed timeout both wastes time on fast pages and fails on slow ones.
async function waitForContent(page, maxMs = 10000) {
  const deadline = Date.now() + maxMs;
  while (Date.now() < deadline) {
    try {
      const state = await page.evaluate(() => ({
        text: (document.body?.innerText || '').length,
        anchors: document.querySelectorAll('a[href]').length,
      }));
      if (state.text > 150 || state.anchors > 5) return true;
    } catch (_) { /* page may be navigating */ }
    await page.waitForTimeout(500);
  }
  return false;
}

// "Load more" button clicks plus scroll-to-bottom for infinite-scroll boards
// (Workday). Both are idempotent: each iteration only fires when there is a
// matching control, and scrolling past the bottom is harmless.
async function expandListing(page, maxRounds = 12) {
  let lastText = -1;
  for (let i = 0; i < maxRounds; i++) {
    const button = page.locator('button, [role="button"]').filter({ hasText: /load more|show more|more jobs|view more|see more/i }).first();
    if (await button.count() && await button.isVisible().catch(() => false)) {
      await button.click({ timeout: 3000 }).catch(() => null);
    } else {
      await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight)).catch(() => null);
    }
    await page.waitForTimeout(600);
    await page.waitForLoadState('networkidle', { timeout: 1800 }).catch(() => null);
    const text = await page.evaluate(() => (document.body?.innerText || '').length).catch(() => -1);
    if (text === lastText) break; // no new content -> stop early
    lastText = text;
  }
}

async function fetchPage(req) {
  const context = await contextFor(req);
  const page = await context.newPage();
  try {
    const response = await page.goto(req.url, { waitUntil: 'domcontentloaded', timeout: req.timeoutMs ?? 45000 });
    await page.waitForLoadState('networkidle', { timeout: 4000 }).catch(() => null);
    await acceptConsent(page);
    await waitForContent(page, req.contentWaitMs ?? 10000);
    if (req.expand) await expandListing(page, req.maxClicks ?? 12);
    return {
      requestedUrl: req.url,
      finalUrl: page.url(),
      status: response?.status() ?? null,
      title: await page.title(),
      html: await page.content(),
      transport: req.mode === 'session' ? 'browser-session' : 'browser'
    };
  } finally {
    await page.close().catch(() => null);
  }
}

async function handle(req) {
  switch (req.op) {
    case 'ping': return { pong: true };
    case 'fetch': return await fetchPage(req);
    default: throw new Error(`unknown operation: ${req.op}`);
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
for await (const line of rl) {
  if (!line.trim()) continue;
  let id = null;
  try {
    const req = JSON.parse(line);
    id = req.id ?? null;
    const result = await handle(req);
    process.stdout.write(JSON.stringify({ id, ok: true, result }) + '\n');
  } catch (error) {
    process.stdout.write(JSON.stringify({ id, ok: false, error: error?.stack ?? String(error) }) + '\n');
  }
}

process.on('exit', () => {
  // Never call close() on CDP-attached session browsers: dropping the process
  // disconnects the transport without terminating the user's Chrome.
  if (managedBrowser) managedBrowser.close().catch(() => null);
});

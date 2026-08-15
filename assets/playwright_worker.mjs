import readline from 'node:readline';
import { chromium } from 'playwright';

let managedBrowser = null;
let managedContext = null;
const sessions = new Map();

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
    managedContext = await managedBrowser.newContext();
  }
  return managedContext;
}

async function expandListing(page, maxClicks = 12) {
  for (let i = 0; i < maxClicks; i++) {
    const candidate = page.locator('button, [role="button"]').filter({ hasText: /load more|show more|more jobs|view more/i }).first();
    if (!(await candidate.count())) break;
    if (!(await candidate.isVisible().catch(() => false))) break;
    await candidate.click({ timeout: 3000 }).catch(() => null);
    await page.waitForTimeout(500);
    await page.waitForLoadState('networkidle', { timeout: 1800 }).catch(() => null);
  }
}

async function fetchPage(req) {
  const context = await contextFor(req);
  const page = await context.newPage();
  try {
    const response = await page.goto(req.url, { waitUntil: 'domcontentloaded', timeout: req.timeoutMs ?? 45000 });
    await page.waitForLoadState('networkidle', { timeout: 3000 }).catch(() => null);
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

/**
 * Local, read-only pilot for the rendered Workday public job-list UI.
 * Only listing metadata is returned; not a complete jobdisco posting snapshot.
 * No login, browser fingerprint manipulation, private APIs, or automatic retry.
 * This tool is deliberately not exposed through the public-only daemon.
 */
import { spawn } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const delay = ms => new Promise(r => setTimeout(r, ms));
const die = message => { throw new Error(message); };
const check = (condition, message) => { if (!condition) die(message); };

export function boardIdentity(raw) {
  const u = new URL(raw);
  const parts = u.pathname.split('/').filter(Boolean);
  const host = /^[a-z0-9-]+\.wd[0-9]+\.myworkdayjobs\.com$/i;
  check(u.protocol === 'https:' && host.test(u.hostname) && !u.port && !u.username && !u.password &&
    !u.search && !u.hash && (parts.length === 1 || parts.length === 2 && /^en-US$/i.test(parts[0])),
    'use an unfiltered, English public Workday career board URL');
  const board = parts.at(-1);
  check(/^[a-z0-9_-]+$/i.test(board) && board !== 'job', 'invalid board identifier');
  return { url: u.href, origin: u.origin, board };
}

// The browser returns only rendered UI fields. No SDK state or hidden data routes.
export function pageDOM() {
  const root = document.querySelector('[data-automation-id=jobResults]');
  if (!root) return null;
  const text = (el) => el?.innerText?.trim() || null;
  const p = root.querySelector('nav[aria-label=pagination]') ??
    document.querySelector('nav[aria-label=pagination]');
  const next = p?.querySelector('button[aria-label=next]');
  return {
    url: location.href,
    count: text(root.querySelector('[data-automation-id=jobFoundText]')),
    current: text(p?.querySelector('[aria-current=page]')),
    next: !!next && !next.disabled && next.getAttribute('aria-disabled') !== 'true',
    keyword: document.querySelector('[data-automation-id=keywordSearchInput]')?.value ?? '',
    rows: [...root.querySelectorAll('a[data-automation-id=jobTitle][href]')].map(a => {
      const row = a.closest('li');
      const field = name => text(row?.querySelector(`[data-automation-id=${name}] dd`));
      return {
        url: a.href, title: text(a),
        requisition: text(row?.querySelector('[data-automation-id=subtitle]')),
        location: field('locations'), timeType: field('time'), posted: field('postedOn'),
      };
    }),
  };
}

export function validatePage(board, page, expected) {
  check(page && boardIdentity(page.url).origin === board.origin &&
    boardIdentity(page.url).board.toLowerCase() === board.board.toLowerCase(),
    'missing listing or redirected to another board');
  const m = /^(\d{1,3}(?:,\d{3})*|\d+) JOBS? FOUND$/i.exec(page.count ?? '');
  check(m, 'missing recognizable Workday listing count');
  const total = Number(m[1].replaceAll(',', ''));
  const current = page.current === null && !page.next ? 1 : Number(page.current);
  check(current === expected, 'unexpected Workday current page');
  check(Array.isArray(page.rows) && page.rows.length > 0 && page.rows.length <= total,
    'empty or incomplete Workday listing; no authoritative zero established');
  const ids = new Set();
  for (const r of page.rows) {
    const u = new URL(r.url);
    const parts = u.pathname.split('/').filter(Boolean);
    if (/^en-US$/i.test(parts[0])) parts.shift();
    check(u.origin === board.origin && !u.username && !u.password && !u.search && !u.hash &&
      parts[0]?.toLowerCase() === board.board.toLowerCase() && parts[1] === 'job' && parts.length >= 3 &&
      typeof r.title === 'string' && r.title.trim() && typeof r.requisition === 'string' && r.requisition.trim(),
      'invalid or cross-board Workday card');
    check(!ids.has(u.href), 'duplicate Workday posting URL on page');
    ids.add(u.href);
  }
  return { total, current, rows: page.rows, next: page.next };
}

export async function collectListing(board, browser, { maxPages = 12, maxJobs = 200 } = {}) {
  const seen = new Map();
  let expectedTotal;
  for (let pageNo = 1; pageNo <= maxPages; pageNo++) {
    const page = validatePage(board, await browser.read(), pageNo);
    expectedTotal ??= page.total;
    check(page.total === expectedTotal, 'Workday total changed mid-scan');
    check(page.total <= maxJobs, `board advertises ${page.total} jobs, exceeding cap ${maxJobs}; narrow the search or review manually`);
    for (const row of page.rows) {
      check(!seen.has(row.url), 'duplicate Workday posting across pages');
      seen.set(row.url, row);
    }
    check(seen.size <= page.total, 'Workday rows exceed advertised total');
    if (!page.next) {
      check(seen.size === page.total, 'Workday ended before advertised total was collected');
      return { board: board.url, advertised: page.total, pages: pageNo, completeListing: true,
        completePostings: false, rows: [...seen.values()] };
    }
    check(seen.size < page.total && pageNo < maxPages, 'Workday listing exceeds page cap or has inconsistent next link');
    await browser.next(pageNo + 1, page.rows[0].url);
  }
  die('Workday pagination exhausted');
}

export async function openChrome(binary, startURL, { intervalMs = 10000 } = {}) {
  const profile = await mkdtemp(join(tmpdir(), 'jobdisco-workday-'));
  let child;
  try { child = spawn(binary, ['--headless', '--disable-gpu', '--no-first-run',
    '--no-default-browser-check', '--disable-background-networking', '--remote-debugging-pipe',
    `--user-data-dir=${profile}`, 'about:blank'], {stdio: ['ignore','ignore','ignore','pipe','pipe']}); }
  catch(e) { await rm(profile,{recursive:true,force:true}); throw e; }
  const pending = new Map();
  let seq = 0, buffer = '', session, stopped, unavailable;
  const origin = new URL(startURL).origin;
  const rejectPending = error => {
    unavailable = error;
    for (const p of pending.values()) { clearTimeout(p.timer); p.reject(error); }
    pending.clear();
  };
  child.on('error', rejectPending);
  child.on('exit', () => rejectPending(new Error('Chrome exited')));
  child.stdio[3].on('error', rejectPending);
  child.stdio[4].setEncoding('utf8');
  child.stdio[4].on('data', chunk => {
    buffer += chunk;
    if (buffer.length > 8_000_000) { rejectPending(new Error('oversized Chrome response')); child.kill(); return; }
    let at;
    while ((at = buffer.indexOf('\0')) >= 0) {
      let m;
      try { m = JSON.parse(buffer.slice(0, at)); } catch { rejectPending(new Error('invalid Chrome message')); break; }
      buffer = buffer.slice(at + 1);
      if (m.id) {
        const p = pending.get(m.id);
        if (p) { clearTimeout(p.timer); pending.delete(m.id);
          m.error ? p.reject(new Error(m.error.message)) : p.resolve(m.result); }
      } else if (m.method === 'Network.responseReceived') {
        const r = m.params.response;
        if (new URL(r.url).origin === origin && [401,403,429,503].includes(r.status)) {
          stopped ??= `Workday public browser request returned HTTP ${r.status}; stop, do not retry`;
        }
      }
    }
  });
  function cmd(method, params = {}, sid) {
    if (unavailable) return Promise.reject(unavailable);
    const id = ++seq;
    return new Promise((resolve,reject) => {
      const timer = setTimeout(() => {pending.delete(id);reject(new Error(`Chrome timeout: ${method}`));}, 20000);
      pending.set(id,{resolve,reject,timer});
      child.stdio[3].write(JSON.stringify({id,method,params,...(sid?{sessionId:sid}:{})})+'\0');
    });
  }
  const guard = () => { if (stopped) die(stopped); };
  const evaluate = async expression => {
    guard(); const result = await cmd('Runtime.evaluate',{expression, returnByValue:true},session);
    guard(); check(!result.exceptionDetails,'Chrome DOM evaluation failed'); return result.result.value;
  };
  const readRaw = () => evaluate(`(${pageDOM.toString()})()`);
  async function waitFor(predicate) {
    const until = Date.now() + 20000;
    while(Date.now() < until) {
      guard(); const state = await readRaw();
      if (state && predicate(state)) { await delay(500); guard(); return state; }
      await delay(500);
    }
    die('Workday UI failed to reach a verifiable listing state');
  }
  const close = async () => {
    if (child.exitCode === null) {
      child.kill('SIGTERM');
      await Promise.race([new Promise(r=>child.once('exit',r)),delay(2000)]);
      if(child.exitCode === null)child.kill('SIGKILL');
    }
    await rm(profile,{recursive:true,force:true}).catch(()=>{});
  };
  try {
    const target = (await cmd('Target.createTarget',{url:'about:blank'})).targetId;
    session = (await cmd('Target.attachToTarget',{targetId:target,flatten:true})).sessionId;
    await cmd('Page.enable',{},session);
    await cmd('Network.enable',{},session);
    await cmd('Page.navigate',{url:startURL},session);
    await waitFor(s=>!!s.count && s.rows.length > 0);
    return {
      read: async () => {guard();return readRaw();},
      next: async (pageNo, first) => {
        await delay(intervalMs); guard();
        check(await evaluate(`(()=>{const b=document.querySelector('nav[aria-label=pagination] button[aria-label=next]');if(!b||b.disabled||b.getAttribute('aria-disabled')==='true')return false;b.click();return true;})()`), 'missing public next control');
        await waitFor(s=>Number(s.current)===pageNo && s.rows.length && s.rows[0].url!==first);
      },
      close,
    };
  } catch(e) { await close(); throw e; }
}

async function main() {
  const args = process.argv.slice(2);
  check(args.length === 1, 'usage: node scripts/workday-chrome.mjs https://tenant.wdN.myworkdayjobs.com/board');
  const board = boardIdentity(args[0]);
  // The actual installed browser, not a spoofed UA or a user's logged-in session.
  const browser = await openChrome(process.env.JOBDISCO_CHROME_BINARY || '/usr/bin/chromium',board.url);
  try { console.log(JSON.stringify(await collectListing(board,browser),null,2)); }
  finally { await browser.close(); }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main().catch(e=>{
  console.error(JSON.stringify({completeListing:false, completePostings:false,error:e.message}));process.exitCode=1;
});

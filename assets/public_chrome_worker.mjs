// Runs entirely inside a disposable, networkless bubblewrap sandbox.
// The host Rust process brokers only approved public GET resources.
// No session/CDP connection to an existing browser, click, login or form action.
import { spawn } from 'node:child_process';
import readline from 'node:readline';

const lines = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const waiting = new Map();
let start;
const started = new Promise(resolve => { start = resolve; });
lines.on('line', line => {
  try {
    const msg = JSON.parse(line);
    if (msg.type === 'start') start(msg);
    else if (msg.type === 'resource') {
      const resolve = waiting.get(msg.id);
      if (resolve) { waiting.delete(msg.id); resolve(msg); }
    }
  } catch { /* invalid input results in bounded timeout */ }
});
const say = msg => process.stdout.write(JSON.stringify(msg) + '\n');
let chrome;
const pending = new Map();
let seq = 0;
let buffer = '';
let active = 0;
let lastActivity = Date.now();
let mainStatus = null;
let session;
let target;
const sleep = ms => new Promise(r => setTimeout(r, ms));
const deadline = Date.now() + 85000;
function command(method, params = {}, sid) {
  const id = ++seq;
  const msg = { id, method, params };
  if (sid) msg.sessionId = sid;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { pending.delete(id); reject(new Error('CDP timeout: ' + method)); }, method === "Page.navigate" ? 60000 : 25000);
    pending.set(id, {resolve,reject,timer});
    chrome.stdio[3].write(JSON.stringify(msg) + '\0');
  });
}
async function event(msg) {
  if (msg.id) {
    const p = pending.get(msg.id);
    if (p) {
      pending.delete(msg.id); clearTimeout(p.timer);
      if (msg.error) p.reject(new Error(msg.error.message)); else p.resolve(msg.result);
    }
    return;
  }
  if (msg.method !== 'Fetch.requestPaused') return;
  const event = msg.params;
  const sid = msg.sessionId;
  // Non-text resources are never needed for listing extraction; abort them
  // before they can consume a host-fetch slot. Chrome has no network route.
  if (!['Document','Script','Stylesheet','XHR','Fetch'].includes(event.resourceType)) {
    try { await command('Fetch.failRequest',{requestId:event.requestId,errorReason:'BlockedByClient'},sid); } catch {}
    return;
  }
  active++; lastActivity = Date.now();
  try {
    const id = 'resource-' + ++seq;
    const response = await new Promise(resolve => {
      waiting.set(id, resolve);
      say({type:'fetch', id, url:event.request.url, method:event.request.method,
        resource_type:event.resourceType});
      setTimeout(() => {if(waiting.delete(id))resolve({ok:false});}, 45000).unref();
    });
    if (!response.ok) {
      await command('Fetch.failRequest',{requestId:event.requestId,errorReason:'BlockedByClient'},sid);
    } else {
      if (event.resourceType === 'Document') mainStatus = response.status;
      await command('Fetch.fulfillRequest',{requestId:event.requestId,responseCode:response.status,
        responseHeaders:response.headers,body:Buffer.from(response.body,'utf8').toString('base64')},sid);
    }
  } catch { /* failed resource cannot be considered an authoritative snapshot */ }
  finally {active--;lastActivity=Date.now();}
}
async function main() {
  const req = await started;
  chrome = spawn('/usr/bin/chromium', [
    '--headless','--disable-gpu','--no-first-run','--no-default-browser-check',
    '--disable-background-networking','--disable-extensions','--disable-sync',
    '--disable-component-update','--no-proxy-server','--disable-quic',
    '--remote-debugging-pipe','--user-data-dir=/tmp/chrome-profile','about:blank'
  ], {stdio:['ignore','ignore','ignore','pipe','pipe']});
  chrome.on('error',e=>{say({type:'error',error:String(e)});process.exit(1);});
  chrome.on('exit',()=>{for(const p of pending.values())p.reject(new Error('Chrome exited'));pending.clear();});
  chrome.stdio[4].setEncoding('utf8');
  chrome.stdio[4].on('data',chunk=>{
    buffer+=chunk;
    let i;
    while((i=buffer.indexOf('\0'))!==-1){
      const line=buffer.slice(0,i);buffer=buffer.slice(i+1);
      try{void event(JSON.parse(line));}catch{}
    }
  });
  target=(await command('Target.createTarget',{url:'about:blank'})).targetId;
  session=(await command('Target.attachToTarget',{targetId:target,flatten:true})).sessionId;
  await command('Page.enable',{},session);
  await command('Fetch.enable',{patterns:[{urlPattern:'*',requestStage:'Request'}]},session);
  await command('Network.enable',{},session);
  await command('Network.setCacheDisabled',{cacheDisabled:true},session);
  await command('Network.setBypassServiceWorker',{bypass:true},session);
  await command('Page.navigate',{url:req.url},session);
  // Wait for JS to render and mediated requests to settle. Never click
  // buttons, scroll to change server state, or run caller-provided scripts.
  const earliest=Date.now()+1500;
  while(Date.now()<deadline && (Date.now()<earliest || active || Date.now()-lastActivity<1500)){
    await sleep(150);
  }
  if(active || Date.now()>=deadline)throw new Error('public rendering time budget exceeded');
  const res=await command('Runtime.evaluate',{expression:'(()=>{const html=document.documentElement.outerHTML;if(html.length>3000000)throw new Error("DOM too large");return JSON.stringify({url:location.href,title:document.title,html})})()',returnByValue:true},session);
  const result=JSON.parse(res.result.value);
  say({type:'result',...result,status:mainStatus});
}
try { await main(); } catch(e) {say({type:'error',error:String(e)});}
finally {lines.close();chrome?.kill('SIGTERM');setTimeout(()=>process.exit(0),500).unref();}

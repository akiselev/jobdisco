import test from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { existsSync } from 'node:fs';
import { openChrome } from '../scripts/workday-chrome.mjs';
const binary=process.env.JOBDISCO_CHROME_BINARY||'/usr/bin/chromium';
async function fixture(denied) {
  const server=createServer((req,res)=>{
    if(req.url==='/next'){res.writeHead(429,{'content-type':'text/plain'});res.end('rate limited');return}
    res.writeHead(200,{'content-type':'text/html'});
    res.end(`<!doctype html><html><body>
      <section data-automation-id="jobResults">
      <p data-automation-id="jobFoundText">2 JOBS FOUND</p>
      <ul id="rows"><li><a data-automation-id="jobTitle" href="/board/job/R1">First job</a>
      <ul data-automation-id="subtitle"><li>REQ1</li></ul></li></ul>
      <nav aria-label="pagination"><button id="current" aria-current="page">1</button><button aria-label="next" id="next">Next</button></nav>
      </section><script>
      document.getElementById('next').addEventListener('click',async()=>{
       if(${denied}){await fetch('/next');return}
       document.getElementById('rows').innerHTML='<li><a data-automation-id="jobTitle" href="/board/job/R2">Second job</a><ul data-automation-id="subtitle"><li>REQ2</li></ul></li>';
       document.getElementById('current').textContent='2';document.getElementById('next').remove();
      });
      </script></body></html>`);
  });
  await new Promise(r=>server.listen(0,'127.0.0.1',r));
  return {url:'http://127.0.0.1:'+server.address().port+'/board',close:()=>new Promise(r=>server.close(r))};
}
test('real Chromium loads a synthetic JS listing and clicks actual pagination', {skip:!existsSync(binary)}, async()=>{
 const f=await fixture(false);let b;
 try{b=await openChrome(binary,f.url,{intervalMs:10});const p=await b.read();
 assert.equal(p.rows[0].requisition,'REQ1');assert.equal(p.current,'1');assert.equal(p.next,true);
 await b.next(2,p.rows[0].url);const q=await b.read();assert.equal(q.rows[0].requisition,'REQ2');assert.equal(q.current,'2');assert.equal(q.next,false);
 } finally {await b?.close();await f.close()}
});
test('real Chromium stops after a rate-limited browser Fetch', {skip:!existsSync(binary)}, async()=>{
 const f=await fixture(true);let b;
 try{b=await openChrome(binary,f.url,{intervalMs:10});const p=await b.read();
 await assert.rejects(b.next(2,p.rows[0].url),/HTTP 429/);await assert.rejects(b.read(),/HTTP 429/);
 } finally {await b?.close();await f.close()}
});

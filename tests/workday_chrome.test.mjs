import test from 'node:test';
import assert from 'node:assert/strict';
import {boardIdentity,validatePage,collectListing} from '../scripts/workday-chrome.mjs';
const base='https://usc.wd5.myworkdayjobs.com/ExternalUSCCareers';
const board=boardIdentity(base);
const row=n=>({url:base+'/job/Glendale-CA/Job_REQ'+n,title:'Job '+n,requisition:'REQ'+n,location:'Glendale, CA'});
const page=(n,total,rows,next)=>({url:base,count:total+' JOBS FOUND',current:''+n,rows,next});
function mocked(pages){let i=0;return {read:async()=>pages[i],next:async(n)=>{assert.equal(n,i+2);i++}}}
test('complete Workday listing preserves actual per-posting href and requisition',async()=>{
  const r=await collectListing(board,mocked([page(1,3,[row(1),row(2)],true),page(2,3,[row(3)],false)]));
  assert.equal(r.pages,2);assert.equal(r.advertised,3);assert.equal(r.completeListing,true);assert.equal(r.completePostings,false);
  assert.deepEqual(r.rows.map(r=>r.requisition),['REQ1','REQ2','REQ3']);
});
test('never treat truncated, repeated, or changing result set as complete',async()=>{
  for(const p of [[page(1,2,[row(1)],false)],[page(1,2,[row(1)],true),page(2,2,[row(1)],false)],[page(1,2,[row(1)],true),page(2,3,[row(2)],false)]])
    await assert.rejects(collectListing(board,mocked(p)));
  await assert.rejects(collectListing(board,mocked([page(1,680,[row(1)],true)])),/exceeding cap/);
  await assert.rejects(collectListing(board,mocked([page(1,2,[row(1)],true)]),{maxPages:1}),/page cap/);
});
test('unknown, zero, cross-board or unsafe source fails closed',()=>{
  for(const p of [page(1,0,[],false),page(2,1,[row(1)],false),{...page(1,1,[row(1)],false),count:'Loading'},page(1,1,[{...row(1),url:'https://example.com/job/1'}],false)]) assert.throws(()=>validatePage(board,p,1));
  for(const u of ['http://usc.wd5.myworkdayjobs.com/ExternalUSCCareers','https://usc.wd5.myworkdayjobs.com.evil.test/ExternalUSCCareers',base+'?q=engineer',base+'/job/1']) assert.throws(()=>boardIdentity(u));
});

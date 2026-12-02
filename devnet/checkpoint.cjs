// Local-only batch submitter; public disposable miner key comes from probe.cjs.
// The sequencer does not wait for this worker or for an L1 confirmation.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const {t,l1,l2,out,publisher,publisherKey,bridge,json,events,call,send,receipt,sleep}=require('./probe.cjs');
assert(['juice-checkpoint-v1','juice-checkpoint-v2','juice-checkpoint-v3','juice-checkpoint-v4'].includes(bridge));
const N=20, outbox=path.join(out,'checkpoint-outbox.json');
function save(value){fs.writeFileSync(outbox+'.tmp',JSON.stringify(value,null,2));fs.renameSync(outbox+'.tmp',outbox)}
async function committedHeight(){const cv=await t.callReadOnlyFunction({network:l1,contractAddress:publisher,contractName:bridge,functionName:'get-checkpoint-height',functionArgs:[],senderAddress:publisher});return Number(cv.value)}
(async()=>{
 assert.equal((await json(l2,'/v2/info')).l1_subnet_governing_contract,`${publisher}.${bridge}`);
 for(;;){
  if(fs.existsSync(path.join(out,'stop-checkpoint')))break;
  const height=await committedHeight();
  let pending=fs.existsSync(outbox)?JSON.parse(fs.readFileSync(outbox)):null;
  if(pending&&pending.end<=height){fs.unlinkSync(outbox);pending=null}
  if(!pending){
   const blocks=events('l2').filter(e=>e.path==='/new_block'&&e.body.block_height>height).map(e=>e.body).sort((a,b)=>a.block_height-b.block_height).slice(0,N);
   if(blocks.length<N){await sleep(250);continue}
   blocks.forEach((b,i)=>{assert.equal(b.block_height,height+i+1);if(i)assert.equal(b.parent_block_hash,blocks[i-1].block_hash);assert(b.withdrawal_root)});
   const info=await json(l1,'/v2/info');
   const tip=events('l1').findLast(e=>e.path==='/new_block'&&e.body.block_height===info.stacks_tip_height)?.body;
   if(!tip){await sleep(500);continue}
   const cv=blocks.map(b=>t.tupleCV({block:t.bufferCV(Buffer.from(b.block_hash.replace(/^0x/,''),'hex')),height:t.uintCV(b.block_height),'withdrawal-root':t.bufferCV(Buffer.from(b.withdrawal_root.replace(/^0x/,''),'hex'))}));
   const tx=await call(l1,publisherKey,publisher,bridge,'commit-batch',[t.listCV(cv),t.bufferCV(Buffer.from(tip.index_block_hash.replace(/^0x/,''),'hex')),t.uintCV(tip.block_height)]);
   pending={start:height+1,end:height+N,txid:'0x'+tx.txid(),raw:Buffer.from(tx.serialize()).toString('hex'),roots:blocks.map(b=>b.withdrawal_root)};
   save(pending);
  }
  try{
   const tx=t.deserializeTransaction(pending.raw);
   // A prior run may have broadcast before it exited; confirmed height is authoritative.
   const exists=events('l1').some(e=>e.path==='/new_block'&&e.body.transactions?.some(tx=>tx.txid===pending.txid));
   if(!exists)await send(tx,l1,'checkpoint-broadcast');
   const r=await receipt('l1',pending.txid);
   assert.equal(await committedHeight(),pending.end);
   fs.appendFileSync(path.join(out,'checkpoints.jsonl'),JSON.stringify({...pending,raw:undefined,l1Height:r.record.body.block_height,confirmedAt:r.record.received_at})+'\n');
   fs.unlinkSync(outbox);
  }catch(e){console.error('Checkpoint stopped; outbox retained:',e.message);throw e}
 }
})().catch(e=>{console.error(e);process.exitCode=1});

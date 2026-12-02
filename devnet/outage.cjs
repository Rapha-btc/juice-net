// Demonstrate full L2 execution while the actual L1 node is paused; always unpause.
const {execFileSync}=require('node:child_process');
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict');
const {l1,l2,user,userKey,json,out,call,send,receipt,sleep}=require('./probe.cjs');
(async()=>{
 const before={time:Date.now(),l1:await json(l1,'/v2/info'),l2:await json(l2,'/v2/info')};
 let txid,after;
 execFileSync('docker',['pause','juice-net-nakamoto']);
 try{
  txid=await send(await call(l2,userKey,user,'juice-probe','increment',[]),l2,'L2-call-during-L1-outage');
  await receipt('l2',txid);
  await sleep(15000);
  after={time:Date.now(),l2:await json(l2,'/v2/info')};
  assert(after.l2.stacks_tip_height-before.l2.stacks_tip_height>=20);
 }finally{execFileSync('docker',['unpause','juice-net-nakamoto'])}
 const result={before,after,txid,pass:true};fs.writeFileSync(path.join(out,'outage.json'),JSON.stringify(result,null,2));console.log(JSON.stringify({pass:true,fullBlocks:after.l2.stacks_tip_height-before.l2.stacks_tip_height}));
})().catch(e=>{console.error(e);process.exitCode=1});

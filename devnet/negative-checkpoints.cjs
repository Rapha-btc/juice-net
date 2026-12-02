// Run only with checkpoint worker stopped and its outbox confirmed/empty.
const assert=require('node:assert/strict'),fs=require('node:fs'),path=require('node:path');
const p=require('./probe.cjs');const {t,l1,out,publisher,publisherKey,user,userKey,bridge,call,send,json,wait,events,balance}=p;
async function height(){return Number((await t.callReadOnlyFunction({network:l1,contractAddress:publisher,contractName:bridge,functionName:'get-checkpoint-height',functionArgs:[],senderAddress:publisher})).value)}
async function rejected(label,key,fn,args,expected){const txid=await send(await call(l1,key,publisher,bridge,fn,args),l1,label);const r=await wait(label,()=>events('l1').find(e=>e.path==='/new_block'&&e.body.transactions.some(tx=>tx.txid===txid)));const tx=r.body.transactions.find(tx=>tx.txid===txid),result=t.cvToString(t.deserializeCV(tx.raw_result));assert.equal(result,expected);assert.equal(tx.status,'abort_by_response');return {label,txid,result,pass:true}}
(async()=>{
 assert(!fs.existsSync(path.join(out,'checkpoint-outbox.json')),'Stop worker after last confirmation; leave no pending checkpoint');
 const initial=await height(),info=await json(l1,'/v2/info');const tip=events('l1').findLast(e=>e.path==='/new_block'&&e.body.block_height===info.stacks_tip_height).body;
 const args=[t.bufferCV(Buffer.from(tip.index_block_hash.slice(2),'hex')),t.uintCV(tip.block_height)];
 const fakeRoot=t.bufferCV(Buffer.alloc(32,0xa5));
 const batch=Array.from({length:20},(_,i)=>t.tupleCV({block:t.bufferCV(Buffer.alloc(32,0x42)),height:t.uintCV(initial+i+1),'withdrawal-root':fakeRoot}));
 const results=[];
 results.push(await rejected('unauthorized-batch',userKey,'commit-batch',[t.listCV(batch),...args],'(err 2)'));
 results.push(await rejected('empty-batch',publisherKey,'commit-batch',[t.listCV([]),...args],'(err 41)'));
 batch[1]=t.tupleCV({block:t.bufferCV(Buffer.alloc(32,0x42)),height:t.uintCV(initial+3),'withdrawal-root':fakeRoot});
 results.push(await rejected('noncontiguous-batch-rolls-back-roots',publisherKey,'commit-batch',[t.listCV(batch),...args],'(err 40)'));
 assert.equal(await height(),initial);
 const map=await json(l1,`/v2/map_entry/${publisher}/${bridge}/withdrawal-roots-map?proof=0`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(t.cvToHex(fakeRoot))});assert.equal(t.cvToString(t.deserializeCV(map.data)),'none');
 const loop=JSON.parse(fs.readFileSync(path.join(out,'loop-result.json')));const cv={};for(const k of ['withdrawal_root','withdrawal_leaf_hash','sibling_hashes'])cv[k]=t.deserializeCV(loop.proof[k]);const escrow=await balance(l1,`${publisher}.${bridge}`);
 results.push(await rejected('withdrawal-replay',userKey,'withdraw-stx',[t.uintCV(loop.withdraw),t.standardPrincipalCV(user),t.uintCV(0),t.uintCV(loop.withdrawalHeight),cv.withdrawal_root,cv.withdrawal_leaf_hash,cv.sibling_hashes],'(err 9)'));
 assert.equal(await balance(l1,`${publisher}.${bridge}`),escrow);
 fs.writeFileSync(path.join(out,'negative-tests.json'),JSON.stringify({passed:results.length,failed:0,results},null,2));console.log(JSON.stringify(results));
})().catch(e=>{console.error(e);process.exitCode=1});

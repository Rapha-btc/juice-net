// Public, disposable keys from upstream LOCAL_TESTING.md; never fund on a real network.
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const t = require('@stacks/transactions');
const { StacksTestnet } = require('@stacks/network');
const out = path.resolve(process.env.JUICE_RUN_DIR || path.join(__dirname, '../artifacts/devnet'));
const publisherKey = '0916e2eb04b5702e0e946081829cee67d3bb76e1792af506646843db9252ff4101';
const userKey = 'aaf57b4730f713cf942bc63f0801c4a62abe5a6ac8e3da10389f9ca3420b0dc701';
const publisher = t.getAddressFromPrivateKey(publisherKey, t.TransactionVersion.Testnet);
const user = t.getAddressFromPrivateKey(userKey, t.TransactionVersion.Testnet);
const bridge = process.env.JUICE_BRIDGE || 'subnet-v3-0-1', fee = 10000n;
const l1 = new StacksTestnet({ url: 'http://127.0.0.1:28443' });
const l2 = new StacksTestnet({ url: 'http://127.0.0.1:29443' });
l2.chainId = 0x55005500;
const sleep = ms => new Promise(r => setTimeout(r,ms));
const log = (label,data) => console.log(JSON.stringify({at:new Date().toISOString(),label,...data}));
async function json(net, endpoint, options) {
  assert(['http://127.0.0.1:28443','http://127.0.0.1:29443'].includes(net.coreApiUrl));
  const r=await fetch(net.coreApiUrl+endpoint, {...options,signal:AbortSignal.timeout(5000)});
  if (!r.ok) throw new Error(`${r.status} ${endpoint}: ${await r.text()}`);
  return r.json();
}
async function wait(label,fn,timeout=240000) {
  const start=Date.now(); let last;
  while (Date.now()-start<timeout) {
    try { const value=await fn(); if(value) return value; } catch(e) { last=e.message; }
    await sleep(500);
  }
  throw new Error(`Timeout ${label}: ${last||'condition not met'}`);
}
function events(layer) {
  const file=path.join(out,`${layer}-events.jsonl`);
  if(!fs.existsSync(file)) return [];
  return fs.readFileSync(file,'utf8').trim().split('\n').filter(Boolean).flatMap(line=>{try{return [JSON.parse(line)];}catch{return [];}});
}
async function account(net,addr=user) { return json(net,`/v2/accounts/${addr}?proof=0`); }
async function balance(net,addr=user) { return BigInt((await account(net,addr)).balance); }
async function send(tx,net,label) {
  assert.equal(tx.chainId,net===l1?0x80000000:0x55005500);
  const r=await t.broadcastTransaction(tx,net);
  if(r.error) { const e=new Error(JSON.stringify(r)); e.reason=r.reason; throw e; }
  log(label,{txid:r.txid}); return `0x${r.txid.replace(/^0x/,'')}`;
}
async function receipt(layer,txid) {
  const record=await wait(`receipt ${layer} ${txid}`,()=>events(layer).find(e=>e.path==='/new_block'&&e.body.transactions?.some(tx=>tx.txid===txid)));
  const tx=record.body.transactions.find(tx=>tx.txid===txid);
  assert.equal(tx.status,'success',JSON.stringify(tx));
  const result=t.cvToString(t.deserializeCV(tx.raw_result));
  assert(!result.startsWith('(err '),result);
  log('confirmed',{layer,txid,height:record.body.block_height,result});
  return {record,tx,result};
}
async function deploy(net,key,name,code,nonce) {
  const addr=t.getAddressFromPrivateKey(key,t.TransactionVersion.Testnet);
  return t.makeContractDeploy({network:net,senderKey:key,contractName:name,codeBody:code,clarityVersion:net===l1 && name===bridge && process.env.JUICE_BRIDGE ? 3 : t.ClarityVersion.Clarity2,fee:BigInt(Math.max(Number(fee),Buffer.byteLength(code)*2+1000)),nonce:nonce??(await account(net,addr)).nonce,anchorMode:t.AnchorMode.OnChainOnly});
}
async function call(net,key,address,name,fn,args,extra={}) {
  const addr=t.getAddressFromPrivateKey(key,t.TransactionVersion.Testnet);
  return t.makeContractCall({network:net,senderKey:key,contractAddress:address,contractName:name,functionName:fn,functionArgs:args,fee,nonce:(await account(net,addr)).nonce,postConditionMode:t.PostConditionMode.Allow,anchorMode:t.AnchorMode.Any,...extra});
}
async function setup() {
  await wait('L1 epoch 2.1', async()=> (await json(l1,'/v2/info')).burn_block_height>=5);
  for(const name of ['sip-traits','subnet-traits-v1',bridge]) {
    const code=fs.readFileSync(path.join(out,'contracts',`${name}.clar`),'utf8');
    let existing;
    try { existing=await json(l1,`/v2/contracts/source/${publisher}/${name}?proof=0`); } catch(e) { if(!e.message.startsWith('404 ')) throw e; }
    if(existing) { assert.equal(existing.source,code); log('already-deployed',{name}); continue; }
    await receipt('l1',await send(await deploy(l1,publisherKey,name,code),l1,`deploy ${name}`));
  }
  await wait('L2 mining',async()=> (await json(l2,'/v2/info')).stacks_tip_height>=2);
  log('devnet-ready',{l1:await json(l1,'/v2/info'),l2:await json(l2,'/v2/info')});
}
async function loop() {
  await wait('L2 RPC ready',async()=>(await json(l2,'/v2/info')).stacks_tip_height>=2);
  const before={l1:await balance(l1),l2:await balance(l2),escrow:await balance(l1,`${publisher}.${bridge}`)};
  const deposit=100000000n,withdraw=25000000n;
  const txids={};
  txids.deposit=await send(await call(l1,userKey,publisher,bridge,'deposit-stx',[t.uintCV(deposit),t.standardPrincipalCV(user)]),l1,'deposit');
  await receipt('l1',txids.deposit);
  await wait('L2 deposit credit',async()=>await balance(l2)===before.l2+deposit);
  assert.equal(await balance(l1,`${publisher}.${bridge}`),before.escrow+deposit);
  log('deposit-credited',{amount:deposit.toString(),l2Balance:(await balance(l2)).toString()});
  const code=`(define-data-var count uint u0)\n(define-public (increment) (ok (var-set count (+ (var-get count) u1))))\n(define-read-only (get-count) (var-get count))\n(define-public (withdraw (amount uint)) (contract-call? 'ST000000000000000000002AMW42H.subnet stx-withdraw? amount tx-sender))`;
  txids.deploy=await send(await deploy(l2,userKey,'juice-probe',code),l2,'deploy L2 contract');
  await receipt('l2',txids.deploy);
  txids.increment=await send(await call(l2,userKey,user,'juice-probe','increment',[]),l2,'call L2 contract');
  await receipt('l2',txids.increment);
  const count=await t.callReadOnlyFunction({network:l2,contractAddress:user,contractName:'juice-probe',functionName:'get-count',functionArgs:[],senderAddress:user});
  assert.equal(t.cvToString(count),'u1');
  txids.withdrawL2=await send(await call(l2,userKey,user,'juice-probe','withdraw',[t.uintCV(withdraw)]),l2,'withdraw L2');
  const mined=await receipt('l2',txids.withdrawL2);
  const height=mined.record.body.block_height;
  const proof=await wait('withdrawal proof',()=>json(l2,`/v2/withdrawal/stx/${height}/${user}/0/${withdraw}`));
  const cv={}; for(const k of ['withdrawal_root','withdrawal_leaf_hash','sibling_hashes']) cv[k]=t.deserializeCV(proof[k]);
  await wait('withdrawal root on L1',async()=>{
    const r=await json(l1,`/v2/map_entry/${publisher}/${bridge}/withdrawal-roots-map?proof=0`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(t.cvToHex(cv.withdrawal_root))});
    return t.cvToString(t.deserializeCV(r.data))==='(some true)';
  });
  txids.withdrawL1=await send(await call(l1,userKey,publisher,bridge,'withdraw-stx',[t.uintCV(withdraw),t.standardPrincipalCV(user),t.uintCV(0),t.uintCV(height),cv.withdrawal_root,cv.withdrawal_leaf_hash,cv.sibling_hashes]),l1,'withdraw L1');
  await receipt('l1',txids.withdrawL1);
  const after={l1:await balance(l1),l2:await balance(l2),escrow:await balance(l1,`${publisher}.${bridge}`)};
  assert.equal(after.l1,before.l1-deposit+withdraw-2n*fee);
  assert.equal(after.l2,before.l2+deposit-withdraw-3n*fee);
  assert.equal(after.escrow,before.escrow+deposit-withdraw);
  const report={before,after,deposit,withdraw,fee,txids,withdrawalHeight:height,proof};
  fs.writeFileSync(path.join(out,'loop-result.json'),JSON.stringify(report,(_,v)=>typeof v==='bigint'?v.toString():v,2)+'\n');
  log('loop-pass',{txids});
}
async function traffic() {
  let nonce=(await account(l2)).nonce;
  const count=Number(process.argv[3]||80), interval=Number(process.argv[4]||250);
  const submitted=[];
  for(let i=0;i<count;i++) {
    const tx=await call(l2,userKey,user,'juice-probe','increment',[],{nonce:nonce++,anchorMode:t.AnchorMode.Any});
    const deadline=Date.now()+120000;
    for(;;) {
      try { submitted.push(await send(tx,l2,'load')); break; }
      catch(e) { if(e.reason!=='TooMuchChaining'||Date.now()>deadline) throw e; log('mempool-backpressure',{nonce:nonce-1,reason:e.reason}); await sleep(500); }
    }
    await sleep(interval);
  }
  await receipt('l2',submitted.at(-1));
  fs.writeFileSync(path.join(out,`traffic-${Date.now()}.json`),JSON.stringify(submitted,null,2));
}
module.exports={t,l1,l2,out,publisher,publisherKey,user,userKey,bridge,fee,json,wait,events,account,balance,send,receipt,deploy,call,sleep,setup,loop,traffic};
if(require.main===module) (async()=>{ const mode=process.argv[2]||'setup'; if(mode==='setup')await setup(); else if(mode==='loop')await loop(); else if(mode==='traffic')await traffic(); else throw Error('unknown mode'); })().catch(e=>{console.error(e);process.exitCode=1;});

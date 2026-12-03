// Loopback-only, disposable upstream test keys. No L1 endpoint exists in this harness.
const fs = require('node:fs'), path = require('node:path'), crypto = require('node:crypto');
const assert = require('node:assert/strict');
const t = require('../devnet/node_modules/@stacks/transactions');
const {StacksTestnet} = require('../devnet/node_modules/@stacks/network');
const out = process.env.JUICE_SMOKE_DIR;
assert(out && path.isAbsolute(out));
const origin = 'http://127.0.0.1:39443';
const network = new StacksTestnet({url:origin}); network.chainId = 0x55005500;
const key = 'aaf57b4730f713cf942bc63f0801c4a62abe5a6ac8e3da10389f9ca3420b0dc701';
const address = t.getAddressFromPrivateKey(key, t.TransactionVersion.Testnet);
const bridgeAddress = 'ST000000000000000000002AMW42H';
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const report = {address, chainId:network.chainId, transactions:[], checks:{}};
async function rpc(endpoint, options) {
  const response = await fetch(origin+endpoint, {...options, signal:AbortSignal.timeout(4000)});
  const text = await response.text();
  if (!response.ok) throw Error(`${response.status} ${endpoint}: ${text}`);
  return JSON.parse(text);
}
async function until(label, check, timeout=45000) {
  const start=Date.now(); let error;
  while (Date.now()-start<timeout) { try {const value=await check(); if(value)return value;}catch(e){error=e.message;} await sleep(200); }
  throw Error(`Timeout: ${label}; ${error||'not ready'}`);
}
function events() {
  const file=path.join(out,'events.jsonl');
  if(!fs.existsSync(file))return [];
  return fs.readFileSync(file,'utf8').split('\n').filter(Boolean).flatMap(line=>{try{return [JSON.parse(line)];}catch{return [];}});
}
async function send(tx,label,expected,expectedStatus) {
  assert.equal(tx.chainId,network.chainId);
  const result=await t.broadcastTransaction(tx,network);
  assert(!result.error,JSON.stringify(result));
  const txid='0x'+result.txid.replace(/^0x/,'');
  const block=await until(label,()=>events().find(e=>e.path==='/new_block'&&e.body.transactions?.some(tx=>tx.txid===txid)));
  const receipt=block.body.transactions.find(tx=>tx.txid===txid);
  assert.equal(receipt.status,expectedStatus || (expected?.startsWith('(err ')?'abort_by_response':'success'),JSON.stringify(receipt));
  const value=t.cvToString(t.deserializeCV(receipt.raw_result));
  if(expected!==undefined) assert.equal(value,expected,label);
  await until('canonical '+label,async()=>(await rpc('/v2/info')).stacks_tip_height>=block.body.block_height);
  const entry={label,txid,height:block.body.block_height,status:receipt.status,result:value};report.transactions.push(entry);console.log(JSON.stringify(entry));
  return entry;
}
async function nonce(){return (await rpc(`/v2/accounts/${address}?proof=0`)).nonce;}
async function call(name,fn,args,expected,issuer=address,options={}) {
  const tx=await t.makeContractCall({network,senderKey:key,contractAddress:issuer,contractName:name,functionName:fn,functionArgs:args,
    fee:10000n,nonce:await nonce(),anchorMode:t.AnchorMode.OnChainOnly,postConditionMode:options.mode ?? t.PostConditionMode.Allow,postConditions:options.postConditions ?? []});
  return send(tx,`${name}.${fn}`,expected,options.status);
}
async function read(name,fn,args=[]) {
  const r=await rpc(`/v2/contracts/call-read/${address}/${name}/${fn}`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({sender:address,arguments:args.map(t.cvToHex)})});
  assert(r.okay,JSON.stringify(r));return t.deserializeCV(r.result);
}
async function main() {
  const info=await until('mockstack anchors',async()=>{const i=await rpc('/v2/info');return i.stacks_tip_height>=2&&i;});
  assert.equal(info.network_id,network.chainId);report.initialInfo=info;
  // Inject a mock deposit fixture through the local mockstack event channel, not an L1 transaction.
  const value=t.tupleCV({event:t.stringAsciiCV('deposit-stx'),amount:t.uintCV(100000000),sender:t.standardPrincipalCV(address)});
  const event={block_height:1,burn_block_time:1,block_time:2,index_block_hash:'0x'+'a1'.repeat(32),parent_index_block_hash:'0x'+'00'.repeat(32),
    events:[{txid:'0x'+'a2'.repeat(32),event_index:0,committed:true,type:'contract_event',contract_event:{contract_identifier:bridgeAddress+'.bridge',topic:'print',raw_value:t.cvToHex(value)}}]};
  const injected=await fetch('http://127.0.0.1:39303/new_block',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(event)});
  assert.equal(injected.status,200);
  await until('mock deposit credit',async()=>BigInt((await rpc(`/v2/accounts/${address}?proof=0`)).balance)===100000000n);
  for(const name of ['sip010','sip009','c6-probe','nft-probe','trait-router']) {
    const code=fs.readFileSync(path.join(__dirname,'contracts',name+'.clar'),'utf8');
    const tx=await t.makeContractDeploy({network,senderKey:key,contractName:name,codeBody:code,clarityVersion:6,fee:10000n,nonce:await nonce(),anchorMode:t.AnchorMode.OnChainOnly});
    await send(tx,'deploy '+name,'(ok true)');
    const source=await until('source '+name,()=>rpc(`/v2/contracts/source/${address}/${name}?proof=0`));assert.equal(source.source,code);
    report.checks[name+'SourceSha256']=crypto.createHash('sha256').update(code).digest('hex');
  }
  const futureTx=await t.makeContractDeploy({network,senderKey:key,contractName:'future-c7',codeBody:'(define-public (ping) (ok true))',clarityVersion:7,fee:10000n,nonce:await nonce(),anchorMode:t.AnchorMode.OnChainOnly});
  const futureResult=await t.broadcastTransaction(futureTx,network);
  assert(futureResult.error, 'Epoch 4.0 must reject Clarity 7 at mempool admission');
  report.checks.futureVersionRejected=futureResult;
  await call('c6-probe','fund',[t.uintCV(1000000)],'(ok true)');
  await call('c6-probe','send-stx',[t.standardPrincipalCV(address),t.uintCV(100),t.uintCV(100)],'(ok true)');
  await call('c6-probe','send-stx',[t.standardPrincipalCV(address),t.uintCV(101),t.uintCV(100)],'(err u0)');
  assert.equal(BigInt((await rpc(`/v2/accounts/${address}.c6-probe?proof=0`)).balance),999900n);
  await call('c6-probe','send-ft',[t.standardPrincipalCV(address),t.uintCV(10),t.uintCV(10)],'(ok true)');
  await call('c6-probe','send-ft',[t.standardPrincipalCV(address),t.uintCV(11),t.uintCV(10)],'(err u0)');
  assert.equal(t.cvToString(await read('c6-probe','get-balance',[t.standardPrincipalCV(address)])),'(ok u10)');
  await call('nft-probe','send-nft',[t.uintCV(1),t.uintCV(1),t.standardPrincipalCV(address)],'(ok true)');
  await call('nft-probe','send-nft',[t.uintCV(2),t.uintCV(1),t.standardPrincipalCV(address)],'(err u0)');
  assert.equal(t.cvToString(await read('nft-probe','get-owner',[t.uintCV(1)])),`(ok (some ${address}))`);
  assert.equal(t.cvToString(await read('nft-probe','get-owner',[t.uintCV(2)])),`(ok (some ${address}.nft-probe))`);
  await call('trait-router','send-ft',[t.contractPrincipalCV(address,'c6-probe'),t.uintCV(1),t.standardPrincipalCV(bridgeAddress)],'(ok true)');
  await call('trait-router','send-nft',[t.contractPrincipalCV(address,'nft-probe'),t.uintCV(1),t.standardPrincipalCV(bridgeAddress)],'(ok true)');
  assert.equal(t.cvToString(await read('c6-probe','get-balance',[t.standardPrincipalCV(bridgeAddress)])),'(ok u1)');
  assert.equal(t.cvToString(await read('nft-probe','get-owner',[t.uintCV(1)])),`(ok (some ${bridgeAddress}))`);
  // SIP-040: contract-owned transfers need no originator allowance; origin-owned transfers do.
  await call('c6-probe','send-stx',[t.standardPrincipalCV(address),t.uintCV(1),t.uintCV(1)],'(ok true)',address,{mode:3});
  const beforeOriginator=BigInt((await rpc(`/v2/accounts/${address}.c6-probe?proof=0`)).balance);
  await call('c6-probe','fund',[t.uintCV(1)],undefined,address,{mode:3,status:'abort_by_post_condition'});
  assert.equal(BigInt((await rpc(`/v2/accounts/${address}.c6-probe?proof=0`)).balance),beforeOriginator);
  await call('c6-probe','fund',[t.uintCV(1)],'(ok true)',address,{mode:3,postConditions:[
    t.makeStandardSTXPostCondition(address,t.FungibleConditionCode.Equal,1n),
  ]});
  assert.equal(BigInt((await rpc(`/v2/accounts/${address}.c6-probe?proof=0`)).balance),beforeOriginator+1n);
  report.checks.originatorPostConditions=true;
  const metadata=await read('c6-probe','metadata');
  assert.equal(metadata.data.chain.value,BigInt(network.chainId));
  assert.equal(t.cvToString(metadata.data.contract),`${address}.c6-probe`);
  assert(metadata.data.height.value>0n);assert(metadata.data.time.value>0n);assert.equal(metadata.data.encoded.type,t.ClarityType.OptionalSome);
  report.checks.metadata=t.cvToString(metadata);
  report.checks.historical=t.cvToString(await read('c6-probe','historical',[t.uintCV(metadata.data.height.value-1n)]));
  const digest='44acf6b7e36c1342c2c5897204fe09504e1e2efb1a900377dbc4e7a6a133ec56';
  const sig='f3ac8061b514795b8843e3d6629527ed2afd6b1f6a555a7acabb5e6f79c8c2ac8bf77819ca05a6b2786c76262bf7371cef97b218e96f175a3ccdda2acc058903';
  const pub='031ccbe91c075fc7f4f033bfa248db8fccd3565de94bbfb12f3c59ff46c271bf83';
  assert.equal(t.cvToString(await read('c6-probe','verify-p256',[digest,sig,pub].map(h=>t.bufferCV(Buffer.from(h,'hex'))))),'true');
  const withdrawal=await call('subnet','stx-withdraw?',[t.uintCV(123),t.standardPrincipalCV(address)],undefined,bridgeAddress);
  assert.equal(withdrawal.result,`(ok u${withdrawal.height})`);
  const proof=await rpc(`/v2/withdrawal/stx/${withdrawal.height}/${address}/0/123`);
  const leaf=t.tupleCV({type:t.stringAsciiCV('stx'),height:t.uintCV(withdrawal.height),'withdrawal-id':t.uintCV(0),recipient:t.standardPrincipalCV(address),amount:t.uintCV(123)});
  const hash=buf=>crypto.createHash('sha512-256').update(buf).digest();
  let cursor=hash(Buffer.concat([Buffer.from([0]),Buffer.from(t.serializeCV(leaf))]));
  assert.deepEqual(cursor,Buffer.from(t.deserializeCV(proof.withdrawal_leaf_hash).buffer));
  for(const item of t.deserializeCV(proof.sibling_hashes).list) {
    const sibling=Buffer.from(item.data.hash.buffer),left=item.data['is-left-side'].type===t.ClarityType.BoolTrue;
    cursor=hash(Buffer.concat([Buffer.from([1]),...(left?[sibling,cursor]:[cursor,sibling])]));
  }
  assert.deepEqual(cursor,Buffer.from(t.deserializeCV(proof.withdrawal_root).buffer));report.checks.withdrawalProof=proof;
  await sleep(10000);
  const times=events().filter(e=>e.path==='/new_block').map(e=>e.received_at);
  const intervals=times.slice(1).map((v,i)=>(v-times[i])*1000).sort((a,b)=>a-b);
  report.blockTimeMs={count:intervals.length,median:intervals[Math.floor(intervals.length/2)],p95:intervals[Math.floor(intervals.length*.95)]};
  report.finalInfo=await rpc('/v2/info');
  fs.writeFileSync(path.join(out,'result.json'),JSON.stringify(report,null,2)+'\n');console.log('SMOKE PASSED '+out);
}
main().catch(e=>{fs.writeFileSync(path.join(out,'failure.txt'),e.stack+'\n');console.error(e);process.exitCode=1;});

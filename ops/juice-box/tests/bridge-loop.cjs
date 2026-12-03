// All network I/O is pinned to this machine's disposable L1 and L2 RPC ports.
const fs=require('fs'),path=require('path'),assert=require('assert/strict'),crypto=require('crypto'),{execFileSync}=require('child_process');
const t=require('../../../devnet/node_modules/@stacks/transactions');
const {StacksTestnet}=require('../../../devnet/node_modules/@stacks/network');
const ROOT=path.resolve(__dirname,'../../..'),out=path.resolve(process.argv[2]),action=process.argv[3];
const addresses=JSON.parse(fs.readFileSync(out+'/addresses.json'));
const admin=addresses['admin-key'],miner=addresses['l1-miner-key'],key=fs.readFileSync(out+'/secrets/admin-key','utf8').trim();
const L1=new StacksTestnet({url:'http://127.0.0.1:38443'}),L2=new StacksTestnet({url:process.env.JUICE_USE_PUBLIC_GATEWAY==='1'?'http://127.0.0.1:30445':'http://127.0.0.1:30443'});L2.chainId=0x55005500;
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const bridge=fs.existsSync(out+'/bridge-name')?fs.readFileSync(out+'/bridge-name','utf8').trim():'juice-net-subnet',token='juice-net-test-token';
function events(){return fs.readFileSync(out+'/capture/events.jsonl','utf8').split('\n').filter(Boolean).flatMap(l=>{try{return[JSON.parse(l)]}catch{return[]}});}
async function get(net,p,options){assert([L1,L2].includes(net));const r=await fetch(net.coreApiUrl+p,{...options,signal:AbortSignal.timeout(8000)});if(!r.ok)throw Error(`${r.status} ${p}`);return r.json();}
async function wait(label,fn,ms=240000){const end=Date.now()+ms;let error;while(Date.now()<end){try{const r=await fn();if(r)return r;}catch(e){error=e.message}await sleep(300)}throw Error(`Timeout ${label}: ${error||'condition'}`);}
async function account(net){return get(net,`/v2/accounts/${admin}?proof=0`);}
async function send(net,tx,label,expectErr=false){
 const offset=events().length;
 const r=await t.broadcastTransaction(tx,net);if(r.error)throw Error(JSON.stringify(r));const id='0x'+r.txid.replace(/^0x/,'');
 const e=await wait(label,()=>events().slice(offset).find(e=>e.body.transactions?.some(tx=>tx.txid===id)));
 const result=e.body.transactions.find(tx=>tx.txid===id);const value=t.cvToString(t.deserializeCV(result.raw_result));
 if(!expectErr){assert.equal(result.status,'success',JSON.stringify(result));assert(!value.startsWith('(err '),value);}
 const record={label,txid:id,height:e.body.block_height,result:value,status:result.status};fs.appendFileSync(out+'/transactions.jsonl',JSON.stringify(record)+'\n');console.log(JSON.stringify(record));return record;
}
async function deploy(net,name,code,version=6){const tx=await t.makeContractDeploy({network:net,senderKey:key,contractName:name,codeBody:code,clarityVersion:version,nonce:(await account(net)).nonce,fee:BigInt(Math.max(code.length*2,10000)),anchorMode:t.AnchorMode.OnChainOnly});return send(net,tx,'deploy '+name);}
async function call(net,address,name,fn,args,expectErr=false){const tx=await t.makeContractCall({network:net,senderKey:key,contractAddress:address,contractName:name,functionName:fn,functionArgs:args,nonce:(await account(net)).nonce,fee:10000n,anchorMode:t.AnchorMode.Any,postConditionMode:t.PostConditionMode.Allow});return send(net,tx,fn,expectErr);}
async function read(net,name,fn,args){const r=await get(net,`/v2/contracts/call-read/${admin}/${name}/${fn}`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({sender:admin,arguments:args.map(t.cvToHex)})});assert(r.okay,JSON.stringify(r));return t.deserializeCV(r.result);}
function localTraits(code){return code.replaceAll("'SP3FBR2AGK5H9QBDH3EEN6DF8EK8JY7RX8QJ5SVTE.sip-010-trait-ft-standard.sip-010-trait",'.sip-traits.ft-trait').replaceAll("'SP2PABAF9FTAJYNFZH93XENAJ8FVY99RRM50D2JG9.nft-trait.nft-trait",'.sip-traits.nft-trait');}
async function main(){
 if(action==='bootstrap'){
  await wait('pre-C6 Nakamoto',async()=> (await get(L1,'/v2/info')).burn_block_height>=145,480000);
  const upstream=fs.readFileSync(ROOT+'/artifacts/l1-core-build/stacks-node/src/tests/signer/v0/mod.rs','utf8');
  const source=upstream.match(/fn sbtc_token_stub_source[\s\S]*?r#"([\s\S]*?)"#/)[1];
  await deploy(L1,'sbtc-token',source,2);
  const signer=fs.readFileSync(out+'/Signer.toml','utf8').match(/stacks_private_key\s*=\s*"([0-9a-f]+)"/)[1];
  const pub=t.publicKeyToString(t.getPublicKey(t.createStacksPrivateKey(signer)));
  await deploy(L1,'sbtc-registry',`(define-read-only (get-current-aggregate-pubkey) 0x${pub})`,2);
  const heartbeat=crypto.randomBytes(32).toString('hex')+'01';fs.writeFileSync(out+'/secrets/heartbeat-key',heartbeat,{mode:0o600});
  const who=t.getAddressFromPrivateKey(heartbeat,t.TransactionVersion.Testnet);
  const tx=await t.makeSTXTokenTransfer({network:L1,senderKey:key,recipient:who,amount:10000000n,nonce:(await account(L1)).nonce,fee:10000n,anchorMode:t.AnchorMode.Any});
  await send(L1,tx,'fund local heartbeat');
  fs.writeFileSync(out+'/sbtc-ready','1');console.log('LOCAL POX5 STUBS READY');return;
 }
 if(action==='setup' || action==='setup-finish' || action==='canonical-setup'){
  if(action==='setup' || action==='canonical-setup'){
  await wait('Clarity 6 epoch',async()=> (await get(L1,'/v2/info')).burn_block_height>=165,480000);
  if(action==='setup'){
  await deploy(L1,'sip-traits',fs.readFileSync(ROOT+'/core-contracts/contracts/templates/helper/sip-traits.clar','utf8'));
  await deploy(L1,'subnet-traits',fs.readFileSync(ROOT+'/juice-net-contracts/contracts/subnet-traits.clar','utf8'));
  await deploy(L1,token,localTraits(fs.readFileSync(ROOT+'/juice-net-contracts/contracts/juice-net-test-token.clar','utf8')));
  }
  const source=localTraits(fs.readFileSync(ROOT+'/juice-net-contracts/contracts/juice-net-subnet.clar','utf8'));fs.writeFileSync(out+'/bridge.clar',source);fs.writeFileSync(out+'/bridge.sha256',crypto.createHash('sha256').update(source).digest('hex'));
  await deploy(L1,bridge,source);
  await call(L1,admin,bridge,'update-miner',[t.standardPrincipalCV(miner)]);
  }
  fs.writeFileSync(out+'/pause-mining','1');
  await sleep(3000);
  const blocks=events().filter(e=>e.path==='/new_block' && e.body.transactions?.some(tx=>tx.raw_tx?.startsWith('0x8080000000')));const last=blocks.at(-1).body;
  fs.writeFileSync(out+'/checkpoint.json',JSON.stringify({height:last.block_height,hash:last.index_block_hash.replace(/^0x/,'')}));
  console.log('L1 SETUP PASSED');return;
 }
 if(action==='l2-token' || action==='l2-resume' || action==='deposit'){
  if(action!=='deposit'){
  if(action==='l2-token'){
  await call(L1,admin,bridge,'deposit-stx',[t.uintCV(1000000),t.standardPrincipalCV(admin)]);
  await wait('L1 STX credited for gas',async()=>BigInt((await account(L2)).balance)>=1000000n);
  const code=`(define-fungible-token fake)
   (define-public (deposit-from-burnchain (amount uint) (recipient principal))
    (begin (asserts! (is-eq tx-sender 'ST000000000000000000002AMW42H) (err u1)) (ft-mint? fake amount recipient)))
   (define-public (burn-for-withdrawal (amount uint) (owner principal))
    (begin (asserts! (is-eq contract-caller 'ST000000000000000000002AMW42H.subnet) (err u1)) (ft-burn? fake amount owner)))
   (define-read-only (balance (owner principal)) (ft-get-balance fake owner))
   (define-public (ping) (ok current-contract))`;
  await deploy(L2,token,code);
  }
  await call(L2,admin,token,'ping',[]);
  await call(L1,admin,bridge,'register-new-ft-contract',[t.contractPrincipalCV(admin,token),t.contractPrincipalCV(admin,token)]);
  await call(L1,admin,bridge,'set-daily-cap',[t.someCV(t.contractPrincipalCV(admin,token)),t.uintCV(1000000)]);
  await call(L1,admin,token,'mint',[t.uintCV(1000),t.standardPrincipalCV(admin)]);
  }
  await call(L1,admin,bridge,'deposit-ft-asset',[t.contractPrincipalCV(admin,token),t.uintCV(1000),t.standardPrincipalCV(admin),t.noneCV()]);
  await wait('confirmed FT credit',async()=>t.cvToString(await read(L2,token,'balance',[t.standardPrincipalCV(admin)]))==='u1000');
  const withdrawn=await call(L2,'ST000000000000000000002AMW42H','subnet','ft-withdraw?',[t.contractPrincipalCV(admin,token),t.uintCV(100),t.standardPrincipalCV(admin)]);
  const height=Number(withdrawn.result.match(/u(\d+)/)[1]);
  const proof=await wait('FT proof',()=>get(L2,`/v2/withdrawal/ft/${height}/${admin}/0/${admin}/${token}/100`));
  fs.writeFileSync(out+'/withdrawal.json',JSON.stringify({height,proof}));console.log('L2 WITHDRAWAL PROOF READY');return;
 }
 if(action==='withdraw'){
  const {height,proof}=JSON.parse(fs.readFileSync(out+'/withdrawal.json'));const cvs={};for(const k of ['withdrawal_root','withdrawal_leaf_hash','sibling_hashes'])cvs[k]=t.deserializeCV(proof[k]);
  await wait('settled root',async()=>{
   const r=await get(L1,`/v2/map_entry/${admin}/${bridge}/withdrawal-roots-map?proof=0`,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(t.cvToHex(cvs.withdrawal_root))});return t.cvToString(t.deserializeCV(r.data))==='(some true)';
  },1800000);
  const args=[t.contractPrincipalCV(admin,token),t.uintCV(100),t.standardPrincipalCV(admin),t.uintCV(0),t.uintCV(height),t.noneCV(),t.noneCV(),cvs.withdrawal_root,cvs.withdrawal_leaf_hash,cvs.sibling_hashes];
  const early=await call(L1,admin,bridge,'withdraw-ft-asset',args,true);assert.equal(early.result,'(err 102)');
  // Read before releasing the driver, avoiding a one-block race at the fixture cap.
  const burn=(await get(L1,'/v2/info')).burn_block_height;
  fs.writeFileSync(out+'/release-challenge','1');
  // Let six actual Bitcoin burn blocks pass after registration.
  await wait('burn-block challenge',async()=> (await get(L1,'/v2/info')).burn_block_height>=burn+6);
  await call(L1,admin,bridge,'withdraw-ft-asset',args);
  assert.equal(t.cvToString(await read(L1,token,'get-balance',[t.standardPrincipalCV(admin)])),'(ok u100)');
  assert.equal(t.cvToString(await read(L2,token,'balance',[t.standardPrincipalCV(admin)])),'u900');
  const replay=await call(L1,admin,bridge,'withdraw-ft-asset',args,true);assert.equal(replay.result,'(err 9)');
  fs.writeFileSync(out+'/loop-result.json',JSON.stringify({passed:true,l1Balance:100,l2Balance:900,height,proof,transactions:fs.readFileSync(out+'/transactions.jsonl','utf8').trim().split('\n').map(JSON.parse)},null,2));console.log('REAL LOCAL L1/L2 LOOP PASSED');return;
 }
 throw Error('Unknown action');
}
main().catch(e=>{console.error(e.message);process.exitCode=1});

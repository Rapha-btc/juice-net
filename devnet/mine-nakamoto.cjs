// Public Clarinet development key; never fund on a real network.
const {t,l1,json,sleep,account,call,send}=require('./probe.cjs');
const {signPox4SignatureHash,poxAddressToTuple}=require('@stacks/stacking');
const key='7287ba251d44a4d3fd9276c88ce34c5c52a038955511cccaf77e61068649c17801';
const addr=t.getAddressFromPrivateKey(key,t.TransactionVersion.Testnet);
const poxAddress='mr1iPkD9N3RJZZxXRk7xF9d36gffa6exNC';
async function btc(method,params=[]) {const r=await fetch('http://127.0.0.1:28143',{method:'POST',headers:{Authorization:'Basic ZGV2bmV0OmRldm5ldA==','Content-Type':'application/json'},body:JSON.stringify({jsonrpc:'1.0',id:1,method,params})});const v=await r.json();if(v.error)throw Error(JSON.stringify(v.error));return v.result;}
(async()=>{
 let stacked=false;
 for(;;){
  const height=await btc('getblockcount');
  let info;try{info=await json(l1,'/v2/info')}catch{await sleep(1000);continue}
  if(height>=110&&!stacked){
   const p=await json(l1,'/v2/pox');
   if(p.contract_id.endsWith('.pox-4')){
    const amount=60000000000000n;
    const sig=signPox4SignatureHash({topic:'stack-stx',poxAddress,rewardCycle:p.reward_cycle_id,period:12,network:l1,privateKey:t.createStacksPrivateKey(key),maxAmount:amount,authId:1});
    const tx=await call(l1,key,'ST000000000000000000002AMW42H','pox-4','stack-stx',[t.uintCV(amount),poxAddressToTuple(poxAddress),t.uintCV(height),t.uintCV(12),t.someCV(t.bufferCV(Buffer.from(sig,'hex'))),t.bufferCV(Buffer.from(t.publicKeyToString(t.getPublicKey(t.createStacksPrivateKey(key))),'hex')),t.uintCV(amount),t.uintCV(1)]);
    await send(tx,l1,'register-real-signer');stacked=true;
   }
  }
  if(height>=140&&!BigInt((await account(l1,addr)).locked||'0'))throw Error('No locked signer stake; refusing to enter epoch 3');
  if(info.burn_block_height<height-1){await sleep(1000);continue}
  if(height>=375)throw Error('Local run bound reached; extend PoX lock before continuing');
  await btc('generatetoaddress',[1,'n3GRiDLKWuKLCw1DZmV75W1mE35qmW2tQm']);
  console.log(JSON.stringify({at:new Date().toISOString(),bitcoin:height+1,stacks:info.stacks_tip_height}));
  await sleep(height<148?3000:8000);
 }
})().catch(e=>{console.error(e);process.exitCode=1});

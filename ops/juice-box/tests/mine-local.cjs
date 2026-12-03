// Local Bitcoin/Nakamoto driver. Reads existing public fixture key at runtime;
// no public endpoints, keys in argv, or key logging.
const fs=require('fs'),path=require('path');
const t=require('../../../devnet/node_modules/@stacks/transactions');
const {StacksTestnet}=require('../../../devnet/node_modules/@stacks/network');
const {signPox4SignatureHash,poxAddressToTuple}=require('../../../devnet/node_modules/@stacks/stacking');
const out=path.resolve(process.argv[2]);
const key=fs.readFileSync(out+'/Signer.toml','utf8').match(/stacks_private_key\s*=\s*"([0-9a-f]+)"/)[1];
const address=t.getAddressFromPrivateKey(key,t.TransactionVersion.Testnet);
const network=new StacksTestnet({url:'http://127.0.0.1:38443'});
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function btc(method,params=[]){const r=await fetch('http://127.0.0.1:38143',{method:'POST',headers:{Authorization:'Basic ZGV2bmV0OmRldm5ldA==','Content-Type':'application/json'},body:JSON.stringify({jsonrpc:'1.0',id:1,method,params})});const v=await r.json();if(v.error)throw Error(JSON.stringify(v.error));return v.result;}
async function get(p){return(await fetch(network.coreApiUrl+p)).json();}
let heartbeatNonce=-1;
async function heartbeat(){
 const file=out+'/secrets/heartbeat-key';if(!fs.existsSync(file))return;
 const secret=fs.readFileSync(file,'utf8').trim(),who=t.getAddressFromPrivateKey(secret,t.TransactionVersion.Testnet);
 const account=await get(`/v2/accounts/${who}?proof=0`);if(account.nonce===heartbeatNonce)return;
 const tx=await t.makeSTXTokenTransfer({network,senderKey:secret,recipient:JSON.parse(fs.readFileSync(out+'/addresses.json'))['admin-key'],amount:1n,nonce:account.nonce,fee:1000n,anchorMode:t.AnchorMode.Any});
 const result=await t.broadcastTransaction(tx,network);if(result.error)throw Error(JSON.stringify(result));heartbeatNonce=account.nonce;
}
(async()=>{
 const registered=new Set();let count=0;
 while(!fs.existsSync(out+'/stop-mining')){
  const height=await btc('getblockcount');let info;
  try{info=await get('/v2/info');if(info.stacks_tip_height===undefined)throw Error('wait');}catch{await sleep(1000);continue;}
  let p={contract_id:''};if(height>=110){try{p=await get('/v2/pox')}catch{p={contract_id:''};}}
  if(height>=110 && /\.pox-4$/.test(p.contract_id) && !registered.has(p.contract_id)){
   const account=await get(`/v2/accounts/${address}?proof=0`);
   if(BigInt(account.locked||'0')===0n && BigInt(account.balance)>BigInt(p.min_amount_ustx||0)){
    const amount=BigInt(account.balance)/2n,period=12,authId=1;
    const poxAddress='mr1iPkD9N3RJZZxXRk7xF9d36gffa6exNC';
    const sig=signPox4SignatureHash({topic:'stack-stx',poxAddress,rewardCycle:p.reward_cycle_id,period,network,privateKey:t.createStacksPrivateKey(key),maxAmount:amount,authId});
    const [contractAddress,contractName]=p.contract_id.split('.');
    const tx=await t.makeContractCall({network,senderKey:key,contractAddress,contractName,functionName:'stack-stx',functionArgs:[t.uintCV(amount),poxAddressToTuple(poxAddress),t.uintCV(height),t.uintCV(period),t.someCV(t.bufferCV(Buffer.from(sig,'hex'))),t.bufferCV(Buffer.from(t.publicKeyToString(t.getPublicKey(t.createStacksPrivateKey(key))),'hex')),t.uintCV(amount),t.uintCV(authId)],nonce:account.nonce,fee:10000n,postConditionMode:t.PostConditionMode.Allow,anchorMode:t.AnchorMode.Any});
    const result=await t.broadcastTransaction(tx,network);if(result.error)throw Error(JSON.stringify(result));
    registered.add(p.contract_id);console.log(JSON.stringify({register:p.contract_id,txid:result.txid}));
   }
  }
  if(height>=140 && height<162 && !BigInt((await get(`/v2/accounts/${address}?proof=0`)).locked||'0'))throw Error('No locked signer stake before Nakamoto');
  if(info.burn_block_height<height-1){await sleep(500);continue;}
  if(height>=350)throw Error('Local lock-window bound; stop and renew stake explicitly');
  if(fs.existsSync(out+'/pause-mining')){await sleep(500);continue;}
  if((height>=150 && !fs.existsSync(out+'/sbtc-ready')) || (height>=(fs.existsSync(out+'/second-attach')?173:(fs.existsSync(out+'/l1-attached')?171:169)) && (!fs.existsSync(out+'/release-challenge') || height>=179))){await heartbeat();await sleep(250);continue;}
  await btc('generatetoaddress',[1,'n3GRiDLKWuKLCw1DZmV75W1mE35qmW2tQm']);
  if(++count%5===0)console.log(JSON.stringify({bitcoin:height+1,stacks:info.stacks_tip_height,pox:p.contract_id}));
  await sleep(height<152?3000:5000);
 }
})().catch(e=>{console.error(e.message);process.exitCode=1});

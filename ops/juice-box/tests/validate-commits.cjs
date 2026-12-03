// Decode real local L1 receipts and check exact Nakamoto targets, not just mocks.
const fs=require('fs'),path=require('path'),assert=require('assert/strict');
const t=require('../../../devnet/node_modules/@stacks/transactions');
const {c32address}=require('../../../devnet/node_modules/c32check');
const out=path.resolve(process.argv[2]);
const records=fs.readFileSync(out+'/capture/events.jsonl','utf8').trim().split('\n').map(JSON.parse);
const blocks=new Set(records.filter(r=>r.path==='/new_block').map(r=>r.body.block_height+':'+r.body.index_block_hash));
const bridge=fs.existsSync(out+'/bridge-name')?fs.readFileSync(out+'/bridge-name','utf8').trim():'juice-net-subnet';
const addresses=JSON.parse(fs.readFileSync(out+'/addresses.json'));
const seen=new Set(),heights=new Set(),commits=[];
for(const event of records){for(const receipt of event.body.transactions||[]){
 if(!receipt.raw_tx?.startsWith('0x8080000000') || seen.has(receipt.txid))continue;
 let tx;try{tx=t.deserializeTransaction(receipt.raw_tx)}catch{continue;}
 const p=tx.payload;if(p.functionName?.content!=='commit-block' || p.contractName?.content!==bridge)continue;
 assert.equal(t.addressToString(p.contractAddress),addresses['admin-key']);
 seen.add(receipt.txid);
 assert.equal(receipt.status,'success');assert(t.cvToString(t.deserializeCV(receipt.raw_result)).startsWith('(ok '));
 assert.equal(p.functionArgs.length,5);
 const args=p.functionArgs.map(t.cvToString),target=Number(args[3].slice(1));
 assert(target<event.body.block_height,'Target must be a past STACKS height');
 assert(blocks.has(target+':'+args[2]),'Target must match that block’s index block hash');
 assert(!heights.has(event.body.block_height),'At most one commit per Stacks block');heights.add(event.body.block_height);
 assert.equal(c32address(26,tx.auth.spendingCondition.signer),addresses['l1-miner-key']);
 commits.push({txid:receipt.txid,l1Height:event.body.block_height,l2Height:Number(args[1].slice(1)),targetHeight:target,targetIndexHash:args[2],withdrawalRoot:args[4]});
}}
assert(commits.length>0);
const withdrawal=JSON.parse(fs.readFileSync(out+'/withdrawal.json'));
assert(commits.some(c=>c.l2Height===withdrawal.height && c.withdrawalRoot===t.cvToString(t.deserializeCV(withdrawal.proof.withdrawal_root))),'Withdrawal anchor/root must be committed');
const result={passed:true,count:commits.length,allTargetsPast:true,allIndexHashesMatched:true,exclusiveMiner:true,onePerStacksBlock:true,commits};
fs.writeFileSync(out+'/commit-result.json',JSON.stringify(result,null,2)+'\n');
console.log(JSON.stringify({...result,commits:undefined}));

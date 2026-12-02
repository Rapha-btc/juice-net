const fs=require('node:fs'),path=require('node:path');
const p=require('./probe.cjs'); const {t,l1,l2,out,user,userKey,publisher,bridge,json,wait,call,send,receipt,balance}=p;
(async()=>{
 await wait('Nakamoto epoch 3.3',async()=>{const i=await json(l1,'/v2/info');return i.burn_block_height>=149&&i.tenure_height<i.stacks_tip_height});
 const info=await json(l1,'/v2/info'),before=await balance(l2);
 const txid=await send(await call(l1,userKey,publisher,bridge,'deposit-stx',[t.uintCV(100000000),t.standardPrincipalCV(user)]),l1,'legacy-epoch3-deposit');
 const r=await receipt('l1',txid);let outcome;
 try {await wait('legacy L2 credit',async()=>await balance(l2)===before+100000000n,45000);outcome='deposit credited'}catch(e){outcome=e.message}
 const failed=p.events('l1').filter(e=>e.path==='/new_block'&&e.body.block_height>=info.stacks_tip_height).flatMap(e=>e.body.transactions.filter(tx=>tx.status!=='success').map(tx=>({height:e.body.block_height,txid:tx.txid,status:tx.status,result:t.cvToString(t.deserializeCV(tx.raw_result))})));
 const report={l1:info,deposit:txid,depositHeight:r.record.body.block_height,depositOutcome:outcome,l2:await json(l2,'/v2/info'),failed};fs.writeFileSync(path.join(out,'legacy-epoch3.json'),JSON.stringify(report,null,2));console.log(JSON.stringify(report));
})().catch(e=>{console.error(e);process.exitCode=1});

const fs=require('node:fs'),path=require('node:path');
const {json,l1,wait,out,publisher,publisherKey,bridge,deploy,send,receipt}=require('./probe.cjs');
(async()=>{
 await wait('epoch 3.3',async()=>(await json(l1,'/v2/info')).burn_block_height>=149);
 for(const name of ['sip-traits','subnet-traits-v1',bridge]){
  try {await json(l1,`/v2/contracts/source/${publisher}/${name}?proof=0`);continue}catch(e){if(!e.message.startsWith('404 '))throw e}
  const code=fs.readFileSync(path.join(out,'contracts',`${name}.clar`),'utf8');
  await receipt('l1',await send(await deploy(l1,publisherKey,name,code),l1,'deploy '+name));
 }
})().catch(e=>{console.error(e);process.exitCode=1});

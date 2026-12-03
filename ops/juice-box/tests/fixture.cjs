// Local-only helper. Ephemeral key is read from the test's ignored runtime dir.
const fs=require('node:fs'), crypto=require('node:crypto');
const t=require('../../../devnet/node_modules/@stacks/transactions');
const {StacksMainnet}=require('../../../devnet/node_modules/@stacks/network');
const out=process.env.JUICE_TEST_DIR;
const key=fs.readFileSync(out+'/holder-key','utf8').trim();
const address=t.getAddressFromPrivateKey(key,t.TransactionVersion.Mainnet);
const network=new StacksMainnet({url:'http://127.0.0.1:39453'});network.chainId=0x55005500;
const bridge='SP000000000000000000002Q6VF78.bridge';
const print=(fields,id)=>({txid:'0x'+id.repeat(64).slice(0,64),event_index:0,committed:true,type:'contract_event',contract_event:{contract_identifier:bridge,topic:'print',raw_value:t.cvToHex(t.tupleCV(fields))}});
async function main(){
 if(process.argv[2]==='fixtures') {
  const stx=print({event:t.stringAsciiCV('deposit-stx'),amount:t.uintCV(100000000),sender:t.standardPrincipalCV(address)},'a');
  const l1=t.contractPrincipalCV(address,'fake-l1'),l2=t.contractPrincipalCV(address,'fake-token');
  const register=print({event:t.stringAsciiCV('register-contract'),'asset-type':t.stringAsciiCV('ft'),'l1-contract':l1,'l2-contract':l2},'b');
  const deposit=print({event:t.stringAsciiCV('deposit-ft'),'l1-contract-id':l1,'ft-name':t.stringAsciiCV('fake'),'ft-amount':t.uintCV(1234),sender:t.standardPrincipalCV(address),'subnet-contract-id':l2},'c');
  console.log(JSON.stringify({address,stx,register,deposit}));return;
 }
 const account=await(await fetch(network.coreApiUrl+'/v2/accounts/'+address+'?proof=0')).json();
 const code=`(define-fungible-token fake)
 (define-public (deposit-from-burnchain (amount uint) (recipient principal))
   (begin (asserts! (is-eq tx-sender 'SP000000000000000000002Q6VF78) (err u1)) (ft-mint? fake amount recipient)))
 (define-public (burn-for-withdrawal (amount uint) (owner principal))
   (begin (asserts! (is-eq contract-caller 'SP000000000000000000002Q6VF78.subnet) (err u1)) (ft-burn? fake amount owner)))
 (define-read-only (balance (owner principal)) (ft-get-balance fake owner))
 (define-public (ping) (ok current-contract))`;
 const tx=await t.makeContractDeploy({network,senderKey:key,contractName:'fake-token',codeBody:code,clarityVersion:6,nonce:account.nonce,fee:10000n,anchorMode:t.AnchorMode.OnChainOnly});
 const result=await t.broadcastTransaction(tx,network);if(result.error)throw Error(JSON.stringify(result));console.log(JSON.stringify({txid:result.txid,address}));
}
main().catch(e=>{console.error(e.message);process.exitCode=1});

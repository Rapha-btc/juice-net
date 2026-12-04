// Juice net L2 operator helper, run on the juice box in a throwaway container
// (nothing installed on the host). Signs with /run/secrets/l2-miner-key and
// never prints it.
//
//   docker run --rm --network host -v /opt/juice-net/secrets:/run/secrets:ro \
//     -v /opt/juice-net/l2:/l2:ro -v /opt/juice-net/l2-operator.mjs:/op.mjs:ro \
//     node:20-alpine sh -c "cd /tmp && npm i -s @stacks/transactions@7.6.0 @stacks/network@7 >/dev/null && cp /op.mjs . && node op.mjs <cmd> ..."
//
// Commands:
//   address                         print the operator's SP address (same on L1 and Juice net)
//   balance                         its L1 STX (our node) and Juice net STX (sequencer RPC)
//   deposit-l1 <ustx>               L1: juice-net-bridge-v2 deposit-stx(<ustx>, operator) -> funds the operator on Juice net
//   deploy <file.clar> <name> [fee] Juice net: deploy a contract as <operator>.<name> (chain id 0x55005500)
import fs from 'node:fs';
import {
  getAddressFromPrivateKey, makeContractCall, makeContractDeploy, broadcastTransaction,
  uintCV, principalCV, PostConditionMode, Pc,
} from '@stacks/transactions';

const L1 = process.env.L1_RPC ?? 'http://127.0.0.1:20443';
const L2 = process.env.L2_RPC ?? 'http://127.0.0.1:30443';
const BRIDGE = process.env.JUICE_BRIDGE ?? 'SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-bridge-v2';
const KEY = fs.readFileSync(process.env.KEY_FILE ?? '/run/secrets/l2-miner-key', 'utf8').trim();
const ADDR = getAddressFromPrivateKey(KEY, 'mainnet');
// Juice net: mainnet-format addresses and tx version, its own chain id.
const L2_NET = { chainId: 0x55005500, transactionVersion: 0x00, peerNetworkId: 0x17000000, magicBytes: 'X2', bootAddress: 'SP000000000000000000002Q6VF78', addressVersion: { singleSig: 22, multiSig: 20 }, client: { baseUrl: L2 } };
const L1_NET = { chainId: 1, transactionVersion: 0x00, peerNetworkId: 0x17000000, magicBytes: 'X2', bootAddress: 'SP000000000000000000002Q6VF78', addressVersion: { singleSig: 22, multiSig: 20 }, client: { baseUrl: L1 } };

async function account(base) {
  const r = await fetch(`${base}/v2/accounts/${ADDR}?proof=0`);
  if (!r.ok) throw new Error(`${base} accounts ${r.status}`);
  const j = await r.json();
  return { balance: BigInt(j.balance), nonce: BigInt(j.nonce) };
}

const [cmd, ...args] = process.argv.slice(2);
if (cmd === 'address') {
  console.log(ADDR);
} else if (cmd === 'balance') {
  const [a, b] = await Promise.all([account(L1).catch(() => null), account(L2).catch(() => null)]);
  console.log(JSON.stringify({ address: ADDR, l1_ustx: a?.balance.toString() ?? null, juice_net_ustx: b?.balance.toString() ?? null }));
} else if (cmd === 'deposit-l1') {
  const amount = BigInt(args[0] ?? 0);
  if (amount <= 0n) throw new Error('deposit-l1 <ustx>');
  const [c, n] = BRIDGE.split('.');
  const { nonce } = await account(L1);
  const tx = await makeContractCall({
    contractAddress: c, contractName: n, functionName: 'deposit-stx',
    functionArgs: [uintCV(amount), principalCV(ADDR)],
    senderKey: KEY, network: L1_NET, nonce, fee: 10_000n,
    postConditionMode: PostConditionMode.Deny,
    postConditions: [Pc.principal(ADDR).willSendEq(amount).ustx()],
  });
  const r = await broadcastTransaction({ transaction: tx, network: L1_NET });
  console.log(JSON.stringify({ l1_txid: r.txid ?? null, error: r.error ?? null, reason: r.reason ?? null }));
} else if (cmd === 'deploy') {
  // The operator key is the L2 miner: every block opens with its coinbase and
  // the next block is already staged, so the account nonce N and N+1 both go
  // to coinbases. Sign at N+2 (MINER_NONCE_OFFSET), then wait; if a slot slipped
  // in between and the nonce got taken, re-sign at the new N+2 (max 5 tries).
  const [file, name, fee] = args;
  if (!file || !name) throw new Error('deploy <file.clar> <name> [fee]');
  const offset = BigInt(process.env.MINER_NONCE_OFFSET ?? 2);
  const deployed = async () => (await fetch(`${L2}/v2/contracts/interface/${ADDR}/${name}`)).ok;
  if (await deployed()) { console.log(JSON.stringify({ contract: `${ADDR}.${name}`, already: true })); process.exit(0); }
  for (let attempt = 1; attempt <= 5; attempt++) {
    const n = (await account(L2)).nonce + offset;
    const tx = await makeContractDeploy({
      contractName: name, codeBody: fs.readFileSync(file, 'utf8'),
      clarityVersion: 2, senderKey: KEY, network: L2_NET, nonce: n, fee: BigInt(fee ?? 10_000),
      postConditionMode: PostConditionMode.Deny,
    });
    const r = await broadcastTransaction({ transaction: tx, network: L2_NET });
    console.log(JSON.stringify({ attempt, nonce: n.toString(), l2_txid: r.txid ?? null, error: r.error ?? null, reason: r.reason ?? null }));
    // landed, or its nonce passed (taken by a coinbase): then retry
    for (let i = 0; i < 60; i++) {
      await new Promise((res) => setTimeout(res, 1000));
      if (await deployed()) { console.log(JSON.stringify({ contract: `${ADDR}.${name}`, deployed: true, attempt })); process.exit(0); }
      if ((await account(L2)).nonce > n) break;
    }
  }
  console.log(JSON.stringify({ contract: `${ADDR}.${name}`, deployed: false }));
  process.exit(1);
} else {
  console.error('commands: address | balance | deposit-l1 <ustx> | deploy <file.clar> <name> [fee]');
  process.exit(2);
}

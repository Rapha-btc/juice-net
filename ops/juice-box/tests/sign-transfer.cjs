// Test-only helper: a throwaway key's testnet address, or a signed STX
// transfer for Juice net (chain id 0x55005500). Needs @stacks/transactions
// (juice-net-contracts/node_modules). Never use with a real key.
//   node sign-transfer.cjs address <key>
//   node sign-transfer.cjs transfer <key> <to> <amount> <nonce>
const paths = { paths: [__dirname + '/../../../juice-net-contracts'] };
const t = require(require.resolve('@stacks/transactions', paths));
const { STACKS_TESTNET } = require(require.resolve('@stacks/network', paths));
const [cmd, key, to, amount, nonce] = process.argv.slice(2);
(async () => {
  if (cmd === 'address') return console.log(t.getAddressFromPrivateKey(key, 'testnet'));
  const tx = await t.makeSTXTokenTransfer({
    recipient: to, amount: BigInt(amount), senderKey: key, nonce: BigInt(nonce), fee: 1000n,
    network: { ...STACKS_TESTNET, chainId: 0x55005500 },
  });
  console.log(tx.serialize());
})();

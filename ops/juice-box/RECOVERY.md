# Recovery for the isolated bridge run

All commands below operate on the operator's local files/containers. This guide
has no public-network RPC defaults. Record the reviewed bridge source hash,
Stacks-core tag, sequencer commit and trusted initial L1 checkpoint alongside the run. Keep signing keys separate from
chain backups. Use only operator-approved dust/small amounts; the unchanged bridge does not
enforce a fake-only restriction. Direct transfers are not bridge deposits.

## Routine restart / lost HTTP acknowledgement

1. Keep the L1 node and its durable observer queue running. The proxy lives in its
   host network namespace, bound to the Docker gateway with the L1 source IP allowed.
2. Restart the sequencer with the **same full data directory**, mounted keys,
   bridge source pin and confirmation policy. Never start
   two instances from cloned copies with the same L1 signer.
3. Run `python3 ops/juice-box/recovery.py status DATA_DIR`. Confirm the durable L1
   tip/released cursor advances, pending deposits drain, and L2 RPC height grows.
4. A pending outbox is expected after a crash: its exact signed bytes are retried.
   A matching finalized bridge print clears it. A timeout or HTTP 200 alone is
   not a reason to delete it or increment the nonce.

## Consistent backup and restoration

Stop the sequencer container first (leave L1 and its queue running), then:

```sh
python3 ops/juice-box/recovery.py backup DATA_DIR NEW_BACKUP_DIR
python3 ops/juice-box/recovery.py restore NEW_BACKUP_DIR NEW_DATA_DIR
```

The backup takes the same exclusive flock as the node and copies the **entire**
chainstate/indexer/journal, including WAL files, with a SHA-256 manifest. It refuses
a live node, symlinks and an existing destination. Restore verifies every file
and refuses to overwrite existing state. Switch Compose's data directory only
after verification. Retain the original directory until recovery is validated.
The source/restore must never run simultaneously or share an L1 nonce writer.

## Gaps, stale RPC or observer delivery failure

401: check the token mount on both services without printing its contents.
409: inspect the last persisted L1 height/hash and replay the missing canonical
parent sequence from the L1 dispatcher's durable queue or a verified event archive.
Do not skip the parent, lower confirmations or change the initial checkpoint.
The observer token is not an inbound stacks-node RPC password. A restarted
historical `/new_block` is idempotent; authentication still applies to replays.
If the RPC's Stacks tip is not above the selected target, the committer waits;
repair node synchronization instead of substituting a burn height or another hash.

## Aborted, rejected or stuck commit transaction

Stop the sequencer's broadcasting before any manual transaction operation. Record
`status` (outbox txid, nonce, fee, L2 hash/root), and preserve a full backup.
Determine from the configured L1 node and verified observer receipts whether the
exact txid is pending, aborted, confirmed or replaced. Use the L1 account's executed
nonce, not a guessed mempool count. Keep the exclusive signer offline elsewhere.

- Pending: rebroadcasting identical bytes is safe. A fee replacement must preserve
  origin, nonce, all five contract arguments and post conditions; it requires an
  explicit reviewed recovery operation, not a new nonce chosen by this script.
- Contract err 11/12: re-check the saved target against canonical Stacks history;
  never rewrite the hash to fit a different height. Err 1: check for another
  writer/commit in that L1 block. Err 2: repair the configured miner authority.
- Confirmed abort consumes the nonce but does not commit the root. A separately
  reviewed repair must archive the original outbox/receipt and re-sign the same
  canonical L2 root at the correct next nonce/target. The shipped tool deliberately
  does **not** clear or mutate outboxes: automatic RBF/abort repair is not implemented.
- Revoked roots remain permanently dead after `47c2f9cf7`; replaying one must not
  restore its withdrawal eligibility. Halt and investigate the underlying L2 state.

## Deep L1 reorg or suspected bad L2 state

Pause the bridge via the guardian using a separately authorized operator process;
stop the sequencer and preserve all databases plus the native observer archive.
A `halted` journal is a safety stop, not a corrupt cache. The confirmation boundary
may already include deposits spent on L2 or withdrawals paid on L1. Do not erase
`halted`, rewind only one database, or restore an older snapshot and resume signing.
Reconcile the last good L1/L2 roots, every affected deposit, all paid withdrawals
and the exclusive signer's executed nonces. Revoke bad roots where appropriate.
Recovery of such a chain requires an explicitly approved reconciliation/migration
or a fresh fake-run chain; no automatic deep-reorg ledger rollback is implemented.

## Resource and isolation checks

Inspect container limits: memory 8589934592 bytes, memory+swap the same, NanoCpus
2000000000. Monitor free disk, L1 lag, unassigned deposits and unsettled root count.
The default 200-root throttle is intentional, not a dead miner. Journals/anchor
bodies are not automatically pruned. The gateway proxy must allow only the configured L1 source IP (403 otherwise);
update the allowlist if that container IP changes. Direct access to the loopback
sequencer observer still requires its token. Restrict host INPUT to the L1 source
as an additional boundary. Docker/root access is an operator trust boundary.

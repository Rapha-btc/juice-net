# juice-net-subnet: stxer mainnet-fork simulation

Nothing was broadcast. Harness: `simulations/simul-juice-net-subnet.mjs` (run with `cd simulations && npm i && node simul-juice-net-subnet.mjs`). Results: `simulations/fixtures/simul-juice-net-subnet-result.json`.

**Result: 124 / 124 pass.** https://stxer.xyz/simulations/mainnet/893a829092bc01947e6060598c793455

## Deploy bytes (exact ship form)
Method (same as juice-trading-v3): strip whole-line and trailing `;;` comments, run `clarinet format --stdin`, drop blank lines, end with `"\n\n"`. Deployer in the sim: `SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22`.

| Contract | Bytes | sha256 | sha512/256 (`contract-hash?`) |
|---|---|---|---|
| subnet-traits | 147 | `e19ae311…1d19` | `0fa1b103…19b0c` |
| juice-net-test-token | 1196 | `6ad0c678…e80a` | `09156899…ee4977` |
| juice-net-subnet | 25897 | `e1cf640a9b9f96a8a05db246d7647e439e6ae6975250db3f84ba73d6fcec9b81` | `e2c54ea44e71a6e2b575d4983914620da6756425ab61cd76bbe0c283e9f52908` |

- **Unversioned deploys:** all three were deployed **unversioned**, the form Stacks 4.1 requires (mainnet switches at burn 979500). The fork's current epoch accepted them. stxer can't cross the 4.1 boundary, so they couldn't be run under Clarity 7 here; Clarity 7 is backward compatible.
- **Byte check:** the on-chain `contract-hash?` equals the sha512/256 of the deploy bytes.

## Groups
| Group | Pass |
|---|---|
| D deploy (exact ship bytes) | 5/5 |
| A admin setup (miner, guardian, challenge bounds, caps, test token registered, mint deployer-only) | 15/15 |
| P deposits (120 STX from a real mainnet holder, 40 JNTEST, wrong-sender, unregistered token) | 6/6 |
| C commit-block (Nakamoto chain-tip / height) | 11/11 |
| W withdrawals (challenge window 6, wrong leaf, uncommitted root, replay, 2-leaf proof both sides, STX and FT caps) | 32/32 |
| X pause, unpause (12-block delay, re-pause cancels), revoke while paused, revoked root re-committed stays dead | 30/30 |
| M two-step admin | 9/9 |
| N no admin path to the escrow | 16/16 |

## commit-block under Nakamoto (what the node must send)
- `target-chain-height` must be a past Stacks block, i.e. less than the current `stacks-block-height`. `target-chain-tip` must be that block's `id-header-hash`, which under Nakamoto is the index block hash (StacksBlockId).
- The current block has no id yet, so it fails with 12. A future height also fails with 12, and a wrong hash fails with 11.
- Any past block passes, including an older one (height − 5 was tested).
- **One commit per L1 Stacks block:** `block-commits` is keyed by `stacks-block-height`, so a second commit in the same block fails with 1. On Nakamoto (blocks every few seconds) this caps commits at one per Stacks block.
- Only the miner, calling directly, can commit; otherwise error 2.

## Fixes made from the simulation
1. **A revoked root could come back.** `revoke-withdrawal-root` deleted the root, but if the miner re-committed it, `map-set` re-enabled it. Its recorded burn height (first commit wins) was long past, so it paid out at once, with no challenge window. Run 2 (`48087c92…`) showed exactly this, on the pre-fix bytes.
   **Fix:** a new `revoked-roots` map, set on revoke and checked in `check-withdrawal-hashes` (error 8), plus an `is-root-revoked` read-only. Commits still never fail, so the node can't stall. Covered by X20–X22 here and in the vitest revoke test.

## Findings (not changed, for review)
- **The admin's remaining power to steal:** `update-miner` takes effect immediately, so the admin can make itself the miner and commit a root that pays itself. Only the challenge window (at least 3 Bitcoin blocks) and an independent guardian pausing in time stop it (N10–N14). For mainnet: make the admin a multisig, make the guardians parties other than the admin, and consider a delay on `update-miner` like the unpause delay.
- **Withdrawals can be submitted by anyone:** it always pays the leaf's recipient (W7–W8).

## Not covered
- NFT deposit and withdraw.
- `mint-from-subnet` withdrawals (the test token has no mint trait).
- The real Hiro node driving the contract.

Note: the line ranges in README.md's review chunks shift by about 10 lines after line 110 because of fix 1.

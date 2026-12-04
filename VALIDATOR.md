# Juice net validator: design brief (for an independent operator)

Juice net is a fast L2 tethered to Stacks mainnet. Stage 1, today, is one sequencer run by Juice. Stage 2 adds an **independent validator**: a node run by someone else that re-executes every Juice net block, checks what the sequencer posts to the L1 bridge, and **pauses the bridge** if a posted withdrawal root is wrong, before the challenge window lets it pay out.

This brief has everything public needed to build and run it. It contains no keys and no private endpoints.

## What's live (public)

> **Dry run → new bridge.** The bridge below (`juice-net-subnet`) was a dry run. It's being replaced by **`SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-bridge-v2`** (same deployer, chavita.btc; not deployed yet, branch `feat/batch-settlement`). The v2 changes:
> - **Batched settlement:** one `commit-batch` covers a range of L2 blocks. It's posted only when the range has withdrawals, plus a heartbeat every 6 h, so L2 speed never depends on L1 posting.
> - **Proofs:** withdrawals prove against the batch root.
> - **Temporary sweep:** an admin emergency sweep, fenced: only while paused, 144 burn blocks after it's proposed, cancellable, and it self-expires after about 60 days or on `renounce-sweep`.
>
> This section will be updated with the deploy height, source hash and proof format once v2 is live. The validator design below stays the same: follow L1 + L2, compare roots, pause on mismatch.

| | |
|---|---|
| L1 bridge | `SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-subnet` (Stacks mainnet, deployed at block 9645105, Clarity 6) |
| Bridge source | `juice-net-contracts/contracts/juice-net-subnet.clar` on branch `feat/subnet-bridge` (sha256 of the deployed bytes `e1cf640a9b9f96a8a05db246d7647e439e6ae6975250db3f84ba73d6fcec9b81`). It's Hiro's `subnet.clar` with the node-facing ABI unchanged, plus a guardian pause, a challenge window, caps and two-step admin. |
| Bridge miner (sequencer L1 key) | `SP14DAV3ECWXAK5HXXY1XMF315EJTQE58CPQGAY12` |
| Challenge window | 6 Bitcoin blocks: a withdrawal root can pay out no earlier than 6 burn blocks after it was first committed |
| Withdrawal cap | 10 STX per 144 burn blocks across all users (admin-set) |
| L2 chain id | `0x55005500`. SP-format addresses, mainnet transaction version. |
| L2 block cadence | one block every 500 ms. The node runs on its own clock (`[burnchain] chain = "mockstack"`, `JUICE_LOCAL_SEQUENCER=1`); L1 deposits arrive through the event observer. |
| Node code | this repo, branch `feat/clarity6-vm`. The sequencer is in `testnet/stacks-node/src/local_sequencer*`, L1 ingestion in `run_loop/l1_observer.rs`, the L1 committer in `local_sequencer/committer.rs`. |
| Ops profile | `ops/juice-box/` (README, compose, observer proxy, RPC gateway) |

## How the bridge is driven
- The sequencer calls `commit-block(block, subnet-block-height, target-chain-tip, target-chain-height, withdrawal-root)`, and the bridge prints `{event: "block-commit", block-commit, subnet-block-height, withdrawal-root, …}`.
- `target-chain-height` must be a **past** Stacks height and `target-chain-tip` its Nakamoto `id-header-hash`. Only one commit per Stacks block, and only from the miner.
- Users withdraw on L1 with `withdraw-stx` / `withdraw-ft-asset` / `withdraw-nft-asset`, passing a Merkle proof against a committed withdrawal root. Paid out only after the challenge window, under the daily cap, and never while paused.
- A guardian calls `pause()`. Only the admin can unpause, 12 burn blocks after `propose-unpause`. While paused the admin can `revoke-withdrawal-root(root)`, and a revoked root stays dead even if re-committed.

## What the validator does
1. **Follows L1.** It runs its own Stacks mainnet node (or uses a trusted one) and reads the bridge's `print` events: deposits and `block-commit`s.
2. **Follows L2.** It runs this repo's node as a **follower** (`miner = false`). It downloads every Juice net block from the sequencer's P2P and re-executes it with the same Clarity 6 VM and chain id `0x55005500`. Hiro's node already supports followers; see the upstream docs and `DEPLOYING.md`.
3. **Compares.** For each `block-commit` on L1, it recomputes that L2 block's withdrawal root from its own executed state. It checks the committed `block-commit` hash and `withdrawal-root` match its own; that the L2 height is canonical; and that deposits credited on L2 match L1 deposit events (confirmed by 12 Stacks blocks).
4. **Pauses on mismatch.** It sends `juice-net-subnet.pause()` from its guardian key well inside the 6-burn-block window, then alerts. Alert, but don't pause, on its own outages: if it's behind, it must not pause just because it can't see a block.

## What's missing today (where help is welcome)
- **[Juice] Public block feed.** The sequencer's P2P (`30444`) and RPC are bound to localhost on our box. We'll publish a follower endpoint (P2P and/or a read-only block API) for validators. **Until then a follower can't sync.** The planned public RPC gateway (`https://juicenet.juiceofbtc.com`) only exposes wallet paths, not block sync.
- **[Validator] Follower check under the Juice changes.** Confirm Hiro's follower mode still works with the 500 ms local-sequencer clock and the virtual-slot anchors (`local_sequencer.rs`). Followers must not need `JUICE_LOCAL_SEQUENCER`.
- **[Validator] The watcher.** Read `block-commit` prints from L1, compare them with the follower's computed roots, and send `pause()`. Ideally a small separate process with its own guardian key, never in the same place as the sequencer.
- **[Juice] Guardian onboarding.** Send us your guardian **address** only, and the admin adds it with `set-guardian(<address>, true)`.

## Rules
- Never share keys. The validator keeps its own guardian key; we only need its public address.
- Dust-only phase: the bridge holds tiny amounts while this is being built. Deposits and withdrawals are capped as above.
- Questions and findings: open an issue or PR on this repo.

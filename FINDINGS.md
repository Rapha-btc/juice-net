# Juice net — v0.8.1 revival check

Scope: local prototype only; no mainnet/testnet deployment, no push, no new bridge safety mechanism implemented.

## Build provenance and status

- Upstream: `hirosystems/stacks-subnets`, release `v0.8.1`, commit `212b9af366a607836f1c0d54ec77bb325aecb01f` (2023-07-17).
- Local branch: `feat/juice-net-build-check`; upstream origin retained; this is a local fork, not a published GitHub fork.
- Root and node Cargo package versions still say `0.4.0`; release tag is `v0.8.1`.
- `clarity` and `stacks-common`: Stacks `2.4.0.0.0`, locked to `ff25ba6129d39710c6ff50fb3452b0cbac994f8a`.
- `soar-db` separately pins those dependencies to `580e811223a389d38071dcb9fde79ab55cd6f685`; upgrading only the root manifest would leave a second old VM dependency.
- `cargo build --release`: PASS on Rust 1.88.0, unchanged Rust sources, 3m55s; builds root utilities, not the subnet-node workspace member.
- `cargo build --release --workspace`: PASS on Rust 1.88.0, 5m54s including waiting for the first build lock.
- `cargo +1.94.1 build --release --workspace --target-dir target/rust-1.94`: PASS, 5m42s; no compile errors and no Rust-source/dependency fixes needed.
- Compiler diagnostics: deprecated `.cargo/config` filename, unused code/imports, unexpected cfgs, future-incompatible `rstest 0.11.0`, `buf_redux 0.8.4` and `multipart 0.18.0`; warnings are not build failures.
- Current stable reported by the official Rust distribution manifest on 2026-12-02: **1.100.1**, released 2026-11-27. `cargo +1.100.1 build --release --workspace --target-dir target/rust-current`: **PASS in 3m22s**, no compile errors, source patches or dependency updates required. The local runtime tests used the Rust 1.88 build of the same source.
- Raw diagnostics live in ignored `artifacts/build-*.log`; all runtime state is ignored too.

## Local devnet and full loop

PASS: local L1, subnet node and its miner produced blocks; all five probe transactions succeeded.

- Deposited **100 STX** into L1 escrow; the subnet account increased by exactly 100 STX.
- Deployed `juice-probe` on L2 and called `increment`; read-only verification returned `u1`.
- Requested **25 STX** withdrawal on L2 at height 13; fetched the Merkle proof, waited for its root on L1, and redeemed it successfully.
- User L1 balance moved from **100,000,000 STX** to **99,999,924.98 STX**: net 75 STX deposited plus 0.02 STX in user L1 fees.
- User L2 balance ended at **74.97 STX**: 100 deposited minus 25 withdrawn minus 0.03 STX in three L2 transaction fees.
- Bridge L1 escrow ended at **75 STX**; proof and exact raw balances are in [loop evidence](devnet/results/loop.json).
- Local transaction IDs (not public-explorer transactions):

| Action | Txid |
|---|---|
| deposit | `0x406cf29d5f1b3f3c7b9cca5b3e0f5e11f3ec08362c6c8a5280695681c2a1bd38` |
| deploy | `0xa08de431ff4a4969a6d2a32497e5ccd88059ccf7aad124c70b40cd982458c9f6` |
| increment | `0x2f05636912baa1974439f8861f137c9791cd9addaf1f2df447ab0074b172f6d0` |
| withdrawL2 | `0x168be45a554507d932538d4606cf3edfc21d31d683e1b8a4ff44b32ecc3ca8fb` |
| withdrawL1 | `0x59f8fc7a86f358ed3ff92747df10c5483d6f86952f085fa626c8fa4a959d8ee4` |


- L1: upstream Stacks 2.4 Docker image, Bitcoin mocknet, real Stacks VM/transactions; this is not a Nakamoto/signers devnet or a Bitcoin-regtest network.
- Docker image digest: `sha256:2ffc4c47013748c8acde50b45176843aa8218267589622565b219e50ad0cf972`.
- L1 RPC: `127.0.0.1:28443`; subnet RPC: `127.0.0.1:29443`; event delivery is sent to `127.0.0.1:29303`; capture listeners bind loopback at `29445`/`29446`. Upstream hardcodes the subnet event receiver to `0.0.0.0`, with no authentication; bind/isolate it before any shared-host or public deployment.
- One subnet node also acts as the single miner; federation quorum, multiple peers and fault tolerance are not tested by this topology.
- L1 chain ID `0x80000000`; subnet chain ID `0x55005500`; the probe asserts these and only uses hardcoded loopback RPC URLs.
- Keys are the public disposable fixtures already present in upstream `LOCAL_TESTING.md`; they are not wallet secrets.
- Bridge template version: `3.0.1`; traits rendered to locally deployed contracts without editing bridge function bodies.
- The upstream guide is stale: its direct `subnet.clar` path no longer exists, its optional-miner initialization no longer matches the template, its L2 native withdrawal example was replaced by the boot-contract call, and L1 withdrawal now needs `withdrawal-id` and `height`.

## Block-time experiment

Measured on this host with one miner and a 10,000ms L1 mocknet tenure setting; [baseline evidence](devnet/results/baseline.json), [500ms evidence](devnet/results/500ms.json), and [80-transaction verification](devnet/results/fast-traffic.json).

| Measurement | Baseline | Subnet timers set to 500ms |
|---|---:|---:|
| Observation window | 206.18s | 76.89s |
| L1 block interval, mean | 10.199s (20 intervals) | 10.159s (6 intervals) |
| L2 anchored block interval, mean | 10.107s (19 intervals) | 10.085s (6 intervals) |
| Observed L2 microblocks | 10 | 28 |
| Consecutive same-stream microblock interval, median | No eligible interval | **520.19ms** (25 intervals) |
| Same-stream microblock mean / p95 | Not available | 554.60ms / 871.29ms |

Baseline used `microblock_frequency=15000`, `wait_time_for_microblocks=1000`, `wait_before_first_anchored_block=2000` from the upstream defaults/sample config; all three were then set to `500` and the subnet restarted on the same chain state; L1 configuration stayed unchanged.

**What broke or failed to reach the target:**

- 500ms **anchored** blocks did not materialize: accepted anchors remained coupled to L1 commits and the bridge's one-commit-per-L1-height rule; a microblock timer is not independent consensus or L1 settlement.
- 500ms was not a strict microblock deadline: median 520ms, p95 871ms, maximum 917ms; no claim of 500ms finality follows from this local sample.
- A single-account baseline burst hit `TooMuchChaining` after 47 accepted calls, with requested nonce 50 above allowed 49; all 47 accepted transactions later drained. This occurred before the 500ms change.
- The 500ms burst also reached the pending-nonce limit; the harness retried the same transaction with backpressure (eight retries), then **all 80 distinct calls anchored successfully**, with final account nonce 130. The node's `MAXIMUM_MEMPOOL_TX_CHAINING` is 25 (`src/core/mempool.rs:93`); do not interpret it as a universal 25-TPS ceiling.
- No crash or lost accepted transaction was observed during the measured 500ms phase. This does not test federation consensus, faults, network delay, saturation, long-run storage growth or withdrawal latency under sustained load.

The bridge round trip was verified before the timing change; the 500ms phase verified counter calls and anchoring, not a second withdrawal cycle.


`devnet/measure.py` measures wall-clock event arrival, deduplicates blocks and compares consecutive heights/sequences; same-stream microblock intervals exclude tenure transitions. This is a local timing sample, not a distributed latency or throughput guarantee.

## L1 contract: what is trusted and who signs

Source: `core-contracts/contracts/templates/subnet.clar.mustache` and `multi-miner.clar.mustache`.

- **Admin:** deployer initially; `update-admin`, `update-miner`, asset registration use `tx-sender` authorization; the admin can replace the miner immediately.
- **Commit:** the configured miner signs an L1 `commit-block` transaction, binding the subnet block hash/height, target L1 tip/height and withdrawal root; both `tx-sender` and `contract-caller` must equal the miner.
- **Commit checks:** one commit per L1 `block-height`; the supplied target hash must match `get-block-info? id-header-hash` at its supplied past height; no L1 execution proof validates the subnet block or withdrawal root, and the bridge does not enforce monotonic subnet heights or parent-checkpoint linkage.
- **Stored state:** `block-commits` maps L1 height to block hash; `withdrawal-roots-map` stores roots permanently as booleans; roots do not carry status, parent linkage, acceptance time or revocation metadata. `check-withdrawal-hashes` only tests map presence, so setting an existing root to `false` would **not revoke it**.
- **Federation option:** point `miner` at `multi-miner`; it recovers secp256k1 signers from SIP-018 signatures, checks uniqueness/membership, includes the submitting transaction sender, then calls the bridge as its own contract principal.
- **Sample quorum:** two distinct configured members, not a dynamically calculated majority; the sample supports up to ten members and hardcodes `signers-required = u2`.
- **Initialization hazard:** sample `set-miners` is public first-call-wins; upstream explicitly labels it unsafe for production; configure miners atomically at deployment.
- **Domain binding:** the sample SIP-018 domain has a constant chain ID of 1; the signed data additionally binds the multi-miner contract principal; choose and test network-specific domains for any revival.
- **STX deposit:** the user signs L1 `deposit-stx`, moving STX into escrow and printing the amount/sender; the subnet consumes committed L1 events and credits the L2 account; no separate user L2 signature is needed for crediting.
- **FT/NFT deposit:** admin first allowlists an L1↔L2 contract mapping; the deposit transfers the asset into bridge custody and emits an event; L2 token support/minting is part of the subnet implementation.
- **Withdrawal request:** the user signs an L2 call to the subnet boot contract; the node incorporates the withdrawal into a SHA-512/256 Merkle tree; the miner commits its root to L1.
- **L1 redemption:** anyone can submit the leaf data/proof, but payment goes to the leaf's bound recipient; no recipient signature or miner signature is checked at redemption beyond the previously accepted root.
- **Proof binding:** leaf binds asset/type, amount or NFT ID, recipient, withdrawal ID and L2 height; the contract recomputes it, folds at most 50 siblings, and requires an accepted root.
- **Replay guard:** processed leaves are keyed by `(leaf-hash, root-hash)`; duplicate redemption from the same root is rejected; this is not a global withdrawal-ID registry across different roots.
- **FT/NFT mint path:** supported assets may mint on L1 if they originated on L2; caps and pause checks must cover this path as well as release from escrow.
- **Trust consequence:** accepted roots are miner/federation attestations, not validity proofs; compromised authorized miners can attest fabricated withdrawals; there is no challenge window or fraud-proof verifier in this bridge.

## Pre-Nakamoto assumptions and Clarity 6

- `commit-block`, template line 202: `block-height` controls the one-commit-per-height map.
- Under Nakamoto, Clarity 1/2 `block-height` means tenure height; retaining the old contract therefore does not automatically permit one commit per fast Stacks block.
- `can-commit-block?`, line 151: legacy `get-block-info? id-header-hash` must be migrated together with height selection; use `get-stacks-block-info?` and `stacks-block-height` for actual Stacks blocks, not mixed tenure/block coordinates.
- The L1 bridge and multi-miner templates contain no direct `burn-block-height` reference; do not mechanically replace a Bitcoin clock where none exists.
- Node `src/burnchains/events.rs` maps L1 `block_height`, `index_block_hash`, `parent_index_block_hash` and `burn_block_time` into its subnet burnchain abstraction; validate this against Nakamoto event ordering, reorgs and multiple Stacks blocks per Bitcoin block.
- `src/core/mod.rs:53–56` defines `SUBNETS_STACKS_EPOCH=Epoch21` and `SUBNETS_CLARITY_VERSION=Clarity2`, alongside an epoch schedule through 2.4; its VM, boot contracts, cost model, transaction codec and MARF/database integration need a coordinated upgrade for Clarity 6.
- L2 boot `subnet.clar` uses legacy `block-height` to encode withdrawal height; preserve the exact coordinate used by proof endpoints and leaf hashing when changing the VM.
- The local Clarity 6 / epoch 4.0 compile probe rejects the untouched rendered bridge at `as-contract`; isolated keyword probes also reject `block-height` and `get-block-info?`; use `current-contract` for its identity and `as-contract?` with explicit asset allowances for custody operations; migration must also update wrappers and error propagation.
- Legacy microblocks and anchored-block mining are part of this L2 implementation; Nakamoto L1 no longer makes those the appropriate L1 confirmation model; decouple L2 production, L1 event ingestion and checkpoint settlement deliberately.

References: [Clarity keywords](https://docs.stacks.co/reference/clarity/keywords), [Clarity functions](https://docs.stacks.co/reference/clarity/functions), [Nakamoto SIP-021](https://github.com/stacksgov/sips/blob/main/sips/sip-021/sip-021-nakamoto.md); local source remains the basis for contract-specific findings.

## Where the proposed controls belong

These are design recommendations, not features implemented or audited in this check.

| Control | Insertion point and required state | Limits |
|---|---|---|
| Indexer-key pause | Guardian role and `paused` state; authenticated `pause`; guards before commits, deposits and all three withdrawal paths, including mint fallbacks. Also stop the local sequencer immediately when alerted. | An on-chain pause only takes effect when included; it cannot preempt a withdrawal already executed or guaranteed to execute earlier in the same block. Keep the guardian unable to unpause or move funds. |
| Multisig + cooldown unpause | Governance-authorized proposal, activation time, action nonce and explicit execute call; guardian may cancel/re-pause; gate admin/miner/guardian changes under the same governance policy. | Do not leave the existing immediate single-key `update-admin`/`update-miner` path able to bypass the intended controls. Use an on-chain clock with specified units. |
| Per-asset and daily withdrawal caps | Common admission check before transfer/mint, then atomic accounting with `finish-withdraw`; key by STX or token contract, normalize base units, and define NFT count/per-ID policy. | Define UTC-day buckets versus a true rolling 24h window; day buckets permit a boundary burst. Use `stacks-block-time` with chain-time assumptions, not a guessed number of fast blocks per day. |
| Last-good-commit rollback | Add a monotonic checkpoint ID, parent ID, root→checkpoint/status map, pending/finalized checkpoint state, and last-good pointer; stop new acceptance, quarantine descendants, restore node snapshots and reconcile deposits/withdrawals before resuming. | The existing boolean-root set cannot express revocation. A cutoff/generation guard is preferable to iterating an unbounded map. Already-settled L1 transfers cannot be rolled back. A withdrawal delay is needed if bad roots must be revoked before payout. |

Retain spent-withdrawal records across rollback; replacing roots or resetting proof history must not enable a second payout. A last-good pointer alone does not restore balances or validate a checkpoint. Test stale/revoked roots, replay across roots/generations, compromised miner/admin, reorgs, cap boundaries and races around pause/unpause.

## Runtime/harness issues encountered

- The Python capture server initially replied HTTP/1.0; the old Stacks sender rejected that and retried synchronously. The harness now replies HTTP/1.1 with a content length. This was a harness issue, not a Rust compilation failure.
- Starting a replacement subnet process before the previous one released its ports caused an address-in-use panic; subsequent restarts waited for shutdown. This occurred before baseline measurement.
- The bridge deployment with a fixed 10,000µSTX fee failed `FeeTooLow` (required 29,914µSTX); deployment fees now account for code size. No contract content change was needed.
- Missing-contract/fee-estimator messages during bootstrap preceded bridge deployment; the running subnet successfully committed once the contract existed.
- The legacy event receiver binds `0.0.0.0` and trusts incoming JSON; add a bind-address option and authenticated/private event delivery for deployment. This prototype used only the locally configured event sender.

## Required work before a Clarity 6 / Nakamoto mainnet candidate

1. Choose and pin an actively supported stacks-core revision consistently across every workspace dependency; replace obsolete transitive dependencies and audit the native bindings.
2. Port VM/database adapters, boot contracts, epoch schedule, costs and transaction handling; version the L2 chain state and define migration/resync behavior.
3. Port the L1 bridge and multi-miner to current Clarity syntax with explicit asset allowances and consistent Stacks-block coordinates.
4. Run a real Nakamoto L1 devnet with Bitcoin regtest, miners and signers; replay deposits, commits, proofs and reorgs through current event/RPC schemas.
5. Define independent L2 block sequencing versus L1 checkpoint cadence; implement and benchmark the intended 500ms consensus path with several nodes, rather than treating a microblock timer as finality.
6. Replace sample federation initialization, key custody, quorum/domain choices and unrestricted admin rotation with reviewed governance.
7. Implement pause/unpause, delayed and capped withdrawals, checkpoint revocation/rollback, deposit reconciliation and replay protection across root generations.
8. Add end-to-end adversarial tests, recovery drills and an independent bridge/node security review before holding real assets.

See [local reproduction instructions](devnet/README.md). The local services were stopped after evidence capture; their chain data remains under ignored `artifacts/devnet/`. No Rust sources or bridge function bodies were changed; only the local harness, findings and evidence were added.

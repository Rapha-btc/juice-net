# Juice net — v0.8.1 revival check

Scope: local prototype only; no mainnet/testnet deployment or push. The original revival results below are preserved; the independent-anchor/Nakamoto follow-up at the end documents the new code and its limits. No pause/cap/rollback safety mechanism has been implemented.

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

## Follow-up — independent full anchors and a real Nakamoto L1 (2026-12-02)

**Implemented and tested locally:** a single sequencer targets one **full anchored subnet block per 500ms**, with microblock production disabled, and an independent worker commits each **20-block batch** to a signed epoch **3.3** Stacks devnet. The complete STX bridge loop passed. **This is a trusted-sequencer prototype using virtual local sortition slots, not a finished consensus protocol or 500ms L1 finality.** The subnet VM remains the legacy Clarity 2 VM; only the L1 batch bridge is Clarity 3.

### Observed results

| Check | Result |
|---|---|
| Final full-anchor sample | **356 blocks**, 355 consecutive intervals, 216.78 seconds |
| Anchor interval | **513.66ms median**, 610.64ms mean, 1,024.06ms p95, 2,344.28ms maximum |
| L1 interval over the same capture window | 4,912.61ms median, 5,609.57ms mean; includes the deliberate L1 pause |
| Microblock events | **0**; every full anchor has a zero parent-microblock hash |
| Checkpoints | **17 successful L1 transactions**, exactly 20 consecutive L2 heights each, covering heights 1–340 |
| Incomplete final batch | Heights 341–356 remained local after stopping; no partial-batch flush is implemented |
| Deposit → deploy → call → withdraw → redeem | **5/5 transactions successful**, with balance and counter assertions |
| Load | **80/80 counter calls** anchored, submitted at a nominal 100ms interval; not a throughput ceiling test |
| L1-paused execution | **30 full L2 blocks** plus a successful counter call during the ~15-second pause; checkpoint submission/confirmation recovered afterward |
| Accounted L2 transactions | **84/84** expected transactions in full anchors: deploy, initial call, withdrawal, 80 load calls, one outage call |
| Final counter | **u82** = initial increment + 80 load increments + outage increment |
| Negative bridge tests | **4 passed, 0 failed**: unauthorized miner, empty batch, discontinuous batch with root rollback, withdrawal replay |
| Rust cursor/filter test | **1 passed, 0 failed**, 38 unrelated tests filtered out |

Timing uses consecutive full-block **event arrival times**, not second-resolution header timestamps. This host also ran the Bitcoin node, Nakamoto miner/signer and a Rust test build during part of the sample; these are observations, not isolated performance benchmarks. The hard deadline “every block within 500ms” was **not achieved**. The median approaches the target, but SQLite contention and scheduling still produce missed slots.

The outage test used `docker pause juice-net-nakamoto`, submitted an L2 counter transaction while L1 was paused, observed its anchored receipt and continued L2 height growth, then unpaused L1 in a `finally` block. No mock L1 was substituted during that test. The block-chain continuity and every checkpoint's 20 roots are checked against the final run's event capture. The withdrawal block was also fetched through `/v2/blocks/<index-block-hash>` and decoded with `stacks-inspect decode-block`: its serialized full block body contains the withdrawal contract call, and its parent-microblock hash is zero.

### Exact bridge loop and evidence

Final L1 bridge: **`ST2GE6HSXT81X9X3ATQ14WPT49X915R8X7FVERMBP.juice-checkpoint-v4`**, deployed only on the local Nakamoto devnet.

Final L2 probe: **`ST18F1AHKW194BWQ3CEFDPWVRARA79RBGFEWSDQR8.juice-probe`**, on local subnet chain ID `0x55005500`.

| Operation | Local transaction ID |
|---|---|
| L1 bridge deployment | `0x935a1612591bccc119445183e01fb5af8e92fd395703b86b3781ed7b35c41413` |
| Deposit 100 STX on L1 | `0x9b54471227ab60f851f40bacc95b38d1f18bc9b06606e9d1e7a9dcc863345528` |
| Deploy Clarity contract on L2 | `0xa08de431ff4a4969a6d2a32497e5ccd88059ccf7aad124c70b40cd982458c9f6` |
| Increment on L2 | `0x2f05636912baa1974439f8861f137c9791cd9addaf1f2df447ab0074b172f6d0` |
| Withdraw 25 STX on L2 | `0x168be45a554507d932538d4606cf3edfc21d31d683e1b8a4ff44b32ecc3ca8fb` |
| Redeem on L1 | `0x494f0b86ddd654d3903bfa0785148738c9e07bbdcdce62e214424383d1b342b8` |
| L2 call during L1 pause | `0xf773592826f196917f3018b409ad5e6aa00fda2318c3fe0691a36d0dedcc443f` |

Withdrawal was in **L2 block 87**, not the final block of a batch. Its root was accepted by the **81–100 checkpoint**, demonstrating that batching preserves intermediate-block withdrawals. L2 balance immediately after the loop was **74.97 STX**; L1 bridge escrow was **75 STX**; the L1 user received 25 STX minus the redemption transaction fee. These are disposable local funds.

Version suffixes v1–v4 identify local experiment iterations, not published products. The earlier v1 batch run also completed a bridge round trip. One intermediate timing run mixed warm-up and fresh-chain event captures and was discarded; the final run uses a separate `artifacts/nakamoto-final` directory, fresh L2 state and a fresh L1 bridge. Final results and root comparisons come only from that isolated run. Identical L2 transaction IDs across fresh runs reflect identical public test keys, chain ID, nonce and payload; they are not evidence of public-chain deployment.

Committed evidence is in `devnet/results/nakamoto/`: loop balances/proof/IDs, all load IDs, compact full-anchor timing/hash records, 17 checkpoints and all their roots, outage evidence, signed L1 block metadata, negative test results, binary/decoded withdrawal block and selected failure logs. Complete event streams, databases and raw logs remain ignored under `artifacts/`. Reproduction commands are in `devnet/README.md`.

### What changed in the miner/node

1. **Full-block transaction assembly:** `src/chainstate/stacks/miner.rs` exposes the existing `build_anchored_block_full_info` builder outside `cfg(test)`. The opt-in path in `testnet/stacks-node/src/neon_node.rs` passes the live mempool to it. User transactions execute directly in anchored block bodies; the old production builder assembled coinbase-only anchors and relied on microblocks for user transactions.
2. **Independent slot clock:** new `local_sequencer.rs` drives the existing full-block validation machinery with monotonically increasing **virtual slots**, default 500ms. A slot advances only when a candidate full block has been staged; slow work misses a slot instead of creating a catch-up burst. Slot identifiers are not L1 hashes, votes, proofs or finality. Internal legacy log strings still call these “Layer 1” blocks/commitments; actual network L1 transactions are exclusively the checkpoint worker's transactions.
3. **Run-loop decoupling:** `run_loop/neon.rs` bypasses the legacy PoX/download wait only in this explicit local mode, initializes its processed slot from the actual snapshot (the legacy reward-cycle rounding skipped the first winning slot), and waits cheaply for a new slot. The first prototype stalled at slot 2 until that initialization was corrected.
4. **No microblock scheduler:** the local mode does not enqueue or execute microblock tenures; config requires `mine_microblocks=false`. Existing block/header types retain their legacy microblock fields, set to zero.
5. **Deposit input separated from commitments:** real L1 event notifications enter `DepositChannel`, which filters committed deposit/registration events from the configured bridge and feeds them into a subsequent virtual slot. Real L1 `block-commit` events do not drive the clock. Exact duplicate last blocks are ignored; height/parent discontinuities are rejected. The unit test covers duplicate-credit prevention, gaps, wrong parents, wrong contracts, aborted events and ignored commit events.
6. **Checkpoint metadata:** accepted full-block events now include the header's withdrawal root, state root and transaction Merkle root. The worker uses the accepted block hash/height and withdrawal root; it is not creating a replacement execution root.
7. **Fast local retry:** SQLite busy/snapshot races initially invoked the mock controller's legacy 5-second backoff. In explicit local mode only, that backoff is 10ms. Database contention still occurs and needs a better producer/indexer synchronization design; the shorter retry removes the deliberate five-second sleep, not the underlying contention.
8. **Explicit opt-in:** both Cargo feature `juice-local-sequencer` and `JUICE_LOCAL_SEQUENCER=1` are required, with `chain="mockstack"`, non-mainnet config, loopback RPC/P2P and microblocks disabled. Default production paths keep the old behavior. The inherited event listener still binds all interfaces and must be isolated; its payloads are trusted local-node input, not authenticated deposit proofs.
9. **Restart refusal:** a marker deliberately rejects reuse of a sequencer data directory. Slots, the L1 cursor and the pending-deposit queue are not yet durable/replayable; silently restarting would be unsafe. This is a documented prototype limit, not a completed recovery mechanism.

The release build with `juice-local-sequencer`, a separate release build without that feature (1m20s), and the new unit test all pass on Rust **1.100.1**. No Stacks VM dependency was upgraded. The first unit-test compile failed because 18 `include_str!` sites needed generated upstream mocknet contract fixtures; `devnet/render-test-fixtures.py` supplies those ignored files. After generation: 1 passed, 0 failed. Initial implementation compile errors were a tuple-map lookup type ambiguity and a stray semicolon in the new conditional; both are fixed.

### How the 20-block L1 checkpoint works

`devnet/prepare-independent.py` renders a local Clarity 3 bridge from the upstream template, keeping local trait dependencies. It changes `block-height` to `stacks-block-height` for the L1 commit guard and `get-block-info?` to `get-stacks-block-info?` for the L1 block-ID lookup. The old single-block entry point becomes private. `devnet/checkpoint-batch.clar` adds `commit-batch` and a monotonic checkpoint height.

Each batch must contain exactly 20 consecutive heights starting at the last checkpoint plus one. Only the configured miner, calling directly, may submit. All 20 withdrawal roots become redeemable atomically; the last block hash is the checkpoint's head, linking earlier full blocks through their parent hashes **off-chain**. The L1 contract does not execute or validate that parent chain. It still trusts its authorized miner to attest correct hashes and roots. Negative tests prove unauthorized/empty/discontinuous batches do not advance the checkpoint; a failure after a provisional root write rolls that write back.

`devnet/checkpoint.cjs` runs outside the mining loop. It signs one L1 transaction per batch, records a local signed outbox before broadcasting, waits for an actual L1 receipt and checks the on-chain checkpoint height before advancing. It retains the outbox on errors. It never posts per-slot virtual commitments to L1. The current harness fixes N=20 in both worker and contract; parameterizing N requires coordinated contract/worker changes. Its fixed 10,000-microSTX fee is for this local test only, not a production fee algorithm.

The worker's miner key must be exclusive: an intermediate run deployed another contract while the worker used the same key and hit `ConflictingNonceInMempool`. The final run deployed first, then started its sole checkpoint writer. No automatic replacement/fee-bump or indefinite-outage recovery is claimed.

### Real Nakamoto devnet and what broke

This was not the old mocknet relabeled “3.x”: it used Bitcoin regtest, real PoX-4 stacking, a `stacks-signer` process and signed Nakamoto blocks. Epoch 3.0 started at Bitcoin height 142 and epoch 3.3 at 148. The captured runtime evidence includes an L1 Stacks block at **height 167**, **tenure height 119**, with a nonempty signer signature, and the node's `/v2/pox` epoch schedule. These counters demonstrably diverged.

Pinned working images:

- Core `ghcr.io/stacks-network/stacks-core:3.3.0.0.6-alpine`, source revision `01c9768`, digest `sha256:92a2435218a0a65a37d8b11105f6a4d08b62b5312b9b836f88f2f859ae5a0371`.
- Signer `ghcr.io/stacks-network/stacks-signer:3.3.0.0.6.0-alpine`, digest `sha256:f92fc023ac3f37129030ea3826713848a4269a7d3823a2d36da425570e7ed014`.
- Bitcoin `lncm/bitcoind:v27.2`; local fixture configs are in `devnet/nakamoto/`.

Observed breakages and smallest local responses:

- **Newest binaries:** both official 4.0.5 Alpine node/signer images exited **132 (illegal instruction)** on this Ivy Bridge host. The 3.3 binaries ran. Exact offending instruction was not diagnosed; no claim that every 4.x build fails. A portable source build is another option.
- **New generator vs old core config:** current Clarinet-generated config included unknown `pox_5_*` node fields and newer epoch entries. The 3.3 test uses an explicit compatible config rather than those generated fields.
- **Bitcoin wallet/bootstrap:** the descriptor wallet rejected `importpubkey` with “Only legacy wallets are supported”; the harness creates a legacy wallet with Bitcoin 27's `deprecatedrpc=create_bdb`, imports the public miner key and seeds 101 blocks before starting Stacks. Starting Stacks before the configured first Bitcoin header existed produced `BUG: no first block header hash`.
- **Unmodified subnet commitment fees:** the old node logged a fee-estimate response missing `estimated_cost`, later generated commitment fees of **199–203 microSTX** while the 3.3 node required **313**, and repeatedly received `FeeTooLow`. A legacy epoch-3 deposit did credit L2; a subsequent full loop reached an unanchored contract deployment but stalled awaiting anchoring. It was deliberately stopped, not reported as a successful unmodified round trip. The independent worker avoids this specific bug with an explicit sufficient local fee; production needs the serialized-size fee floor plus robust estimation/replacement.
- **Legacy timing assumptions:** the original run-loop can lag fast L1 events, leaving deposits waiting tens of seconds; the second legacy deposit took about **49.6 seconds after its L1 receipt** to appear on L2. The new slot path separates deposit processing from L1 commitment confirmation.
- **Height semantics:** Clarity 1/2 `block-height` becomes tenure-oriented after Nakamoto, so its commit guard no longer means once per fast Stacks block. The Clarity 3 batch port uses explicit Stacks-height APIs. This is a compatibility reason for the port; **the test did not observe an `ERR_INVALID_CHAIN_HEIGHT` rejection and does not claim the legacy bridge is wholly unusable on epoch 3**. See the [keyword reference](https://docs.stacks.co/reference/clarity/keywords) and [function reference](https://docs.stacks.co/reference/clarity/functions).
- **500ms contention:** the initial independent run hit SQLite `DatabaseBusy` / busy-snapshot errors and legacy five-second sleeps; shorter local retries improved the final sample, but hard 500ms deadlines still fail.
- **Observer availability affects L1:** stopping the subnet left L1's event dispatcher retrying `host.docker.internal:29303`, stalling the local L1 coordinator and delaying checkpoint receipts. Shutdown now parks that receiver in a durable capture-only process until L1 drains. This does not mint deposits or advance L2; production needs a durable nonblocking authenticated event queue, not this shutdown workaround.

### What remains before a usable network

- Replace virtual single-process sortition slots with a specified sequencer/federation protocol: signed parent/height/domain, follower validation, fork choice, equivocation handling, failover and data availability. Followers cannot reconstruct every independent L2 block merely from sparse L1 checkpoints.
- Persist/replay the L1 cursor, pending deposit credits, slots and checkpoint outbox together; specify L1 reorg handling and deposit confirmation depth. Current cursor rejection is not rollback recovery.
- Bind checkpoint lineage, accepted status and per-height roots on L1; add the pause, multisig/cooldown unpause, per-asset/day caps and rollback design identified earlier. Nothing here makes fabricated authorized-miner roots safe.
- Establish finality/reorg rules and distinguish local execution, L1 checkpoint acceptance and Bitcoin-backed settlement in APIs/UI. The uncheckpointed tail is provisional and can grow while L1 is unavailable.
- Fix event delivery backpressure, SQLite synchronization, long-run storage growth and bounded resource use; benchmark several nodes and realistic contract workloads. The nominal 100ms submission interval here is not a demonstrated maximum TPS.
- Replace fixed L1 fees and manual key exclusivity with a durable single nonce owner, fee estimation/floors, retries and replacement handling; decide tail flushing policy.
- Upgrade **both** old Stacks/Clarity dependency pins for Clarity 6, migrate removed keywords/`as-contract`, and revalidate transaction formats, execution budgets, asset accounting and proofs. Connecting the old L2 VM to a Nakamoto L1 did **not** upgrade its language or consensus version.

No production network, public testnet or mainnet was touched; the changes and evidence are committed locally only.

## Clarity 6 VM port (2026-12-02, branch `feat/clarity6-vm`)

This section supersedes the old VM pins above. Based on `850b180`, local only. No L1 node, Docker, Bitcoin regtest, testnet/mainnet deployment, or push was used for this port. All runtime validation is on a single mockstack subnet node or in-process unit tests.

### Release and epoch selection

- **stacks-core 4.1.0**, commit `982320e04d8b53b7f69cc5ba963ea3fc0d25cd1f` in every VM consumer (root, node and `soar-db`); the independent old `soar-db` pin is gone.
- Read-only mainnet `/v2/info` reports release 4.1.0, commit `982320e`; the current mainnet execution epoch is **4.0 / Clarity 6**. Epoch 4.1 / Clarity 7 in that release is a future upgrade at Bitcoin height 979,500, not enabled here. Saved provenance: [release](vm-port/evidence/release.json), [mainnet info](vm-port/evidence/mainnet-info.json), [mainnet PoX/epochs](vm-port/evidence/mainnet-pox.json).
- Source build uses Rust 1.100.1 without `-C target-cpu=native`, on this Ivy Bridge CPU. Official prebuilt binaries are not used.
- Native parser/type checker/evaluator/crypto/cost code is imported from that release. Node adapters and protocol types remain the subnet fork's code; this is not a claim that the subnet runs Nakamoto consensus.

### Breaking changes and fixes

| Breakage | Fix |
|---|---|
| Two incompatible VM/common pins | One exact stacks-core release revision across workspace consumers and lockfile. |
| Rusqlite ABI/version and parameters | Upgrade 0.24.2 → 0.41.1; new `Params`, typed empty arguments, database name strings, mutable busy-handler connection. |
| Private validated address/name fields, removed `Copy`, fallible keys/value access | Use validated constructors/accessors, owned clones and explicit error propagation; update transaction codecs and legacy fixtures. |
| VM error hierarchy | Port to `ClarityEvalError`, `VmExecutionError`, runtime/static/internal variants; delegate transaction runtime-error inclusion rules to upstream. |
| `Environment` API replaced | Use `ExecutionState` and `InvocationContext`; pass owned `Value` arguments; preserve actual subnet chain ID throughout transaction execution. |
| Analysis/transaction resource APIs | Implement current connection traits and pass deterministic resource budgets; use upstream execution/abort callback logic. |
| MARF backing-store hash APIs and fallible DB traits | Implement raw trie-path reads/writes, proof/metadata interfaces; use upstream SQLite metadata helpers and handle persistence/rollback errors. |
| Block timestamp and epoch metadata | Initialize fresh genesis at Epoch40, store slot timestamp before transactions in both miner/validator, provide current `HeadersDB`/`BurnStateDB` methods. |
| Cost model migration | Use upstream Epoch40 native `costs-5` and the mainnet block limits; old cost-voting overrides are no longer part of current VM costing. |
| Boot contract removed keywords | Deploy `subnet.clar` as C6; use `stacks-block-height` and `current-contract`; preserve withdrawal-leaf coordinate and hashing. Historical unit tests use a separate C2 fixture copied from `850b180` and a test-only Epoch20 genesis; integration tests and release nodes exercise the actual Epoch40 genesis. |
| Current post-condition codec and enforcement | Import `stacks-codec` types and `stacks-transactions` validation from the same release, replacing copied legacy implementations; support Originator mode, NFT MaybeSent, and epoch-gated staking/PoX conditions at both mempool admission and execution. |
| New deploy versions | Codec recognizes released version bytes; imported `stacks-transactions` checks reject future versions at mempool admission and block execution. |
| Trait argument admission | Read the called contract's stored Clarity version and current epoch, instead of hardcoding the subnet default for all SIP-010/SIP-009 calls. |
| Removed parser-rule/CLI coverage APIs | Retain only persisted legacy rule IDs and adapt CLI coverage; AST construction delegates directly to current upstream parser. |
| SQLite migration temp-directory race | Stop changing process-global `TMPDIR`/`SQLITE_TMPDIR` during database vacuum; concurrent database opens otherwise nested their paths and failed. |
| Microblock mining default | Disabled; the experiment uses full anchors, `juice-local-sequencer`, and 500 ms synthetic slots. Historical microblock tests/code remain for regression coverage. |

### L1 event/RPC compatibility — code and fixture review only

Compared with stacks-core 4.1.0 `stacks-node/src/event_dispatcher/payloads.rs` and its `/v2` implementations:

- Current `/new_block` includes `block_time`, `block_height`, `burn_block_height`, `tenure_height`, index/parent index IDs, committed contract events, signer fields, and reward fields. The parser tolerates unknown fields and uses **Stacks block height**, so multiple Stacks blocks within the same Bitcoin tenure are not collapsed.
- Added optional `block_time`; the L1 indexer timestamp uses it when present, with `burn_block_time` fallback for old observer payloads. The internal field remains named `burn_block_time` for schema compatibility; its coordinate is the parent Stacks block timestamp in this controller.
- Hash/txid parsing now verifies the `0x` prefix rather than discarding any first two characters. Invalid observer JSON returns HTTP 400, rejected local-sequencer sequence returns 409; neither panics the observer.
- The local sequencer's observer binds loopback. Production trusted-observer authentication is not supplied by this experiment.
- Read-only calls set JSON content type and handle `okay/result/cause`; contract-version tuple fields and UTF-8 optionals are validated fallibly, including malformed values.
- Fee-estimate success fields still match the released schema; non-success HTTP responses now stay errors instead of being parsed as missing success fields. The legacy committer's fee floor/replacement policy remains a separate testnet prerequisite.
- Transaction submission still uses consensus-encoded bytes and `application/octet-stream`; the current JSON-string txid response is handled with either prefixed or unprefixed hex, without `expect` on remote JSON. Accounts nonce requests reject non-success HTTP responses.
- The legacy indexer supports parent-index-hash forks but chooses a highest-height/tie-break tip; it does not import a Nakamoto signer-finality decision. This remains a production integration consideration, not a JSON parser mismatch.
- The old direct/multiparty commit contract ABI and version check are unchanged; they do not speak the separate new bridge draft or the 20-block `commit-batch` ABI. A production checkpoint submitter/bridge adapter is still required.

### Language parity and deliberate L2 differences

See [complete native availability changes](vm-port/language-delta.md) and [context behavior/reproduction](vm-port/README.md). The same imported VM provides C6 functions and trait semantics. L2 chain ID, ledger/supply, synthetic burn/tenure data, and absent PoX are explicit differences, not emulated mainnet values. No claim of Bitcoin finality, PoX rewards, or mainnet security follows from using its VM.

The boot contract returns the full L2 anchor height in withdrawals. Both a multi-leaf unit proof and the local RPC proof verification test this invariant, including rejection when the amount or height is changed.

### Local runtime proof

Both release workspace builds succeed, with and without `subnet-node/juice-local-sequencer`. Clarinet accepts all five C6 fixtures, and the mockstack node deploys their exact bytes unchanged. The smoke uses a synthetic local observer deposit for funding, not a real L1 deposit or withdrawal.

Recorded run: [full results and transaction IDs](vm-port/evidence/mockstack-smoke.json). It checks STX/FT/NFT allowance success and excess rollback, SIP-010/SIP-009 dynamic trait calls, metadata/consensus serialization, a P-256 verification vector, historical block/tenure queries, and rejection of a future C7 deploy. Originator mode also succeeds for contract-owned transfers, aborts an uncovered origin-owned transfer without moving assets, and accepts an exact explicit origin allowance.

The final STX withdrawal is local transaction `0xb04bad6a5070fd64e04702938c0ae36ae622e82e8f93faee9879cb4eb7433c69`, returning `(ok u40)` at full-anchor height **40**. The independently calculated tagged SHA-512/256 leaf/path matches the RPC root. A post-condition-aborted transaction can retain a raw `(ok true)` execution result: the recorded **status**, not that raw value alone, identifies rollback.

With 500 ms slots, 56 observed full-anchor intervals had **511 ms median / 1,898 ms p95** during concurrent builds and tests. This demonstrates the independent anchor path, not a guaranteed 500 ms latency or finality SLA.

Before testnet: persist/recover sequencer and deposit state, define real L1/Bitcoin context and reorg/finality rules, integrate the reviewed bridge and checkpoint ABI, authenticate event ingestion, establish sequencer consensus, and plan old-database migration. See [the detailed prerequisites](vm-port/README.md#before-stacks-testnet). None of the prohibited L1 integration runs was performed here.

### Final test results

| Target | Passed | Failed | Ignored / excluded |
|---|---:|---:|---|
| Chainstate unit tests | 260 | 0 | 16 pre-existing ignored |
| Clarity VM adapter unit tests | 58 | 0 | 2 pre-existing ignored |
| Current-epoch C6 integration tests | 9 | 0 | None |
| Local subnet-node tests | 22 | 0 | 18 external-L1/legacy integration cases excluded |
| soar-db | 2 | 0 | None; 0 doctests |

**351 passed, 0 failed** across these targets. The combined chainstate/VM run took 1,107.75 seconds. No failing test was newly ignored. These are the subnet's adapter/regression targets and C6 integration tests, not a claim to have run the upstream stacks-core repository's entire test suite. All workspace test binaries also compiled. [Per-test results and commands](vm-port/evidence/test-results.json); [release build/smoke exit codes](vm-port/evidence/build-and-smoke-results.json).

The initial run exposed historical test-fixture assumptions: the old unit schedules needed their original genesis epoch/boot source, historical `at-block` fixtures needed Epoch21, native costs no longer honor old cost-voting overrides, and duplicate-contract errors use the new typed representation. A second issue was two miner tests sharing a database path and ports; those fixtures are now separate. The final full run above includes the fixes. Production C6 behavior is checked separately through the integration tests and release-node smoke.

There are remaining compiler warnings in legacy code/dependencies; builds succeed. No public deployment, push, or L1 runtime verification was performed. The branch is a fresh-state VM port, not an old-database upgrade or a production bridge release.

## 2026-12-03 — durable sequencer and unchanged-Hiro-ABI L1 adapter

This section supersedes the earlier missing persistence/observer/commit-adapter
items. Work is on `feat/clarity6-vm`, after fast-forward merging
`origin/feat/subnet-bridge` at `191afcd5d`. The merged bridge contract and its
node-facing ABI were **not edited**. This is a locally tested deployment candidate,
not a claim that an L1 mainnet bridge or the container has been deployed or tested.
No mainnet RPC, event observer, transaction or real asset was used.

### Persistence, recovery and finality

- SQLite `juice-sequencer.sqlite` uses WAL, `synchronous=FULL` and an exclusive
  process lock. It persists the initial chain/bridge policy, acknowledged L1
  blocks, released cursor, deposit IDs, virtual slots, full anchor candidates,
  proposals, matching settled roots and the signed L1 transaction outbox.
- The observer ACK is sent only after the L1 event transaction commits. Only
  successful `print` events from the exact configured bridge are eligible.
  Deposit identity is `txid:event-index`; assignment to a virtual slot is atomic
  with storing that slot. Restart replays missing slots into the existing indexer.
- The actual SIGKILL test found that Hiro's in-memory mined-block map lost a
  candidate after its virtual sortition was durable. Full anchor bodies are now
  fsynced **before** proposal publication, and recovered through the normal
  chainstate validation path before new mining. No different root is allowed at
  an already journaled L2 height. In-memory microblock keys are not persisted;
  microblocks remain disabled.
- The default release delay is **12 subsequent canonical Stacks blocks**, with
  a minimum of 6 in the fake-mainnet profile. Multiple Nakamoto blocks in one
  Bitcoin tenure count separately. This is an explicit risk threshold, **not
  Bitcoin finality**. The L1 contract's withdrawal challenge uses Bitcoin burn
  blocks and is separate from this observer confirmation count.
- Unconfirmed suffix reorgs discard orphaned events before crediting. A reorg
  crossing the released boundary durably halts the sequencer and new broadcasts;
  it never attempts to undo already-spent L2 deposits. Recovery then requires
  guardian/operator reconciliation. An in-flight network request cannot be recalled.
- Missing parents/gaps return 409, inconsistent duplicate payloads are rejected,
  and changing the checkpoint/bridge/chain/confirmation policy on an existing
  journal is rejected. Start the observer before bridge activation, or replay a
  complete independently checked event archive from the configured checkpoint.
  The current stacks-core dispatcher has durable retry storage; `/v2/info` alone
  cannot reconstruct missed historic print events. No automatic archive backfill
  or deep-reorg asset reconciliation is implemented.

### Authenticated observer and portable profile

`ops/juice-box/` provides a Dockerfile, Compose profile, secret-file entrypoint,
trusted local observer shim, reproduction tests and an operator README.

- RPC **127.0.0.1:30443**, P2P **127.0.0.1:30444**, authenticated observer
  **127.0.0.1:50303**; external data directory is a required parameter.
- Compose: **8 GiB memory+swap limit / 2 CPUs**, non-root, read-only root filesystem,
  dropped capabilities, tmpfs generated config and read-only secret mounts.
  The source-built portable binary runs on this Ivy Bridge CPU; no
  `target-cpu=native` or downloaded AVX-dependent binary. Compose configuration
  validates, but the image/container resource limits were not runtime-tested.
- The fake-mainnet profile uses SP principal and transaction-version semantics,
  with distinct L2 chain ID **0x55005500**. L1 commits use mainnet chain ID **1**.
  This is necessary: an SP deposit cannot be spent using an ST-format signer.
  The C6/SP genesis root was updated from the obsolete C2 constant; historical
  unit-test genesis remains unchanged. Existing experimental data needs an
  explicit migration/replay, not a directory wipe or silent reinterpretation.
- Observer requests require a mounted Bearer token; malformed or unauthorized
  `/new_block` requests cannot escape through the generic callback fallback.
  Source inspection of stacks-core 4.1.0 confirms there is **no native outbound
  Authorization-header setting**. The supplied loopback shim on 50302 injects
  the token into 50303, propagating rejection/outage responses without ACKing.
  Its inbound hop is trusted, not authenticated: isolate it to the L1 node with
  a network namespace/firewall, or add reviewed outbound-header support upstream.
  Localhost alone does not prevent another host process from impersonating it.
- No keys were added to the repository. Runtime keys/config stay in mounted
  secret files/tmpfs; tests generate disposable keys only in ignored runtime
  directories. Startup no longer debug-prints the secret-bearing configuration.

### L1 commit and bridge behavior

The worker uses the existing `DirectCommitter` serializer and signing code for:

```text
commit-block(block, subnet-block-height, target-chain-tip,
             target-chain-height, withdrawal-root)
```

It verifies a proposed root against **processed canonical L2 headers**, checks the
configured L1 network, targets a released L1 index-block hash, estimates a bounded
fee, and fsyncs signed bytes/nonce before broadcasting. Retries use the exact same
transaction. Only a successful print from the configured bridge, matching hash,
root **and L2 height**, after confirmation depth, settles the outbox. A successful
HTTP response does not settle it. Broadcast is OFF unless the operator explicitly
sets `JUICE_L1_BROADCAST=1`; the L1 key is not read and no L1 network calls are made
by the worker while disabled. The L1 signer must have exclusive nonce ownership.

The ABI supports **one root per L1 Stacks block**, not `commit-batch` with 20 roots.
The implementation retains all roots, serializes one L1 transaction at a time and
waits for confirmation before the next. Slot production pauses at 200 unconfirmed
proposals instead of growing an unlimited unsettled chain. Therefore sustained
500 ms production cannot be promised with this settlement policy. A pipelined
nonce queue can improve throughput, but aggregating/skipping roots would require
a separately reviewed bridge protocol change.

Pause is enforced by the merged L1 contract: **commits remain allowed; deposits
and withdrawals are blocked**. Already accepted deposit events still synchronize.
The node does not submit withdrawals; it generates proofs without claiming those
proofs are immediately usable. L1 checks registered/unrevoked roots, current
`challenge-blocks`, and per-asset/day caps. The merged bridge's 11 tests pass,
including pause/commit, challenge and cap cases. Lowering `challenge-blocks` can
shorten existing root windows; this is unchanged contract behavior, not something
a sequencer silently fixes. See the operator README for relevant read-only calls.

### Local verification

| Check | Result |
|---|---|
| `cargo build --release --workspace --features subnet-node/juice-local-sequencer` | Pass; existing legacy compiler/dependency warnings remain |
| `cargo test -p subnet-node --features juice-local-sequencer -- --test-threads=1 --skip tests::l1_observer_test --skip tests::l1_multiparty --skip tests::l2_withdrawal` | **38 passed, 0 failed, 6 existing ignored, 12 external-L1 cases excluded** |
| `cargo test -p stacks-subnets --test clarity6_parity` | **9 passed, 0 failed**, including withdrawal leaf/proof coordinate and tamper checks |
| `npm test --prefix juice-net-contracts` | **11 passed, 0 failed** across 2 files; contract sources unchanged |
| `python3 ops/juice-box/tests/packaging.py` | **2 passed**: config/ports/secrets and shim forwarding/rejection/outage |
| `docker compose ... config --quiet` | Pass with placeholder environment; no image/container started |
| Changed Rust files `rustfmt --check`; `git diff --check` | Pass |

**60 tests passed, 0 failed** across these suites, plus the real-node
smokes recorded in `ops/juice-box/evidence/`. The 6 existing ignored node tests
remain ignored. The first unfiltered node run reported 50 passes, but 12 legacy
external-L1 tests return early without `STACKS_NODE_TEST=1`; they are excluded
from the final count and were not run. This is not a mainnet integration run or the complete upstream VM
suite. Tests specifically cover shallow/deep reorgs, restart after observer ACK,
atomic deposit assignment, duplicate/reordered events, policy/process locking,
authenticated HTTP failures, settled-receipt matching, and lost broadcast ACKs
with byte-for-byte transaction replay. The broadcast test uses a loopback fake
RPC and decodes the signed transaction to verify the unchanged five-argument ABI.

The new SP-profile smoke runs one local mockstack node and synthetic authenticated
Nakamoto-shaped events. It kills the process after an observer ACK but before
confirmation, restarts, credits STX exactly once, deploys a C6 fake FT using an SP
transaction, registers/deposits that FT, then SIGKILLs and restarts again. Both
balances and the L1 cursor persist, duplicate replay does not double-credit, and
full-anchor mining resumes. These STX/FT deposits are **synthetic local credits**,
not L1 transfers. The existing C6 smoke separately exercises unchanged contract
deployment, STX/FT/NFT allowances and withdrawal-proof verification. This final
run measured 56 anchor intervals: **502 ms median / 1,419 ms p95**, under local
smoke workload, without L1 settlement. The restart smoke advanced from height 2
to 11 across both kills, with exactly 3 durable event rows (STX deposit, FT
registration, FT deposit) and released L1 cursor 8. See the public JSON evidence
for the local transaction IDs; none can be looked up on mainnet.

### What remains before any fake-token mainnet-L1 run

1. **Enforce the intended asset restriction.** The unchanged bridge's FT/NFT
   allowlist cannot block permissionless native STX deposits. A strict fake-only
   run needs a separately approved contract restriction; pausing deposits also
   blocks the fake-token deposit loop. This node change does not solve that by
   silently discarding someone's real deposited funds.
2. Review/deploy/configure the bridge, fake assets, miner and guardian separately;
   establish complete observer history, isolate/authenticate the observer path,
   fund the exclusive L1 fee signer, and rehearse against a real local Nakamoto
   observer/RPC and the actual container. None was run here against mainnet.
3. Add/rehearse operational recovery: deep reorg reconciliation, aborted or stale
   commit transaction handling and fee replacement, archive backfill, monitoring,
   disk retention/consistent backups and disaster restoration. Current aborts
   retain their signed outbox and stop progress rather than guessing a new nonce.
   Journals and candidate bodies currently have no automatic pruning.
4. Define a reviewed higher-throughput settlement design and external follower
   consensus before describing 500 ms anchors as decentralized or L1-final.
   Synthetic burn/tenure/PoX context differences from the earlier VM section remain.

### Follow-up: exact Nakamoto commit target

The confirmed target already came from one observer row: `block_height` plus
`index_block_hash` (Nakamoto `id-header-hash`). A new pre-signing guard additionally
requires that height to be **strictly less than the configured L1 RPC's
`stacks_tip_height`**. Missing/malformed heights and an RPC lagging behind the
observer stop signing; Bitcoin `burn_block_height` is never substituted.

The signed-transaction regression now separates L2 height 1, L1 Stacks height
100, Bitcoin height 500 and RPC Stacks tip 101, with distinct raw block and index
hashes. It checks all five arguments, the origin signature/configured signer,
and identical signed bytes on retry. Past heights pass; current/future heights
and missing Stacks heights fail before signing. The existing single-transaction
outbox waits for a confirmed bridge receipt before another commit, preserving
one-commit-per-Stacks-block behavior under the documented exclusive-miner rule.
L1 remains authoritative for errors 12 (height), 11 (hash), 1 (duplicate commit)
and 2 (miner); there is no unsafe retry with guessed arguments or a changed nonce.
The contract ABI and contract source remain unchanged. Only local tests were run.

### Follow-up: container/L1 integration and gateway observer

Merged **47c2f9cf7** in merge **a5dfab13a**; revoked roots remain permanently
revoked. Its reported stxer 124/124 is provenance, not a new public-chain run.
Per the user's updated scope, the canonical bridge and its node-facing ABI stay
unchanged: **no fake-only enforcement**, no generated restricted artifact and no
synthetic L2 gas allocations. Future operator testing uses dust/small real amounts;
this work used only local regtest assets, never mainnet.

- Built stacks-core **4.1.0 / 982320e04d** L1 + signer from source on Ivy Bridge,
  without `target-cpu=native`. Ubuntu 24.04 supplies required glibc 2.39; the Juice
  runtime image still ships **python3** for the entrypoint and observer proxy.
  Build context is an allowlist of runtime files/binary, never keys/artifacts.
- Juice box configuration: sequencer **8 GiB RAM+swap / 2 CPUs**, persistent data,
  read-only root, mounted secrets; RPC 30443/P2P 30444/authenticated observer 50303 on
  host loopback. Proxy uses the same image, host networking and
  **172.18.0.1:50302**, reachable from stacks-node on `stx-juice_stacks`.
  `--listen-addr` defaults to 127.0.0.1. `--allow-source` restricts this trusted
  unauthenticated hop to the L1 container's IP; other sources receive 403. Direct
  observer requests require the bearer token (401 otherwise). Root/Docker and
  the allowed L1 container remain trusted. No host firewall changes were made.
- The proxy preserves error status and returns JSON with length/type headers;
  it never ACKs before durable sequencer acceptance. The native L1 dispatcher
  persists retries. Current stacks-core emits genesis on restart: events strictly
  below the trusted initial checkpoint cannot credit funds and are ignored;
  a changed checkpoint or released block still halts. A regression covers both.
- A real SIGKILL test with a full settlement backlog exposed a miner restart race:
  an already-saved candidate was rebuilt while waiting for its virtual sortition,
  triggering the anti-equivocation check. The miner now checks the durable next
  height first and waits for the exact recovered candidate. No saved proposal,
  deposit or signed outbox is deleted to make recovery pass.
- The exact past Stacks height + Nakamoto index-hash guard remains in place;
  the configured RPC must be ahead before signing. Broadcast startup pins the
  deployed bridge source SHA-256 using only the explicit L1 RPC. The committer's
  poll interval is configurable (100–60,000ms, default 5s; local fixture 500ms),
  while one-outbox serialization and confirmation depth remain unchanged.
- `recovery.py` supplies read-only cursor/outbox status, stopped-node full snapshots
  under the process lock, hash verification and restore to a fresh directory.
  Live-node snapshots, symlinks, overwrites and tampered backups are refused.
  `ops/juice-box/RECOVERY.md` covers gaps, stuck/aborted transactions and deep forks.

The local harness uses a completely internal Docker network and explicit loopback
RPC gateways; no public endpoints. Current L1 bootstrap needed a nonempty miner
wallet name, removal of obsolete `rpc_ssl`, separate epoch 3/4 reward cycles and
upstream-style sBTC stubs/config overrides for PoX5 boot. It stays in the first
epoch 4 reward cycle, not a complete PoX5 bond lifecycle. After L1 restart, two
fresh Bitcoin blocks refresh its miner's VRF tenure. The fixture uses **one**
Stacks descendant for speed; fake-mainnet profile retains minimum 6/default 12.
Six actual burn blocks are used for the withdrawal challenge.

For FT withdrawal proofs, **the same token principal is used on both layers**:
Hiro's L2 leaf hashes its local token ID, while L1 hashes the L1 token ID. The
unchanged contract permits different registration IDs, but arbitrary different
IDs need separately reviewed proof/mapping support; do not assume that path works.
L2 gas is credited only from the real local L1 STX deposit in the final rehearsal.

#### Public wallet RPC gateway

`rpc-gateway.py` / Compose profile `public-rpc` adds a separate secret-free service
on 30445, behind the operator's HTTPS proxy. It permits GET info/accounts/withdrawal
proofs and POST signed transactions/read-only contract calls only. Observer,
admin, other RPC paths, wrong methods and traversal/alternate-target tricks never
reach the upstream. The raw signed transaction bytes are preserved. CORS permits
the extension without cookies; authorization/cookie/forwarded headers are dropped.
Per-TCP-peer token buckets and process-wide quotas, 16 concurrent connections,
bounded peer tracking, body/response caps and timeouts bound resource consumption.
Forwarded IP headers cannot spoof quotas; an edge proxy must also rate-limit its
clients because the gateway intentionally sees that proxy as one shared peer.
No public endpoint/DNS/TLS was deployed and no extension code was changed.

#### Local checks

- Release build with `juice-local-sequencer`: pass; portable binary/image built.
- Node tests: **43 passed, 0 failed**, 6 existing ignored, 12 external-L1 cases excluded.
- Clarity6/withdrawal-coordinate parity: **9 passed, 0 failed**.
- Unmodified bridge Vitest suite: **11 passed, 0 failed**.
- Packaging/proxy/recovery tests: **6 passed, 0 failed**.
- Public RPC gateway HTTP tests: **9 passed, 0 failed**.
- Total: **78 automated tests passed**; Rust formatting, Python/JS parsing,
  Compose gateway-profile validation and `git diff --check` pass.
- Actual gateway-source isolation: untrusted container 403; missing/wrong direct
  observer token 401; allowed L1 callback 200; actual sequencer limits 8 GiB/2 CPUs.
- Actual SIGKILL with **200** unsettled roots and a pending signed transaction:
  full snapshot of 249 files restored identically; the cursor advanced 231→233,
  the exact pending commit resumed and the L2 FT balance remained **900**.
- Final canonical-bridge loop uses an L1 STX deposit for L2 fees. L2 submissions,
  account/read-only queries and withdrawal-proof fetches ran through the new
  public gateway, including a 1,000-token deposit and 100-token L2 withdrawal.

The operator supplied the live bridge coordinates: deployment
`SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-subnet` at Stacks
**9,645,105**, miner `SP14DAV3ECWXAK5HXXY1XMF315EJTQE58CPQGAY12`.
These are documented, not independently queried. Replay must include deployment
onward, using the verified index hash at **9,645,104** as the initial checkpoint;
no hash is guessed and no public-chain request was made. Local test deployments
substitute only the SIP trait principals with local copies; bridge logic/ABI stays
unchanged in the repository and in the final rehearsal.


#### Final canonical local rehearsal (2026-12-03)

The captured observer stream verifies **176 automated commit-block transactions**:
every target height was strictly in the past, every target hash matched that
height's Nakamoto index hash, every signer was the configured miner, and no two
commits executed in one Stacks block. The L2 withdrawal at height **175** was
registered by transaction
`0x7648556329161345c0c7cea09700734cd540c55bfda1a813326626a286c54494`
at L1 height 690. Its root matches the gateway proof. Sanitized evidence is in
`ops/juice-box/evidence/canonical-commit-result.json`; recovery and isolation
results are adjacent.

The premature withdrawal executed at L1 height 691 and correctly returned
**(err 102)**, tx
`0xd53c269a6399759190b060c9298eb9df0111da6dd875e74f30e5c42edbc06409`.
**The final payout/replay portion did not complete.** After advancing Bitcoin,
the local L1 miner stopped at Stacks height 695: current stacks-core reported
`Fatal network condition: reward set computed with an empty signer set` while
updating the next reward cycle at burn height 177 (`MiningFailure(PoxNoRewardCycle)`).
Bitcoin reached 179, but the post-window withdrawal could not execute and the
harness timed out. This is a local PoX signer-fixture failure, not evidence of a
successful bridge payout. The next full rehearsal must register/renew the signer
for the Clarity-6 PoX contract and next reward cycle before advancing the challenge
window. The canonical bridge was not weakened to make this test pass.

The local containers were stopped after evidence capture. No public-chain RPC,
deployment, keys, or raw observer archives are included in this evidence commit.

## 2026-12-04 — batched settlement (branch `feat/batch-settlement`)

Problem: Hiro's ABI commits every 500 ms L2 block separately (at most one per
Stacks block). The sequencer therefore throttled at 200 unsettled proposals, so
with broadcast off Juice net froze at L2 height 199, and posting every block would
cost ~100 STX/day while throttling L2 to L1 speed.

Design (implemented, not deployed):
- **Bridge `juice-net-bridge-v2`** (to deploy as
  `SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-bridge-v2`, reusing the live
  `subnet-traits`): `commit-batch(l2-from, l2-to, l2-tip, target-chain-tip,
  target-chain-height, batch-root)` replaces `commit-block`. One batch root per
  strictly-increasing, non-overlapping L2 range; empty heartbeat batches use the
  zero root (registered nowhere). Batch root = Merkle over the per-block withdrawal
  roots of the range's withdrawal blocks, same node hash as the withdrawal tree, so
  a proof is ONE sibling list (leaf → block root → batch root) checked by Hiro's
  unchanged fold. A withdrawal's height must lie in its batch range and a leaf pays
  once overall. One batch per Stacks block AND per burn block. `rewind-l2` (paused,
  admin) re-opens a revoked range. Deposits, leaf hashes and every Juice safety
  addition unchanged. Plus a **dust-phase emergency sweep**: propose while paused,
  execute ≥ 144 burn blocks later, cancel/renounce, self-expires at deploy + 8640
  burn blocks (~60 days); guardians can't sweep.
- **Sequencer**: slot production no longer waits on L1. The brake counts only
  accepted blocks WITH withdrawals not yet in a confirmed batch
  (`JUICE_MAX_UNSETTLED_WITHDRAWAL_BLOCKS`, default 200). The committer posts at
  most one batch per burn block (`JUICE_COMMIT_EVERY_BURN_BLOCKS`, default 1) and
  only with pending withdrawals, else a heartbeat every `JUICE_HEARTBEAT_SECS`
  (default 21600). Range = `[settled_to+1, highest accepted block]` (≤
  `JUICE_MAX_BATCH_BLOCKS`), built from canonical L2 headers; durable batch row +
  signed tx fsynced before broadcast; identical bytes on retry; settlement only by
  the `batch-commit` print at confirmation depth.
- **Proof RPC**: `/v2/withdrawal/...` unchanged path/fields plus optional
  `batch {id, l2_from, l2_to, root}`. When present, `withdrawal_root` is the batch
  root and `sibling_hashes` reaches it; absent = not yet in a confirmed batch.
  Implemented as a hook the node binary registers (`stacks::net::WITHDRAWAL_BATCH_HOOK`).

Cost (fee floor 10,000 uSTX/commit): idle 4 heartbeats/day ≈ 0.04 STX; 10
withdrawals/day ≈ ≤ 14 commits ≈ ≤ 0.14 STX; worst case one per tenure ≈ 148
commits ≈ 1.48 STX/day (≤ 14.8 STX at the 100,000 uSTX cap).

Verification: clarinet 17 new tests (28 total) pass; Rust `local_sequencer` 27
tests pass (8 new: batch tree/path/fold incl. leaf→block→batch, cadence incl.
per-burn-block and heartbeat, empty blocks never stall, batch receipt settles at
depth and serves proofs, commit-batch tx bytes reused after a lost ack, no network
call when nothing is due); stxer mainnet fork 107/107 on the exact unversioned
deploy bytes (`README-juice-net-bridge-v2-stxer.md`). Not run: an end-to-end
local L1 loop with the v2 bridge and the real node RPC hook (unit-tested only).

Migration: v2 is a new contract → new `JUICE_BRIDGE`, fresh data dir, new
checkpoint just before its deploy, new `JUICE_BRIDGE_SOURCE_SHA256`; wallets keep
the same proof call but must read the batch root from `withdrawal_root` (already
what they pass) and treat a missing `batch` as "waiting for L1 commit".

## 2026-12-03 — auto-claim, fee sweep, activity endpoint (branch `feat/auto-claim`)
- **Auto-claim for every user**: the committer thread claims each L2 STX
  withdrawal on L1 (`withdraw-stx`, L1 miner key) once batched, registered and
  past the challenge window. Shares the single outbox/nonce with batch commits;
  skip while paused; daily cap → retry hourly; ≤1 claim per Stacks block;
  `is-leaf-spent` + `claims` dedupe; `JUICE-ALERT` after 3 failures. A claim
  is done only once the miner nonce passed it: mined + spent = claimed, mined +
  unspent = aborted → retry. FT/NFT: TODO.
- **Daily fee sweep**: producer L2 balance ≥ 1 STX → L2 withdraw → auto-claim →
  L1 forward to `JUICE_TREASURY` (chavita.btc), stored signed bytes, done once
  the producer's L1 nonce passed them.
- **Activity endpoint** `/v2/juice/address/{p}/activity` (gateway allowlisted,
  limit ≤ 50, cursor `time.height.tx_index`): one paginated list of deposits,
  sends/receives and withdrawals with final states. Index rows gain `time`
  (live: production time; back-fill and already-indexed blocks: slot time).
  Credited deposits are indexed as L2 rows (burn ops, STX and FT; NFT TODO).
- **Schema**: additive only (`claims` table, new nullable columns on
  `deposits`/`batches`/`claims`/`blocks`, one-time fill from stored L1 bodies).
  **No data wipe.**
- Cost: ≈ 0.01 STX per claim from the L1 miner wallet; alert when < 2 STX.
- Tests: Rust `local_sequencer` 42 pass (claim decision: not committed / in
  window / ready / spent / revoked; daily cap; outbox done-after-nonce; claims
  dedupe + backoff; sweep threshold/cadence; forward amount; activity order,
  withdrawal states, cursor paging, journal-less mode). Gateway tests pass.
  Not run: a live L1 claim (first real one will be the 0.008 STX withdrawal in batch #1).

### Unified line: feat/juice-net-main (auto-claim + L2 tokens)

`feat/juice-net-main` = `feat/auto-claim` + `feat/l2-tokens`, plus:
- **FT auto-claim:** `withdraw-ft-asset` with the mapped L1 token (`l1_asset_contract`),
  the FT proof path, per-asset daily cap, pause, the challenge window and `is-leaf-spent`
  dedupe, sharing the committer outbox. NFT stays TODO.
- **Index:** L2 SIP-010 `transfer` calls are `ft-transfer` rows indexed for the recipient
  too (receives show). `ft-withdraw?` reads amount/asset from args 2/1. `DepositFt` burn
  ops are indexed. Back-fill can't verify FT withdrawals (no asset map there): they stay
  "unknown", and later STX ids in the block are searched over the possible range.
- **Activity:** every item has `asset` (`stx`/`ft`) and `asset_info {symbol, decimals,
  l1_contract, l2_contract}` (sBTC 8, USDCx 6, STX 6; unknown tokens null).
- **Data:** additive only (claims.kind/asset_l2/asset_l1 columns). No wipe from
  `81696e948`; existing claims read as STX.

### Reorg safety (feat/reorg-safety)

Two parts, both reusing the inherited machinery where it exists.

**1. Deposits follow Stacks/Bitcoin forks (fork-following instead of halting).**
- Lineage: every credited deposit now records the released L1 block it came from (`deposits.l1_height/l1_hash`), and every batch receipt its L1 height (`batches.receipt_l1_height`). Additive migrations; `meta.lineage_from` marks where lineage starts (older deposits can't be followed: a reorg reaching them halts).
- An L1 reorg below the released boundary that orphans **no** credited deposit and no receipt is followed silently: the released cursor moves back and the new branch is released normally (previously: durable halt). Orphaned batch receipts un-settle their batch; the committer reposts if it doesn't land again.
- An L1 reorg orphaning a **credited** deposit, with `JUICE_REORG_REWIND=1`: the journal writes a `rewinds` record (the explicit authorization to re-mine heights ≥ the L2 floor), deletes the orphaned deposits, un-assigns deposits from the orphaned slots (they're credited again), drops slots ≥ the first slot that credited an orphaned deposit and the L2 proposals anchored there, bumps the virtual slot **generation**, and sets a catch-up target past the old tip.
- **Reused, not new:** the slot thread extends the new slot fork past the old tip with empty slots. The inherited `DBBurnchainIndexer` (canonical = highest height; `process_reorg` flips `is_canonical`) and `find_chain_reorg` → coordinator then re-process sortitions on the new fork, exactly as Hiro's node followed an L1 fork when its burnchain *was* L1. L2 blocks anchored on orphaned slots fall off the canonical chain; their transactions are re-mined from the mempool on the new fork (those spending a vanished deposit fail).
- **New:** lineage, the journaled rewind, generation-aware slot hashes (gen 0 byte-identical to the old scheme), parent hash read from the journal, `take_staged` (a proposal built on an orphaned slot is never slotted), and replacement of an *unslotted* proposal only at heights ≥ the rewind floor.
- **Halts** (with a `JUICE-ALERT` line and optional webhook) instead of rewinding when:
  - the rewind would cross any posted batch (settled, or signed and possibly landing);
  - it exceeds `JUICE_REORG_MAX_L1_BLOCKS` (default 144) or `JUICE_REORG_MAX_SLOTS` (default 2400);
  - it reaches pre-lineage deposits, or changes the checkpoint;
  - `JUICE_REORG_REWIND` is off (the default).

**2. Dropped batch posts are reposted.**
- The outbox now records the batch's L1 target (height and id-header-hash). On each tick the committer reads its account nonce and the bridge's `last-l2-to` and decides (`outbox_action`):
  - **Landed** (bridge holds the range): wait for the receipt, never repost.
  - **Dropped** (nonce consumed, range not recorded): mark the batch dropped, alert, and post a fresh batch from `settled_to+1` against the current target with a fresh nonce.
  - **Replace** (not mined, target block orphaned): same, but the new tx reuses the nonce with fee ≥ old × 1.25 (`meta.rbf_min_fee`).
  - Otherwise rebroadcast the identical bytes, as before.
- The bridge's non-overlapping ranges and spend-once leaves keep a late-landing original from double-paying.

**Node-level e2e (2026-12-03, `ops/juice-box/tests/fork-rewind.py`, real `subnet-node` binary, mock L1 feed, 18/18):**
- Setup per run: deposit 5 STX to a user, deposit 2 STX to a throwaway key, that key sends the user 1000 uSTX on L2 (signed, chain id 0x55005500).
- Rewind ON: a longer competing L1 branch orphans both deposit blocks -> both L2 balances back to 0 (the transfer that spent an orphaned deposit is undone too), one `rewinds` row (`from_slot 3, old_last_slot 12, l2_floor 2, generation 1`, 2 orphaned deposits), deposit rows deleted, L2 keeps producing, a deposit on the new branch is credited once (7 STX).
- Rewind OFF: the same fork halts durably (`meta.halted`), the observer refuses the fork blocks with 409, no further L2 blocks, no rewind row.
- Not covered: re-mining an *independent* user tx (one not touching an orphaned deposit) onto the new fork, and a fork from a real L1 node (the feed is synthetic `/new_block` JSON through the authenticated observer).

## 2026-12-03 — next line (branch `feat/juice-net-next`)

`feat/juice-net-main` (auto-claim + L2 tokens) + `feat/reorg-safety` + skip-empty-blocks.

**Merge notes.**
- Schema is the union of both sides, all additive `add_column` (no wipe vs 54790ba2c). `deposits.l1_height` meant the same on both sides (the L1 block carrying the event); the deposit insert now also stores `l1_hash`, and the batch receipt sets both `l1_height/l1_txid/l1_time` (activity) and `receipt_l1_height/status` (reorg).
- One outbox, two kinds. `kind="claim"` keeps the claimer's check (leaf spent -> claimed; nonce consumed without paying, e.g. aborted because its batch was orphaned -> retry in 10 min; else rebroadcast). Commit-batch outboxes get `outbox_action` (Landed / Dropped / Replace / Rebroadcast). A claim never blocks a dropped batch: the next tick after the claim resolves posts the batch.
- `JUICE_REORG_REWIND` default stays OFF.

**Skip empty blocks (`JUICE_EMPTY_BLOCK_SECS`, default 60, 0 = off).** The slot loop still ticks every `JUICE_SLOT_MS`; it produces a slot only when the staged L2 block carries txs, a released L1 deposit waits to be credited, a tx was admitted to the mempool since the last slot (`LAST_MEMPOOL_ADMIT_MS` hook in `MemPoolDB::try_add_tx`), no slot time is recorded yet, or the heartbeat is due. Latency with activity is unchanged (next tick). Every produced block still has its one coinbase; withdrawals, batches, auto-claim, the index and rewinds see a normal (shorter) chain. Rewind catch-up slots are unaffected (they bypass the check).
- Measured (real binary, local disk): ~100 KB of data dir per empty L2 block (chainstate + MARF + sqlite WAL). Without skipping: 172,800 blocks/day ≈ 17 GB/day. With the 60 s heartbeat: 1,440 empty blocks/day ≈ 144 MB/day idle (~53 GB/year), plus one block per ~500 ms of real activity. Fork e2e saw 2-3 blocks in 12 s idle with a 5 s heartbeat (vs ~24), and a transfer sent while idle landed in 0.8-1.2 s.


# Clarity 6 VM port — local mockstack reproduction

Branch `feat/clarity6-vm`, based on `850b180`. This is a fresh-state node experiment, not an upgrade procedure for an existing chain.

## Exact VM

The root, `soar-db`, and `subnet-node` use stacks-core **4.1.0**, commit **982320e04d8b53b7f69cc5ba963ea3fc0d25cd1f**. The imported transaction validation crate uses that same commit. Release and read-only mainnet API observations are saved under `evidence/`.

The binary release number is **not** the active epoch: mainnet observed on 2026-12-02 runs **Epoch 4.0 / Clarity 6**. Release 4.1.0 also contains future Epoch 4.1 / Clarity 7, scheduled at Bitcoin height 979,500. This port deliberately selects Epoch40 and Clarity6, not `latest()`.

The language parser, type checker, evaluator, cryptographic builtins, asset allowance enforcement and native cost evaluator are upstream crates. There is no copied or stubbed Clarity 6 interpreter. The old CLI-only coverage hook was adapted separately; it is not VM execution code.

## Commands

```sh
cargo build --release --workspace
cargo build --release --workspace --features subnet-node/juice-local-sequencer
clarinet check --manifest-path vm-port/Clarinet.toml
cargo test --test clarity6_parity
cargo test -p stacks-subnets --lib -- chainstate:: clarity_vm:: --test-threads=4
cargo test -p subnet-node --features juice-local-sequencer -- burnchains::tests:: response_tests:: local_sequencer::tests:: operations::test:: tests::forking:: --test-threads=4
cargo test -p soar-db
python3 vm-port/mockstack-smoke.py
```

Rust is pinned to 1.100.1. Neither command sets `target-cpu=native`; source builds work on this Ivy Bridge CPU. The smoke script uses the already-installed JavaScript dependencies under `devnet/node_modules`; installing them with `npm ci --prefix devnet` does not run a devnet. The directory name comes from the earlier experiment.

The smoke script starts **one subnet node in mockstack mode**, with `juice-local-sequencer`, 500 ms slots, and microblock mining disabled. RPC/P2P/observers bind loopback. It injects a synthetic deposit event directly into the local mockstack observer to fund a public test key, then deploys and calls contracts locally. It does **not** start an L1 node, Docker, Bitcoin, or a bridge checkpoint worker, and does not broadcast outside this machine.

`settings/Devnet.toml` contains Clarinet's well-known public test mnemonic for static checking. The smoke signing key is also a public upstream test fixture. Neither is a wallet for real funds.

Raw logs, chain databases and every run's `result.json` are in ignored `artifacts/clarity6-smoke-*`. Successful evidence is copied into `evidence/` for the local commit. No public explorer can resolve these local transaction IDs.

## Runtime checks

- Deploy the exact Clarity 6 bytes checked by Clarinet; compare returned source byte for byte and record SHA-256.
- SIP-010 FT and SIP-009 NFT implementations; successful asset transfers and rejected allowance excess with unchanged balances/ownership.
- STX `as-contract?` / `with-stx` and FT `with-ft`; `current-contract`, `chain-id`, `stacks-block-height`, `stacks-block-time`, `to-consensus-buff?`, historical block/tenure lookup, and an upstream P-256 signature vector.
- Reject a future Clarity 7 deploy at Epoch 4.0.
- SIP-040 Originator mode: contract-owned transfers pass, uncovered origin-owned transfers abort without moving assets, and exact explicit origin allowances pass. NFT MaybeSent wire format and enforcement are covered in Rust.
- Withdraw STX through the Clarity 6 subnet boot contract, compare returned height to the receipt's full-anchor height, fetch the proof and independently verify the tagged SHA-512/256 Merkle path in JavaScript.
- Measure full-anchor observer arrival intervals. These include local execution, observer and scheduling delays; they are not finality or benchmark throughput.

## Differences that are intrinsic to this L2

| Surface | Chosen behavior |
|---|---|
| `chain-id` | `0x55005500` for this subnet; carried through the VM instead of the former erroneous hardcoded zero. L1 mainnet's `0x1` would break replay isolation. Transaction signature/network checks still bind the chain ID. |
| `is-in-mainnet` | False in mockstack, as on a test chain; configurable chain flag is passed through. |
| `stacks-block-height` | Full L2 anchor height; the same coordinate as withdrawal leaves and proof URLs. |
| `stacks-block-time` | Persisted synthetic slot timestamp, shared by miner and validator; integer seconds can repeat for 500 ms anchors. No evaluation-time wall clock. |
| `tenure-height` / `get-tenure-info?` | One synthetic L2 slot/anchor per tenure in this experiment. Not a Bitcoin tenure or Stacks signer tenure. |
| `burn-block-height`, burn hashes/times | Local synthetic sortition/slot data in mockstack. In the legacy L1 controller, the parent coordinate is Stacks L1 block height, not Bitcoin height. Do not use this prototype's values as Bitcoin finality. |
| Bitcoin burn spend, PoX payout information | Not available; existing optional queries return `none`. No fabricated Bitcoin spends or payout sets. |
| PoX and `with-pox` / `with-staking` | Builtin syntax and allowance logic are upstream Clarity 6. There is no L2 PoX-5 contract or Stacks staking system; calls to nonexistent PoX contracts fail normally. Activation heights are disabled and no PoX special handler is installed. This does not enable real staking. |
| Liquid STX supply / balances | L2 ledger, funded by accepted deposit events; not L1's liquid supply. |
| Legacy Clarity contracts | Versioned deployments through Clarity 6 use the upstream version-specific behavior. Contracts requesting version 7 are rejected at the current epoch. |
| Checkpoints | Local sequencing still works; the old L1 committer and the separate 20-block checkpoint worker are not automatically integrated into a production sequencer. No L1 integration was run in this task. |

All non-chain-context language behavior comes from the same released VM. This does not claim that an L2 has L1 Bitcoin/PoX consensus or mainnet security.

## Clarity 2 → 6 language changes

The complete native function/keyword availability difference from the pinned VM is generated in `language-delta.md`. Major semantic changes include versioned historical block/tenure access; replacement of unrestricted `as-contract` by allowance-scoped `as-contract?`; contract identity/time/hash and ASCII conversion; removal of `at-block` at the current epoch (including older contract versions); P-256 verification (Clarity 5 removes the Clarity 4 extra hashing step); native Merkle, Bitcoin-output, Ed25519 and public-key decompression helpers; and the Clarity 6 staking/PoX allowances.

Consensus execution limits match mainnet Epoch40: runtime 5,000,000,000; read count 30,000; read bytes 200,000,000; write count 15,000; write bytes 15,000,000. The upstream native `costs-5` evaluator is selected. Non-consensus resource/time budgets are unlimited for deterministic replay; introducing mempool execution deadlines is separate operational hardening.

## Before Stacks testnet

- Correct the legacy L1 committer's serialized-size minimum fee/fallback and replacement policy before using it with a real node.
- Choose and review the production bridge/checkpoint ABI, including 20-block checkpoint batching and withdrawal-root authentication; the legacy Hiro committer does not implement the new bridge draft.
- Persist the local sequencer/deposit cursor and recover safely across restart/reorg; the experimental cursor currently rejects gaps/reorgs and is held in memory.
- Establish sequencer consensus, authenticated parent event transport, deposit finality, reorg handling and checkpoint recovery. A single mockstack producer is not a decentralized or secured network.
- Define real parent/burn/tenure/PoX semantics and bridge safety limits before contracts rely on these context values.
- Add an explicit migration plan if retaining any old Clarity 2 database; this branch's genesis is Epoch40 and existing database migration is not implemented.
- Run the forbidden-for-this-task L1 integration checks later, with authorization. Current event/RPC compatibility was reviewed and tested with fixtures, not a live L1.

## Historical regression fixtures

The inherited library unit tests exercise historical epoch schedules, cost-voting contracts and microblocks. Their `cfg(test)` genesis remains Epoch20 and uses `tests/fixtures/subnet-clarity2.clar` from `850b180`; this lets those historical assertions run against the new upstream VM. The production library and binary always use Epoch40 and the real C6 boot source. `tests/clarity6_parity.rs` is an integration test (it links the production library without `cfg(test)`), and the mockstack smoke runs the release binary, so the C6 checks do not rely on that historical fixture. No external-L1 integration test is enabled by this setup.

The historical C2 fixture is byte-for-byte identical to its source in `850b180`, including one inherited trailing space; keep those source bytes intact.

# juice-net-contracts

Stacks contracts for **Juice net**: a fast Clarity layer (sub-second blocks, one sequencer) tethered to Stacks.

Status: **draft, not audited, not deployed.**

## juice-net-bridge

Holds every asset that lives on Juice net.

| Step | Who | What |
|---|---|---|
| Deposit | anyone | `deposit-stx` / `deposit-ft` lock funds here; the sequencer credits `l2-recipient` on Juice net |
| Commit | sequencer | `commit` posts each Juice net state root + withdrawal root, chained by height and parent |
| Withdraw | anyone (relayer) | `withdraw-stx` / `withdraw-ft` pay out a Merkle-proven withdrawal, after the challenge window |
| Pause | guardian or governor | `pause` freezes deposits, commits and withdrawals instantly |
| Unpause | governor (multisig) | `propose-unpause`, then `unpause` after 12 Bitcoin blocks; any `pause` cancels it |
| Rollback | governor, while paused | `rollback-to` drops bad commits; the sequencer continues from the last good one |

Safety rules:
- Withdrawals wait `challenge-blocks` Bitcoin blocks (default 6, min 3) after their commit, so watchers can pause a bad root.
- Per-asset daily withdrawal caps (`set-asset`); a cap of 0 freezes that asset.
- No sweep function: funds only leave through a proven withdrawal.
- Leaf = `sha256(0x00 || to-consensus-buff {id, recipient, asset, amount})`; inner node = `sha256(0x01 || left || right)`.

Open questions:
- Forced exit if the sequencer disappears or stays paused forever.
- Who the guardians are (indexer, watchers recomputing every block).
- Runes capsule pegging straight into the bridge.

## juice-net-subnet (Hiro subnet contract + Juice safety)

`contracts/juice-net-subnet.clar` is the bridge the **unchanged Hiro stacks-subnets node** drives: Hiro's `subnet.clar` (develop b0a7227, `reference/hiro-subnets/subnet.clar.mustache`) rendered for Juice net, plus our safety additions. Every function, argument, print event and error code the node uses is Hiro's. Our additions are marked `;; JUICE:` and are never called or read by the node. `contracts/subnet-traits.clar` is Hiro's mint-from-subnet trait, deployed next to it.

### What changed vs Hiro's subnet.clar
| Change | Why |
|---|---|
| Mustache filled: version 3.0.0 (metadata "juice-net"), mainnet SIP-009 / SIP-010 traits, `.subnet-traits` | Deployable as is |
| Clarity 4+ syntax: `current-contract`, `stacks-block-height`, `get-stacks-block-info?`, `as-contract?` with exact allowances (with-stx / with-ft / with-nft), `contract-of` in prints | Deployed unversioned on Stacks 4.1 (Clarity 7); `as-contract` no longer exists |
| `inner-withdraw-nft-asset` public -> private | Hiro's version could be called directly, skipping the allowed-contracts check |
| Pause: `pause` (guardian or admin, instant), `propose-unpause` + `unpause` (admin, 12 Bitcoin blocks later) | Stop money moving the moment a watcher sees a bad commit |
| Paused = no deposits, no withdrawals; **commits still allowed** | A failing commit would stall the node; pausing only needs to stop funds |
| Challenge window: withdrawals pay out `challenge-blocks` (default 6, min 3, max 1008) Bitcoin blocks after their withdrawal root was first committed | Time for a guardian to pause before a bad withdrawal pays |
| `revoke-withdrawal-root` (admin, while paused) | Rollback: a bad root stops paying out |
| Daily caps per asset (`set-daily-cap`; none = STX, some = FT), per 144 Bitcoin blocks; **no cap set = cannot withdraw** | A hack costs a day's cap, not the vault |
| `update-admin` only proposes; `accept-admin` completes | Two-step admin transfer, same signature as Hiro's |
| No sweep | Funds only leave through a proven withdrawal |

### Review chunks (line ranges in contracts/juice-net-subnet.clar)
| # | Lines | What | Origin |
|---|---|---|---|
| 1 | 1-33 | Header: what changed, Clarity 4+ notes | our addition |
| 2 | 34-69 | Contract address, version, Hiro error codes | Hiro (version filled, `current-contract`) |
| 3 | 70-81 | Juice error codes 100-109 | our addition |
| 4 | 83-96 | Commit maps, miner, admin, allowed contracts | Hiro |
| 5 | 97-115 | Juice constants and state (pause, window, caps, guardians, root heights) | our addition |
| 6 | 116-135 | Traits, get-version, update-miner | Hiro (traits filled) |
| 7 | 136-156 | update-admin (now proposes) + accept-admin | Hiro signature, our two-step |
| 8 | 157-211 | register-new-ft/nft-contract, is-miner, is-admin | Hiro |
| 9 | 212-287 | can-commit-block?, inner-commit-block (+ root burn height), commit-block | Hiro + our root-height line and commit-while-paused note |
| 10 | 288-386 | NFT transfer/mint helpers, deposit-nft-asset (+ pause check) | Hiro + `as-contract?` / pause |
| 11 | 387-503 | inner-withdraw-nft-asset (private), withdraw-nft-asset, transfer-without-mint | Hiro + `as-contract?` with-nft |
| 12 | 504-612 | FT transfer/mint helpers, deposit-ft-asset (+ pause check) | Hiro + `as-contract?` / pause |
| 13 | 613-722 | inner-withdraw-ft-asset (+ daily cap), withdraw-ft-asset | Hiro + cap + `as-contract?` with-ft |
| 14 | 723-819 | STX transfer, deposit-stx (+ pause), leaf-hash-withdraw-* | Hiro + pause |
| 15 | 820-856 | withdraw-stx (+ daily cap, `as-contract?` with-stx) | Hiro + cap |
| 16 | 857-951 | Merkle helpers, check-withdrawal-hashes (+ pause and challenge window), finish-withdraw | Hiro + our two guards |
| 17 | 952-1009 | Juice read-onlys, allowance-ok, spend-daily-cap | our addition |
| 18 | 1010-1085 | pause / propose-unpause / unpause / revoke-withdrawal-root / set-guardian / set-challenge-blocks / set-daily-cap | our addition |

Tests: `tests/juice-net-subnet.test.ts` (simnet; `contracts/mocks/mock-token.clar` is test-only).

Open questions:
- Hiro's node predates Nakamoto: confirm it reads `commit-block`'s `target-chain-tip` / `target-chain-height` as a Stacks block's id-header-hash / height on today's chain (the contract now uses `get-stacks-block-info?`).
- Commits while paused (chosen) vs blocked.
- Should `update-miner` also be delayed (a new miner can commit any root; the challenge window and guardians are the guard today).

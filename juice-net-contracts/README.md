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

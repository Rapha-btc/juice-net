# juice-net-bridge-v2: stxer mainnet-fork simulation

**107/107 passed** — https://stxer.xyz/simulations/mainnet/fc8df4dac197a62f72363b759de3437c

Harness: `simulations/simul-juice-net-bridge-v2.mjs` (nothing is broadcast).
Deploys the exact ship bytes as `SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-bridge-v2`
(plus the worthless `juice-net-test-token`), **unversioned**, reusing the live
`SPV9K21….subnet-traits`. Deploy bytes method: strip whole-line + trailing `;;`
comments → `clarinet format --stdin` → drop blank lines → trailing `"\n\n"`.

| Contract | Deploy bytes | sha256 | sha512/256 (`contract-hash?`) |
|---|---|---|---|
| juice-net-test-token | 1196 | `6ad0c67868ae45d2d6abd7861ecbd14aff9b2e7fe408d34eeb52e3d27e12e80a` | `09156899531246279353cbdf705c67887f40bdab1f6bc7c092165e6037ee4977` |
| juice-net-bridge-v2 | 33210 | `4c38e064dbefc302c525d8634781d7e0e68bc7a95f1fbf97e8d1735ba2cf96d1` | `6594e5368e0d327bb8c3ee4fbd826cf675ba16e8f46efc468e7fd992214d9e6c` |

On-chain `contract-hash?` equals the sha512/256 of the deploy bytes.

| Group | Pass |
|---|---|
| D deploy (exact ship bytes; live subnet-traits reused) | 7/7 |
| A admin setup | 7/7 |
| P deposits (unchanged events) | 4/4 |
| C commit-batch rules | 15/15 |
| H heartbeat | 6/6 |
| W withdrawals against batch roots | 20/20 |
| X pause, revoke, rewind | 20/20 |
| M two-step admin | 6/6 |
| N no admin path to the escrow (except the fenced sweep) | 5/5 |
| S dust-phase sweep (self-destructing) | 17/17 |

Covered: commit-batch tip/miner/range rules (past Stacks block + id-header-hash;
one per Stacks block and per burn block; strictly increasing, non-overlapping
ranges; no root reuse); heartbeat batches with the zero root; withdrawals proven
leaf → block root → batch root over a multi-block batch (incl. odd-row duplicate
path and an FT leaf), challenge window, height-outside-range (112), replay, daily
cap; pause (commits continue), revoke + `rewind-l2` + re-commit (revoked root
refused, corrected root pays); two-step admin; no admin path to the escrow
except the fenced dust-phase sweep (refused for strangers/guardians, before 144
burn blocks, FT before STX; happy path STX + FT; cancel; renounce). Sweep expiry
(+8640 burn blocks) is covered by the clarinet test.

Notes: Sweep expiry (deploy burn + 8640) is covered by the clarinet test 'expires ~60 days'; stxer advancing 8640 burn blocks is not run here

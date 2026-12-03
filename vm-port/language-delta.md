# Native availability: Clarity 2 → Clarity 6

Source: stacks-core 4.1.0 `clarity/src/vm/{functions/mod.rs,variables.rs}`; generated from the version gates, with future Clarity 7 excluded. All implementations are imported unchanged.

| Native | Clarity 6 change | Versions |
|---|---|---|
| `as-contract` | Removed for C6 contracts | 1–3 |
| `at-block` | Removed for C6 contracts | 1–4 |
| `get-block-info?` | Removed for C6 contracts | 1–2 |
| `get-stacks-block-info?` | Available | 3–current |
| `get-tenure-info?` | Available | 3–current |
| `contract-hash?` | Available | 4–current |
| `to-ascii?` | Available | 4–current |
| `restrict-assets?` | Available | 4–current |
| `as-contract?` | Available | 4–current |
| `with-stx` | Available | 4–current |
| `with-ft` | Available | 4–current |
| `with-nft` | Available | 4–current |
| `with-staking` | Available | 6–current |
| `with-pox` | Available | 6–current |
| `with-all-assets-unsafe` | Available | 4–current |
| `secp256r1-verify` | Available | 4–current |
| `verify-merkle-proof` | Available | 6–current |
| `get-bitcoin-tx-output?` | Available | 6–current |
| `ed25519-verify` | Available | 6–current |
| `secp256k1-decompress?` | Available | 6–current |
| `block-height` | Removed for C6 contracts | 1–2 |
| `stacks-block-height` | Available | 3–current |
| `tenure-height` | Available | 3–current |
| `stacks-block-time` | Available | 4–current |
| `current-contract` | Available | 4–current |

`with-stacking` existed in Clarity 4–5 only; Clarity 6 uses `with-staking` and `with-pox`. Older deployed versions retain upstream version-gated behavior. `to-consensus-buff?` already existed in Clarity 2; it is exercised explicitly by the smoke fixture. SIP-010/SIP-009 are contract interfaces and continue to use upstream trait analysis/dispatch.

Epoch-level restriction: `at-block` is also rejected for older Clarity versions once the current epoch disables historical execution; the adapter does not re-enable it. The historical at-block unit fixtures explicitly select Epoch21.

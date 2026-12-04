# Juice box sequencer — local rehearsal, not deployed

Canonical bridge: `juice-net-contracts/contracts/juice-net-subnet.clar`, merged
from **47c2f9cf7**. Its function/print ABI and deposit rules are unchanged.
There is no fake-only restriction or synthetic L2 gas allocation. The operator
plans dust/small real-asset testing; no public-chain operations were run here.
Fund L2 transaction fees through an ordinary L1 STX deposit.

## Batched settlement (feat/batch-settlement) — replaces per-block commits

The NEXT bridge is `juice-net-contracts/contracts/juice-net-bridge-v2.clar`, to be
deployed by account 0 as **`SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-bridge-v2`**
(it reuses the live `SPV9K21….subnet-traits`). The dry-run `juice-net-subnet` below
stays as is; a v2 bridge needs a fresh sequencer data dir (policy/contract change).

- **L2 speed is independent of L1.** Slots are produced every `JUICE_SLOT_MS`
  whatever L1 does. The brake (`JUICE_MAX_UNSETTLED_WITHDRAWAL_BLOCKS`, default 200;
  legacy name `JUICE_MAX_UNCOMMITTED`) counts only accepted blocks that carry
  withdrawals and aren't in a confirmed batch. Empty blocks never stall L2.
- **One `commit-batch` per Bitcoin burn block (Stacks tenure), only with pending
  withdrawals** (`JUICE_COMMIT_EVERY_BURN_BLOCKS`, default 1), otherwise a
  **heartbeat** every `JUICE_HEARTBEAT_SECS` (default 21600 = 6 h; 3600 for hourly)
  that anchors the L2 tip with the all-zero root. The bridge also refuses a
  second batch in the same Stacks block or burn block.
- **Batch root** = Merkle tree over the per-block withdrawal roots of the range's
  blocks that have withdrawals (height order), same node hash as the withdrawal
  tree (`sha512/256(0x01‖l‖r)`, odd rows duplicate). One withdrawal block ⇒ batch
  root = its block root. Ranges are strictly increasing; a withdrawal's `height`
  must lie in its batch's range; a leaf pays once overall.
- **Commit range:** `[settled_to + 1, highest accepted L2 block]`, at most
  `JUICE_MAX_BATCH_BLOCKS` (50,000) per batch. Every root comes from canonical L2
  headers; the batch's tip must equal the durable proposal at `l2-to`. Batch row +
  signed tx + cadence marks are fsynced before broadcast; retries reuse identical
  bytes; HTTP 200 is not settlement (the `batch-commit` print at 12-block depth is).

### Withdrawal proof (wallets)

`GET /v2/withdrawal/stx/<l2-height>/<sender>/<withdrawal-id>/<amount>` keeps its
path and fields (`withdrawal_root`, `withdrawal_leaf_hash`, `sibling_hashes`, all
Clarity-serialized hex). New optional field:

```json
"batch": { "id": 3, "l2_from": 9001, "l2_to": 9100, "root": "0x…32 bytes…" }
```

- **`batch` present:** the block is in a confirmed batch. `withdrawal_root` is the
  BATCH root and `sibling_hashes` already continues from the block root up to it
  (one list). Pass them to `withdraw-stx` as before.
- **`batch` absent:** `withdrawal_root` is the block root, which no L1 batch has
  committed yet; wallets show "waiting for L1 commit" and poll again. The challenge
  window then runs from the batch commit.

### Cost (fee floor 10,000 uSTX, cap 100,000 uSTX per commit)

| Load | commits/day | STX/day at floor | STX/day at cap |
|---|---|---|---|
| idle (heartbeats only) | 4 | 0.04 | 0.4 |
| 10 withdrawals/day spread out | ≤ 14 | ≤ 0.14 | ≤ 1.4 |
| worst case (withdrawals every tenure) | ≤ 144 + 4 | ≤ 1.48 | ≤ 14.8 |

(vs. ~one commit per Stacks block with per-block commits: ~100 STX/day.)

### Dust-phase emergency sweep (self-destructing backdoor)

While Juice net holds only dust, the bridge admin can recover the escrow if the
sequencer is lost: `propose-sweep(recipient)` only while paused →
`execute-sweep` (all STX) only ≥ 144 burn blocks later and still paused →
`sweep-ft` / `sweep-nft` per registered asset; `cancel-sweep` any time;
`renounce-sweep` disables it forever. It **expires by itself** at deploy burn
height + 8640 (~60 days). Guardians can't sweep. Read-only: `get-sweep-state`.

## Live bridge coordinates (provided by the operator)

- Bridge: `SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-subnet`
- Deployment Stacks height: **9,645,105**
- Authorized miner: `SP14DAV3ECWXAK5HXXY1XMF315EJTQE58CPQGAY12`

Set `JUICE_BRIDGE` to that principal and mount only its authorized miner key as
`l1-miner-key`; never commit the key. A complete replay from deployment starts
with `JUICE_L1_START_HEIGHT=9645104` and **that block's verified Nakamoto index-block
hash** as `JUICE_L1_START_HASH`. The height alone is insufficient: obtain the hash
and every subsequent event from the local L1/archive. Do not substitute a Bitcoin
height, bare header hash or today's tip, which could skip existing deposits.
These coordinates were supplied by the operator; this change made no mainnet
RPC calls and has not independently verified the deployed source/miner. The
runtime source-hash preflight still requires the reviewed actual source pin.

## Build and container

```sh
cargo build --release -p subnet-node --features juice-local-sequencer -j2
python3 ops/juice-box/build-image.py
```

Use the installed Rust toolchain, without `target-cpu=native`. The image uses
Ubuntu 24.04 and **includes python3**, used by the entrypoint and observer proxy.
The temporary Docker build context contains only the binary/runtime files, never
the full repo, runtime keys or artifacts. Compose caps the sequencer at **8 GiB
memory+swap / 2 CPUs**, drops capabilities and uses a read-only root, persistent
`/data`, tmpfs config and read-only secret mounts. UID 1000 must own the data dir.

Set `JUICE_DATA_DIR`, `JUICE_SECRETS_DIR`, `JUICE_L1_RPC`, `JUICE_BRIDGE`,
`JUICE_L1_START_HEIGHT`, `JUICE_L1_START_HASH`, `JUICE_BRIDGE_SOURCE_SHA256` and
`JUICE_OBSERVER_NETWORK=stx-juice_stacks`. Mount `l1-miner-key`, `l2-miner-key`,
`l2-peer-seed` and a random >=32-character URL-safe `observer-token` as files.
No key is supplied by the runtime. Keep the L1 bridge miner key exclusive to this
committer. The source SHA-256 pins the reviewed deployed bridge source; enabling
broadcasts checks it using only the explicitly configured L1 RPC.

The historical profile name `fake-mainnet` selects SP-address formatting and a
minimum 6 confirmations; it **does not restrict deposits**. The L2 uses its own
chain ID **0x55005500**, not Stacks mainnet chain ID 1. SP principals need L2
transactions with mainnet address formatting and that separate chain ID.

## Juice box observer layout

Compose publishes RPC **30443**, P2P **30444**, and authenticated observer **50303**
on **host loopback only**. The Python proxy reuses the same image with host
networking so it can bind the Docker gateway, **172.18.0.1:50302**. The L1 node
runs in a container on `stx-juice_stacks` and is configured with:

```toml
[[events_observer]]
endpoint = "172.18.0.1:50302"
events_keys = ["*"]
disable_retries = false
```

Set `JUICE_L1_OBSERVER_SOURCE` to that container's IP on `stx-juice_stacks`;
Compose passes it as `--allow-source`. Find it with `docker inspect` and refresh
it if the container IP changes. The shim rejects other source IPs with 403,
injects the bearer token, and forwards to **127.0.0.1:50303**. Direct observer
requests without the right token return 401. The proxy listener itself is an
unauthenticated trusted hop: keep the source restriction, and restrict host INPUT
for port 50302 to the L1 container as an additional boundary. Root/Docker access
and a compromised L1 container remain trusted; this is not cryptographic L1
verification. No host firewall was modified by these tests.

Standalone equivalent (run in the host namespace, secrets mounted outside repo):

```sh
python3 ops/juice-box/observer-proxy.py \
  --token-file /run/secrets/observer-token \
  --listen-addr 172.18.0.1 --listen-port 50302 \
  --allow-source "$L1_CONTAINER_IP" \
  --target-host 127.0.0.1 --target-port 50303
```

`--listen-addr` defaults to **127.0.0.1**; `--allow-source` can be repeated.
Core 4.1.0 has no outbound Authorization-header option. Its inbound RPC
`auth_token` does not authenticate outgoing callbacks. The shim preserves
rejection/outage status and ACKs only after durable sequencer acceptance.

## Persistence, finality and commits

Choose a trusted initial checkpoint immediately before bridge activation/deposits;
replay every canonical `/new_block` from its successor, including empty blocks.
Current stacks-core re-emits genesis on restart: events strictly before the
checkpoint are ignored without credit; a mismatching checkpoint or released
block still halts. Gaps return 409 and do not advance the cursor. The native
observer's durable retry queue handles downtime; late attachment needs a verified
complete archive. There is no historic-event reconstruction from `/v2/info`.

ACK follows SQLite WAL/FULL commit. Slots and deposit assignments share one
transaction. Recovery replays the indexer idempotently and recovers exact saved
anchor bodies; it must not re-mine a durable height, even when the settlement
backlog delays its slot. Policy changes require migration. A legacy data dir
without a journal is never silently reused. Back up the whole stopped data dir.

Default finality is **12 subsequent Stacks blocks**, not Bitcoin blocks. Nakamoto
blocks in the same tenure count separately. Shallow forks are replaced before
credit; forks crossing released state durably halt slots, credits and new
broadcasts. This is a risk policy, not irreversible Bitcoin finality. Guardian
pause and operator reconciliation are required after a deep fork.

Broadcasts default OFF (`JUICE_L1_BROADCAST=0`). Each five-argument Hiro commit
uses a released observer row's **Stacks height + index-block hash** (Nakamoto
`id-header-hash`), and requires that height to be **strictly below** the RPC tip.
No burn height or bare header hash is substituted. Signed bytes and nonce are
fsynced before broadcast; retries reuse them exactly. Only a matching confirmed
bridge print settles a root. A mempool acknowledgement is not settlement.

One outbox is in flight at a time. Polling defaults to 5 seconds
(`JUICE_L1_POLL_MS`, 100–60,000 ms); local integration uses 500 ms. Fee bounds
are 10,000–100,000 uSTX by default, including the serialized-byte floor.
Rejected/aborted transactions retain their outbox for reviewed recovery.
The unchanged ABI permits one commitment per L1 Stacks block, not a batch.
All roots queue; 200 unsettled roots throttle slot production. Sustained 500 ms
anchors cannot settle at that rate on slower L1 with this serialized protocol.

Pause allows commits but blocks new bridge deposits and withdrawals. Accepted
deposits still synchronize. The node does not submit withdrawals automatically.
L1 enforces root registration/revocation, the current challenge window in **burn
blocks**, and asset/day caps. Read `get-juice-config`, root registration height
and current burn height; simulate before withdrawal. Lowering the challenge setting
can shorten existing windows; node code cannot change the contract's policy.

For the FT loop, use **the same token contract principal on both layers**: Hiro's
L2 leaf hashes its token ID while the L1 verifier hashes the L1 token ID. Different
IDs require separately reviewed proof/mapping changes; no ABI change was made here.
See [RECOVERY.md](RECOVERY.md) for snapshots, restoration and failures. Automatic
RBF, aborted-outbox repair, deep-reorg reconciliation and pruning remain manual.

## Tests and isolated L1 rehearsal

```sh
cargo test -p subnet-node --features juice-local-sequencer -- --test-threads=1 --skip tests::l1_observer_test --skip tests::l1_multiparty --skip tests::l2_withdrawal
cargo test -p stacks-subnets --test clarity6_parity
npm test --prefix juice-net-contracts
python3 ops/juice-box/tests/packaging.py
```

The integration harness uses source-built **stacks-core 4.1.0 / 982320e04d** L1
and signer binaries at `artifacts/l1-core-build/target/release/`, Bitcoin 27
regtest and an internal Docker network with no Internet route. Run
`npm ci --prefix devnet` first. It never selects a public RPC.

```sh
python3 ops/juice-box/tests/local-l1.py artifacts/my-local-run
node ops/juice-box/tests/mine-local.cjs artifacts/my-local-run
# Separate terminal, in order:
node ops/juice-box/tests/bridge-loop.cjs artifacts/my-local-run bootstrap
node ops/juice-box/tests/bridge-loop.cjs artifacts/my-local-run setup
python3 ops/juice-box/tests/local-l2.py artifacts/my-local-run
node ops/juice-box/tests/bridge-loop.cjs artifacts/my-local-run l2-token
python3 ops/juice-box/tests/local-l2.py artifacts/my-local-run --broadcast
python3 ops/juice-box/tests/isolation.py artifacts/my-local-run
python3 ops/juice-box/tests/recovery-container.py artifacts/my-local-run
node ops/juice-box/tests/bridge-loop.cjs artifacts/my-local-run withdraw
node ops/juice-box/tests/validate-commits.cjs artifacts/my-local-run
python3 ops/juice-box/tests/local-l1.py artifacts/my-local-run --stop
```

The fixture uses one Stacks descendant for speed, leaving production minimums
unchanged. Upstream-style local sBTC stubs bootstrap PoX5; it stays within the
first epoch-4 reward cycle. This is not a full PoX5 bond lifecycle/sBTC test.
Two fresh Bitcoin blocks refresh the local miner's VRF tenure after L1 restart;
Bitcoin then pauses while real Nakamoto heartbeat blocks continue. Six later
burn blocks satisfy the bridge challenge. Loopback test forwarders are necessary
because Docker 27 does not publish ports on an internal-only network. Runtime
keys/archives stay in ignored `artifacts/`; only sanitized evidence is published.

## Public wallet RPC mode

Enable the separate, secret-free gateway with `docker compose --profile public-rpc
up -d`. Its upstream is the sequencer's private RPC, never the observer. It listens
on port **30445**, published on host loopback by default; put the existing HTTPS
reverse proxy in front of this port. Do not publish the raw node RPC or observer.
`JUICE_PUBLIC_RPC_BIND` can choose the host bind explicitly. No DNS/TLS deployment
or extension configuration change is performed by this repository change.

Only these operations are forwarded (all others return 404/unsupported method):

| Method | Path |
| --- | --- |
| GET | `/v2/info` |
| GET | `/v2/accounts/<principal>` (optional `proof=0/1`, `tip`) |
| POST | `/v2/transactions` — signed binary bytes, `application/octet-stream` |
| POST | `/v2/contracts/call-read/<address>/<contract>/<function>` — JSON |
| GET | `/v2/withdrawal/stx/<height>/<sender>/<id>/<amount>` |
| GET | `/v2/withdrawal/ft/<height>/<sender>/<id>/<token-address>/<token-name>/<amount>` |
| GET | `/v2/withdrawal/nft/<height>/<sender>/<id>/<token-address>/<token-name>/<id>` |

CORS permits public reads/signed submissions from the extension; no credentials,
cookies or authentication headers are forwarded. No transaction/body/address logs
are produced by the gateway. It has no signing keys or data-directory mount.
Read-only calls are limited to 64 KiB bodies, signed transactions to 2 MiB, responses
to 2 MiB, upstream timeouts to 10 seconds and concurrent connections to 16.

Default token buckets per **TCP peer**: 120 reads/minute (burst 20), 12 submissions/
minute (burst 4); process-wide limits are 10 times those rates/bursts. Limits are
configurable through `--read-per-minute` / `--submit-per-minute`, or Compose
`JUICE_RPC_READ_PER_MINUTE` / `JUICE_RPC_SUBMIT_PER_MINUTE`. Exhaustion returns
429 with `Retry-After`; busy connections return 503. IP tracking is bounded to 10,000
entries. Forwarded-IP headers are deliberately ignored to prevent spoofing.
Behind an HTTPS reverse proxy, apply per-client limits there as well: this
process sees the proxy as one peer and retains its shared/global limits. These
in-memory limits reset on process restart; a public deployment should retain
edge limits across backend restarts. This does not supply transaction status,
fee estimation, contract source/interfaces or an indexer API; they are outside
the requested allowlist.

Run `python3 ops/juice-box/tests/gateway.py` for allow/deny, framing, body limits,
CORS, header stripping, per-peer/global quotas and concurrency tests. The local
harness can start it with `local-gateway.py RUN_DIR`; set
`JUICE_USE_PUBLIC_GATEWAY=1` when running `bridge-loop.cjs` to route L2 account
reads, deployment/call submissions, read-only calls and proof fetches through it.

## Per-address L2 index (feat/l2-indexer)

Wallets need incoming transfers, the real status of a tx and where a withdrawal
landed (L2 height + withdrawal id, needed for its proof). The node RPC can't
answer that, so the sequencer keeps `juice-index.sqlite` next to its data dir
(WAL, `synchronous=FULL`), fed in-process from every block it processes, with
receipts. It's canonical only: a different block at an indexed height drops that
height and everything above it before recording the new one.

**Back-fill:** blocks processed before the index existed are filled from
chainstate on start, walking back from the first live block. Chainstate keeps
no receipts, so those rows have `status: "unknown"`, except withdrawals, which
are checked against the block's withdrawal Merkle tree: found = `success` with
its `withdrawal_id`, not found = `abort_by_response`.

Read-only HTTP on `JUICE_INDEX_PORT` (default 30446, same bind rule as the RPC;
the public gateway forwards to it with `--index-port`):

- `GET /v2/juice/address/{principal}/txs?limit=1..50&before=<height>`, newest
  first: `{"address", "results": [tx…], "next_before": height|null, "indexed_tip"}`.
- `GET /v2/juice/tx/{txid}` (0x optional): one tx, 404 if not indexed.

A tx object looks like this: `{txid, height, block_id, tx_index, sender, nonce, fee, status:
success|abort_by_response|abort_by_post_condition|unknown, type: transfer|withdraw|contract-call|smart-contract|coinbase,
recipient?, amount?, memo?, contract?, function?, withdrawals?: [{type, withdrawal_id, amount, nft_id?, asset_contract?}]}`.
Amounts and fees are strings in uSTX.

- `GET /v2/juice/address/{principal}/activity?limit=1..50&before=<cursor>` (default
  limit 20): ONE newest-first list for wallets, each item self-contained with its
  final status. `kind`: `deposit` (L1 txid/height/time, `confirmations`/`required`,
  `credited_height`), `send` / `receive` (txid, height, tx_index, time,
  counterparty, amount, fee, status), `withdrawal` (L2 tx, `withdrawal_id`,
  `batch {id, l2_from, l2_to, commit_stacks_height, commit_txid, commit_burn_height}`,
  `challenge_ends_burn`, `burn_height`, `state` waiting-batch / challenge / ready /
  claiming / claimed / revoked / failed, `claim_txid`), `call`. Order (time, L2
  height, tx_index); `next_before` = `"time.height.tx_index"` cursor. Deposits,
  batches and claims come from the sequencer journal (opened read-only).
- Every tx row now has `time` (unix seconds, the L2 block's production time;
  back-filled blocks use their slot time).

## Address stream: push instead of polling (feat/address-stream)

`GET /v2/juice/address/{principal}/stream` (public gateway, no query) is a
Server-Sent Events stream: the receiving wallet learns about its new L2 activity
about as soon as the block is indexed, instead of on its next poll.

```
retry: 3000
: ok

event: tx
data: {"txid":"0x…","height":20761,"kind":"transfer","asset":"stx","amount":"1"}

: ping
```

- One `event: tx` per newly indexed tx touching the address: sender or recipient
  of an STX/FT transfer, credited deposits (`kind: deposit`), withdrawals,
  contract calls. `asset` is `stx` or the L2 token contract; `amount` is a string
  in base units (absent for calls without one). The wallet then re-reads its
  balance and activity; the event carries no balance.
- `: ping` every 20 s; the stream closes after 30 min (EventSource reconnects).
- Source: the sequencer index's internal `GET /v2/juice/feed?after=<height>` on
  the index port (not routed publicly). The gateway polls it in ONE shared loop
  every 250 ms while at least one stream is open, starts at the tip (no history
  replay) and fans events out to subscribers. No per-connection index query.
- Limits: opening a stream costs one read token; events and pings cost nothing.
  At most 4 open streams per TCP peer and 500 in total (429 `Too many streams`).
  Streams give back their request slot, so they never starve normal reads. A
  client that falls 100 events behind misses some; its 10 s poll catches up.
- Behind the proxy every client is one TCP peer, so set
  `JUICE_RPC_CLIENT_IP_HEADER=X-Real-IP` (compose → `--client-ip-header`) and have
  nginx set that header: the per-client stream cap then keys on it. Only do this
  while port 30445 is reachable by the proxy alone (default loopback bind).
  Unset, the cap is per TCP peer. Other read/submit limits are unchanged.

**nginx on the juice box** (the `zz-juicenet` vhost; keep the rest as is). Add
this location *before* the generic one so streams aren't buffered or cut:

```nginx
location ~ ^/v2/juice/address/[A-Z0-9.\-_]+/stream$ {
    proxy_pass http://127.0.0.1:30445;
    proxy_http_version 1.1;
    proxy_set_header Connection "";
    proxy_set_header X-Real-IP $http_cf_connecting_ip;   # Cloudflare's client IP
    proxy_buffering off;
    proxy_cache off;
    proxy_read_timeout 120s;   # > the 20 s ping
    chunked_transfer_encoding on;
    add_header X-Accel-Buffering no;
}
```

Then `nginx -t && systemctl reload nginx`. Cloudflare (proxied record) passes
`text/event-stream` through unbuffered; its ~100 s idle limit is covered by the
20 s ping. Check: `curl -N https://juicenet.juiceofbtc.com/v2/juice/address/<SP…>/stream`
prints `: ok`, a `: ping` every 20 s, and an `event: tx` within ~1 s of a
transfer to that address.

## Auto-claim + daily fee sweep (feat/auto-claim)

Every L2 STX withdrawal is paid out on L1 by the sequencer itself: once its
block is in a confirmed batch, the root is registered on the bridge and the
challenge window has passed, the committer thread signs `withdraw-stx` with the
L1 miner key (`JUICE_L1_KEY_FILE`). The bridge pays the withdrawal's own
recipient; the miner only pays the fee. Rules: nothing while the bridge is
paused; over the daily cap = retry in an hour; at most one claim per Stacks
block; ONE outbox for batches and claims (one nonce owner, signed bytes fsynced
before broadcast, identical bytes on retry; a rejected claim is dropped and
retried, never blocking batches); `is-leaf-spent` is checked before signing and
the `claims` table never resets a key. Repeated failures (3+) log `JUICE-ALERT`.
FT withdrawals (sBTC / USDCx, feat/juice-net-main): auto-claimed with
`withdraw-ft-asset(<L1 token>, amount, recipient, id, height, none, none, root, leaf, siblings)`,
using the MAPPED L1 token from `JUICE_L1_ASSET_MAP` (never the L2 copy), the
FT proof path `/v2/withdrawal/ft/...`, and that asset's own daily cap
(`get-daily-cap (some <L1 token>)`). An FT whose L2 token isn't in the map is
never claimed. NFT withdrawals: TODO (not auto-claimed).

Fee sweep: the L2 block producer (`JUICE_NODE_KEY_FILE`) collects L2 fees. Every
`JUICE_FEE_SWEEP_SECS`, if its L2 balance ≥ `JUICE_FEE_SWEEP_MIN`, it withdraws
(balance − `JUICE_L2_FEE`) on L2 (nonce = account nonce + 1, after its next
coinbase; retried up to 40 times). Auto-claim pays it on L1 to the producer's
own address, then the claimed amount minus `JUICE_FORWARD_FEE` is sent on L1
to `JUICE_TREASURY`, signed by the same key.

| env | default | |
|---|---|---|
| `JUICE_AUTO_CLAIM` | `1` | `0` disables auto-claim and the sweep |
| `JUICE_CLAIM_FEE_FLOOR` / `JUICE_CLAIM_FEE_CAP` | `10000` / `100000` | uSTX per claim tx |
| `JUICE_FEE_SWEEP_SECS` | `86400` | sweep cadence |
| `JUICE_FEE_SWEEP_MIN` | `1000000` | min L2 producer balance (1 STX) |
| `JUICE_L2_FEE` | `400` | L2 fee of the sweep withdraw |
| `JUICE_FORWARD_FEE` | `10000` | L1 fee of the treasury forward |
| `JUICE_TREASURY` | `SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22` | chavita.btc |

**Cost:** ≈ 0.01 STX per claim (fee floor 10,000 uSTX), paid by the L1 miner
wallet `SP14DAV3ECWXAK5HXXY1XMF315EJTQE58CPQGAY12` (same wallet as batch
commits). Monitor its balance and alert when it is **< 2 STX**. The daily
forward costs the producer 0.01 STX on L1.

### Upgrade on the juice box (no data wipe)
1. `docker pull ghcr.io/rapha-btc/juice-net:<tag>` and check the digest. Set that image for all
   three services in `/opt/juice-net/docker-compose.yml`, and add
   `--index-port, "30446"` to the `public-rpc` command, as in this compose.
2. `docker compose --profile public-rpc up -d`. This recreates the sequencer and
   gateway; the data dir is kept, and the sequencer resumes from its journal.
3. Catch up L1 if the restart left a gap: `/opt/juice-net/replay-l1.sh <cursor+1>`.
4. The back-fill runs once in the background ("Juice index back-fill complete: N heights" in the logs).
5. Verify: `curl https://juicenet.juiceofbtc.com/v2/juice/address/<SP…>/txs?limit=5` returns
   200 with `indexed_tip` near `/v2/info`'s `stacks_tip_height`. Then
   `curl https://juicenet.juiceofbtc.com/v2/juice/tx/<txid>` returns the tx.


## Tokens on Juice net: sBTC and USDCx (feat/l2-tokens)

L1 tokens and their Juice net (L2) copies:

| Token | L1 contract (bridge escrow) | asset | decimals | L2 contract (Juice net) |
|---|---|---|---|---|
| sBTC | `SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token` | `sbtc-token` | 8 | `<OPERATOR>.sbtc-l2` |
| USDCx | `SP120SBRBQJ00MCWS7TM5R8WJNTTKD5K0HFRC2CNE.usdcx` | `usdcx-token` | 6 | `<OPERATOR>.usdcx-l2` |

`<OPERATOR>` = the SP address of `l2-miner-key` (`l2-operator.mjs address`). The L2
contracts are `juice-net-contracts/l2/{sbtc,usdcx}-l2.clar` (Hiro L2 FT pattern:
minted only by `deposit-from-burnchain` from the boot address, burned only via the
boot `.subnet` `ft-withdraw?`). `juice-net-contracts/l2/check.sh` compile-checks them.

**Why `JUICE_L1_ASSET_MAP` is required.** The L1 bridge checks an FT/NFT withdrawal
leaf against the **L1** token (`leaf-hash-withdraw-ft (contract-of ft-contract) …`),
while the L2 withdrawal event names the **L2** contract. Hiro only worked when both
layers used the same principal (same deployer and name), impossible for sBTC (an SM
multisig deployer). Every node therefore maps `<l2>=<l1>` inside the withdrawal leaf
(`src/clarity_vm/withdrawal.rs`, `leaf_asset_contract`). It is consensus-relevant:
the sequencer and every follower/validator must use the same map. Unmapped contracts
and STX are unchanged, so existing roots stay identical: **no data wipe**.

Set in `/opt/juice-net/.env` (after the operator address is known):

    JUICE_L1_ASSET_MAP=<OPERATOR>.sbtc-l2=SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token,<OPERATOR>.usdcx-l2=SP120SBRBQJ00MCWS7TM5R8WJNTTKD5K0HFRC2CNE.usdcx

### Bring-up (in this order)

1. **Image:** swap to the feat/l2-tokens image (no wipe), with `JUICE_L1_ASSET_MAP` set as above.
   The index's withdrawals now also carry `l1_asset_contract`.
2. **Operator address and funds** (run the helper in a throwaway node container; it
   reads `/run/secrets/l2-miner-key` and prints only addresses/txids):

       docker run --rm --network host -v /opt/juice-net/secrets:/run/secrets:ro \
         -v /opt/juice-net/l2:/l2:ro -v /opt/juice-net/l2-operator.mjs:/op.mjs:ro node:20-alpine \
         sh -c "cd /tmp && npm i -s @stacks/transactions@7.6.0 >/dev/null && cp /op.mjs . && node op.mjs address"

   Send ~0.1 STX on **L1** to that address. Then `node op.mjs deposit-l1 50000` (0.05 STX
   into the bridge for that same address) and wait ~12 Stacks blocks: `node op.mjs balance`
   shows its Juice net STX. That pays the two L2 deploy fees.
3. **Deploy on Juice net:** copy `l2/sbtc-l2.clar` and `l2/usdcx-l2.clar` to `/opt/juice-net/l2/`, then
   `node op.mjs deploy /l2/sbtc-l2.clar sbtc-l2` and `node op.mjs deploy /l2/usdcx-l2.clar usdcx-l2`.
   One at a time: each signs at the miner nonce + 2 (the next two nonces go to coinbases),
   waits until `/v2/contracts/interface/<OPERATOR>/<name>` answers, and re-signs on a miss
   (prints `deployed: true`; already-deployed names are skipped).
4. **Register on L1** (bridge admin = faktory-dao bot, account 0), dry run first:

       curl -s -X POST https://faktory-dao-backend.vercel.app/api/bot/init-juice-net \
         -H "Authorization: Bearer $CRON_SECRET" -H "Content-Type: application/json" \
         -d '{"dryRun":true,"registerFts":{"sbtcL2":"<OPERATOR>.sbtc-l2","usdcxL2":"<OPERATOR>.usdcx-l2"}}'

   then the same without `dryRun`. It calls `register-new-ft-contract` for each and
   sets their daily caps (default 0.001 BTC and 10 USDCx per 144 burn blocks). The
   node sees the `register-contract` prints and registers them in the L2 boot
   `.subnet` (`register-asset-contract`).
5. **Test with dust:** deposit a few sats of sBTC (`deposit-ft-asset`), see it on Juice
   net, withdraw (`ft-withdraw?` on L2, then the L1 claim / auto-claim).

### Wallet calls
- **Deposit (L1):** `juice-net-bridge-v2.deposit-ft-asset(<L1 token>, amount, me, none)`. Post-condition: me sends exactly `amount` of `<L1 token>::<asset>`.
- **Balance on Juice net:** `<OPERATOR>.sbtc-l2.get-balance(me)` / `usdcx-l2` through `/v2/contracts/call-read` (gateway allowlisted).
- **Send on Juice net:** `<OPERATOR>.sbtc-l2.transfer(amount, me, to, memo)`, chain id 0x55005500. Post-condition: me sends `amount` of `<OPERATOR>.sbtc-l2::sbtc-token`.
- **Withdraw step 1 (Juice net):** `SP000000000000000000002Q6VF78.subnet.ft-withdraw?(<OPERATOR>.sbtc-l2, amount, me)`.
- **Withdraw step 2 (L1, or auto-claim):** `withdraw-ft-asset(<L1 token>, amount, me, withdrawal-id, height, none, none, root, leaf, siblings)`. The proof comes from `/v2/withdrawal/ft/<height>/<me>/<id>/<OPERATOR>/sbtc-l2/<amount>`; the leaf already names the L1 token.

## Reorg safety

| Env | Default | Meaning |
|---|---|---|
| `JUICE_REORG_REWIND` | `0` | `1` = when an L1 reorg orphans a credited deposit, rewind L2 by forking the virtual slot chain (see FINDINGS). `0` = halt as before. Enable only after a local rehearsal. |
| `JUICE_REORG_MAX_L1_BLOCKS` | `144` | Most released L1 blocks a reorg may orphan and still be followed. |
| `JUICE_REORG_MAX_SLOTS` | `2400` | Most virtual slots (500 ms each) one rewind may undo. |
| `JUICE_EMPTY_BLOCK_SECS` | `60` | Skip empty L2 blocks: produce one only for txs, deposits, or this idle heartbeat. `0` = a block every slot (old behavior). |
| `JUICE_ALERT_WEBHOOK` | unset | Optional URL. Every alert is also POSTed as `{"text": ...}` (e.g. a Slack/Discord/Telegram relay). |

- Reorgs that orphan no credited deposit are always followed. Before this change they halted.
- Every rewind, halt or dropped batch logs a line starting with `JUICE-ALERT`. Find them with `docker logs juice-net-sequencer 2>&1 | grep JUICE-ALERT`.
- A rewind never crosses a posted batch (settled or signed); it halts instead, and the guardian should pause the bridge.
- A dropped commit-batch (nonce consumed without the range being recorded, or its target orphaned before it was mined) is reposted against the current target. A batch the bridge already holds is never reposted. Auto-claim txs share the outbox and keep their own check (paid -> claimed, aborted -> retried later).
- Fork e2e on the real binary: `python3 ops/juice-box/tests/fork-rewind.py target/release/subnet-node` (needs ports 30443/30444/50303 free and `node` + `juice-net-contracts/node_modules`; 22 checks incl. the miner's own tx at nonce+2, ~4 min).
- **When `JUICE_REORG_REWIND=1` is safe:** after the fork e2e passes on the exact image, with `JUICE_ALERT_WEBHOOK` set and a guardian able to pause. Keep it off while any L2 app holds value that a deposit rewind could unwind under users (a rewind re-mines L2 txs; ones spending an orphaned deposit fail). Deep reorgs below 6 confirmations are rare on Nakamoto; the default halt is the conservative choice for the dust phase.

### Upgrade to `feat/juice-net-next` (no data wipe vs 54790ba2c)
1. `docker pull ghcr.io/rapha-btc/juice-net:<tag>`, check the digest, set it for the sequencer and gateway services.
2. Optional env: `JUICE_EMPTY_BLOCK_SECS=60` (default). Leave `JUICE_REORG_REWIND` unset.
3. `docker compose --profile public-rpc up -d`. Migrations are additive; `meta.lineage_from` is set to the current released height on first start (reorgs reaching older deposits halt).
4. `/opt/juice-net/replay-l1.sh <cursor+1>` if the restart left an L1 gap.
5. Verify `/v2/info` `stacks_tip_height` advances about once a minute when idle and right away after a tx.

# Local reproduction

Only public upstream devnet keys and loopback transaction RPC URLs are used.
The legacy node's L1-event receiver itself binds all interfaces; isolate this host/port.

```sh
cargo build --release --workspace
# Also checked separately with the current stable release:
# rustup toolchain install 1.100.1 --profile minimal
# cargo +1.100.1 build --release --workspace --target-dir target/rust-current
npm ci --prefix devnet --ignore-scripts
bash devnet/start.sh
node devnet/probe.cjs setup
node devnet/probe.cjs loop
node devnet/probe.cjs traffic 80 250
python3 devnet/measure.py
```

`start.sh` requires the Docker image `blockstack/stacks-blockchain:2.4.0.0.0`; it pulls it automatically if absent.
The expected image digest is recorded in `FINDINGS.md`.
Raw node/observer logs, JSON events, configs, chain databases and `loop-result.json` live in ignored `artifacts/devnet/`.
The setup command verifies and skips identical contracts already deployed; the loop is intended for a fresh chain (it deploys `juice-probe` once).

For a 500ms attempt, keep L1 running, stop just the recorded subnet PID, wait until it has exited/released its ports, then:

```sh
python3 devnet/set-timing.py 500
# Foreground in another terminal:
target/release/subnet-node start --config artifacts/devnet/l2.toml
# Wait for /v2/info to catch up, then in the probe terminal:
node devnet/probe.cjs traffic 80 250
python3 devnet/measure.py START_UNIX_SECONDS END_UNIX_SECONDS
```

The three changed knobs are microblock frequency, wait before the first anchored block, and wait for microblocks; there is no independent 500ms finalized-block knob.
Use phase start/end timestamps to exclude setup/restarts from interval statistics.
Record the new PID in `artifacts/devnet/l2.pid` if restarting outside `start.sh`.
The traffic command submits real counter transactions and waits for the final transaction's anchored receipt.

```sh
bash devnet/stop.sh
# To repeat from scratch after stopping, remove only this stopped container:
docker rm juice-net-l1
# Archive (rather than overwrite) this run's state before starting again:
mv artifacts/devnet "artifacts/devnet-$(date +%s)"
```

Clarity 6 compatibility probe (expected failure, no source edits):

```sh
python3 devnet/prepare.py
python3 devnet/check-clarity6.py
clarinet check --manifest-path artifacts/clarity6/Clarinet.toml
```

Do not rerun `prepare.py` while measuring altered timings: it regenerates baseline configuration.

## Independent full anchors + Nakamoto (follow-up)

Use a fresh run directory and fresh L1 data; keep old captures separate. These are trusted-sequencer experiments, not a production subnet consensus protocol. Docker gateway `172.17.0.1` must exist (adjust the capture bind and `host.docker.internal` mapping together on other hosts). Only the node RPC/P2P ports are loopback-bound; the inherited subnet event receiver binds all interfaces and must be isolated from untrusted senders.

Build and render:

```sh
cargo +1.100.1 build --release -p subnet-node --features juice-local-sequencer --target-dir target/rust-current
npm ci --prefix devnet --ignore-scripts
export JUICE_RUN_DIR="$PWD/artifacts/nakamoto-final"
export JUICE_BRIDGE=juice-checkpoint-v4
python3 devnet/prepare-independent.py
```

In separate terminals with those same two exports:

```sh
# 1. Start the capture before nodes, keep this terminal running.
python3 devnet/observer-nakamoto.py
# 2. Start the experimental subnet in another terminal (fresh directory required).
JUICE_LOCAL_SEQUENCER=1 JUICE_SLOT_MS=500 target/rust-current/release/subnet-node start --config "$JUICE_RUN_DIR/independent.toml"
# 3. Start real Bitcoin / Stacks 3.3 / signer containers, then keep mining.
python3 devnet/start-nakamoto.py
node devnet/mine-nakamoto.cjs
```

`start-nakamoto.py` deliberately refuses an existing `artifacts/nakamoto/l1-manual` directory; archive stopped state before a repeat. It uses public Clarinet fixture keys, creates a Bitcoin 27 legacy wallet, seeds 101 blocks, and starts the official `3.3.0.0.6` node and `3.3.0.0.6.0` signer. `mine-nakamoto.cjs` signs a real PoX-4 registration, waits for stake before epoch 3, and stops before its 12-cycle lock expires. Epoch 3.0/3.3 activate at Bitcoin heights 142/148.

Wait for the deployment command to finish **before** starting the checkpoint worker; they use the same local miner key:

```sh
node devnet/deploy-batch.cjs
# Leave this worker running in its own terminal:
node devnet/checkpoint.cjs
# In the probe terminal:
node devnet/probe.cjs loop
node devnet/probe.cjs traffic 80 100
node devnet/outage.cjs
```

The bridge stores all 20 withdrawal roots in each batch; the proof endpoint is unchanged. The worker commits exactly 20 contiguous heights, records a signed outbox before sending, and treats confirmed L1 height as authoritative. Keep its signing key exclusive. It halts on contract/broadcast failures; inspect and resolve the retained outbox before restarting. A short L1 pause was tested; indefinite outages, nonce replacement and reorg recovery were not.

Stop the subnet with Ctrl-C, immediately run `python3 devnet/park-observer.py` in another terminal (the L1 dispatcher otherwise blocks waiting for its receiver), and let the worker drain every complete 20-block batch, then create `$JUICE_RUN_DIR/stop-checkpoint` and wait for worker exit. The incomplete final batch is intentionally not submitted. With the worker stopped and no outbox remaining:

```sh
node devnet/negative-checkpoints.cjs
python3 devnet/measure-independent.py
python3 devnet/render-test-fixtures.py
cargo +1.100.1 test --release -p subnet-node --features juice-local-sequencer --target-dir target/rust-current local_sequencer::tests -- --test-threads=1
```

`negative-checkpoints.cjs` checks miner authorization, empty-batch rejection, rollback of roots after a discontinuous-height batch, and withdrawal replay. Inspect real full blocks with `stacks-inspect decode-block FILE`, after downloading `/v2/blocks/<index-block-hash>`; this is not a microblock decoder.

Stop the miner script and capture with Ctrl-C, then `docker stop juice-net-nakamoto juice-net-signer juice-net-bitcoin`. Do not stop unrelated containers. No command in this follow-up uses public-chain transaction endpoints.

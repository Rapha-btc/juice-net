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

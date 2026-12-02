#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
test -x target/release/subnet-node
python3 devnet/prepare.py
mkdir -p artifacts/devnet/l1
nohup python3 devnet/observer.py > artifacts/devnet/observer.log 2>&1 &
echo $! > artifacts/devnet/observer.pid
nohup target/release/subnet-node start --config artifacts/devnet/l2.toml > artifacts/devnet/l2.log 2>&1 &
echo $! > artifacts/devnet/l2.pid
docker run -d --name juice-net-l1 --network host --mount "type=bind,src=$PWD/artifacts/devnet,dst=/juice-data" blockstack/stacks-blockchain:2.4.0.0.0 stacks-node start --config /juice-data/l1.toml

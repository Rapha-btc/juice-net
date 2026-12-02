#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
docker stop juice-net-l1
for service in l2 observer; do
  file="artifacts/devnet/$service.pid"
  if [ -f "$file" ]; then
    pid=$(cat "$file")
    if ps -p "$pid" -o args= | grep -qE '(subnet-node start --config artifacts/devnet/l2.toml|python3 devnet/observer.py)'; then
      kill "$pid"
    fi
  fi
done

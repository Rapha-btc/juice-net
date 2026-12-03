"""Build from an allowlisted context; never send repo artifacts/secrets to Docker."""
from pathlib import Path
import argparse, shutil, subprocess, tempfile
ROOT = Path(__file__).resolve().parents[2]
p = argparse.ArgumentParser(); p.add_argument('--tag', default='juice-net-sequencer:local'); a = p.parse_args()
with tempfile.TemporaryDirectory(prefix='juice-image-') as tmp:
    context = Path(tmp)
    for relative in ['target/release/subnet-node', 'ops/juice-box/entrypoint.py', 'ops/juice-box/observer-proxy.py', 'ops/juice-box/Dockerfile', 'ops/juice-box/rpc-gateway.py']:
        dest = context/relative; dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT/relative, dest)
    subprocess.run(['docker', 'build', '-f', 'ops/juice-box/Dockerfile', '-t', a.tag, str(context)], check=True)

"""Start exactly one loopback-only subnet node. Never starts or contacts an L1 node."""
from pathlib import Path
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
import json, os, subprocess, threading, time
root = Path(__file__).resolve().parents[1]
out = root / 'artifacts' / ('clarity6-smoke-' + str(time.time_ns()))
out.mkdir(parents=True)
# Public upstream LOCAL_TESTING fixture, not a live-network key.
key = '0916e2eb04b5702e0e946081829cee67d3bb76e1792af506646843db9252ff4101'
config = f'''[node]
working_dir = "{out}/state"
rpc_bind = "127.0.0.1:39443"
p2p_bind = "127.0.0.1:39444"
seed = "1010101010101010101010101010101010101010101010101010101010101010"
local_peer_seed = "2020202020202020202020202020202020202020202020202020202020202020"
mining_key = "{key}"
miner = true
mine_microblocks = false
wait_time_for_microblocks = 0
wait_before_first_anchored_block = 0
data_url = "http://127.0.0.1:39443"
p2p_address = "127.0.0.1:39444"
[burnchain]
chain = "mockstack"
mode = "subnet"
peer_host = "127.0.0.1"
rpc_port = 39499
first_burn_header_height = 1
contract_identifier = "ST000000000000000000002AMW42H.bridge"
observer_port = 39303
[[events_observer]]
endpoint = "127.0.0.1:39445"
retry_count = 1
events_keys = ["*"]
[miner]
first_attempt_time_ms = 100
subsequent_attempt_time_ms = 100
'''
(out / 'node.toml').write_text(config)
class Events(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def do_POST(self):
        record = {'received_at': time.time(), 'path': self.path,
                  'body': json.loads(self.rfile.read(int(self.headers['Content-Length'])))}
        with (out / 'events.jsonl').open('a') as f:
            f.write(json.dumps(record) + '\n')
        self.send_response(200); self.send_header('Content-Length', '2'); self.send_header('Connection', 'close'); self.end_headers(); self.wfile.write(b'{}'); self.close_connection = True
    def log_message(self, *args): pass
server = ThreadingHTTPServer(('127.0.0.1', 39445), Events)
threading.Thread(target=server.serve_forever, daemon=True).start()
env = {**os.environ, 'JUICE_LOCAL_SEQUENCER':'1', 'JUICE_SLOT_MS':'500', 'JUICE_SMOKE_DIR':str(out)}
print(out, flush=True)
with (out / 'node.log').open('w') as log:
    node = subprocess.Popen([str(root/'target/release/subnet-node'), 'start', '--config', str(out/'node.toml')], cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT)
    try:
        result = subprocess.run(['node', str(root/'vm-port/smoke.cjs')], cwd=root, env=env, timeout=180)
    finally:
        node.terminate()
        try: node.wait(timeout=10)
        except subprocess.TimeoutExpired: node.kill(); node.wait()
        server.shutdown(); server.server_close()
raise SystemExit(result.returncode)

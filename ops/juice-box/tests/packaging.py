"""Local-only runtime-config and trusted observer-shim tests (no Docker/L1)."""
import importlib.util
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import threading
import time
import tomllib
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import patch

OPS = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('entrypoint', OPS/'entrypoint.py')
entrypoint = importlib.util.module_from_spec(spec)
spec.loader.exec_module(entrypoint)


class Packaging(unittest.TestCase):
    def test_render_keeps_secrets_in_config_and_pins_loopback_ports(self):
        with tempfile.TemporaryDirectory() as tmp:
            key = Path(tmp)/'key'; key.write_text(secrets.token_hex(32)+'01')
            env = {'JUICE_DATA_DIR': tmp+'/space and "quote',
                   'JUICE_BRIDGE': 'SP000000000000000000002Q6VF78.juice-net-subnet',
                   'JUICE_NODE_KEY_FILE': str(key), 'JUICE_NODE_SEED_FILE': str(key)}
            with patch.dict(os.environ, env):
                config = tomllib.loads(entrypoint.render())
                self.assertEqual(config['node']['rpc_bind'], '127.0.0.1:30443')
                self.assertEqual(config['node']['p2p_bind'], '127.0.0.1:30444')
                self.assertFalse(config['node']['mine_microblocks'])
                self.assertEqual(config['node']['working_dir'], env['JUICE_DATA_DIR'])
                self.assertEqual(config['burnchain']['observer_port'], 50303)
                self.assertEqual(config['burnchain']['chain'], 'mockstack')
                self.assertEqual(config['node']['mining_key'], key.read_text())
                key.write_text('not-a-key')
                with self.assertRaises(ValueError): entrypoint.render()

    def test_shim_forwards_auth_and_never_hides_rejection_or_outage(self):
        token = secrets.token_urlsafe(32)
        calls = []

        class Target(BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers['Content-Length']))
                calls.append((self.headers.get('Authorization'), self.path, body))
                self.send_response(409); self.end_headers(); self.wfile.write(b'replay parent')
            def log_message(self, *_): pass

        target = HTTPServer(('127.0.0.1', 0), Target)
        thread = threading.Thread(target=target.serve_forever, daemon=True); thread.start()
        # Reserve then release a loopback port for the shim subprocess.
        probe = HTTPServer(('127.0.0.1', 0), Target); port = probe.server_port; probe.server_close()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/'token'; path.write_text(token); path.chmod(0o600)
            proc = subprocess.Popen(['python3', str(OPS/'observer-proxy.py'), '--token-file', str(path),
                '--listen-port', str(port), '--target-port', str(target.server_port)],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                payload = json.dumps({'block_height': 1}).encode()
                request = urllib.request.Request(f'http://127.0.0.1:{port}/new_block', data=payload)
                for _ in range(50):
                    try: urllib.request.urlopen(request, timeout=1)
                    except urllib.error.HTTPError as error:
                        self.assertEqual(error.code, 409); break
                    except urllib.error.URLError: time.sleep(.05)
                else: self.fail('shim did not start')
                self.assertEqual(calls, [('Bearer '+token, '/new_block', payload)])
                target.shutdown(); target.server_close(); thread.join()
                with self.assertRaises(urllib.error.HTTPError) as caught:
                    urllib.request.urlopen(request, timeout=2)
                self.assertEqual(caught.exception.code, 503)
            finally:
                proc.terminate(); proc.wait(timeout=5)
                target.shutdown(); target.server_close()


if __name__ == '__main__': unittest.main(verbosity=2)

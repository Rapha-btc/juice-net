"""Trusted local ingress shim for stacks-core 4.1 (no outbound custom headers).
No ACK until the authenticated sequencer durably accepts the event. Isolate
this listener to the L1 node's namespace/firewall; do not publish it remotely.
"""
import argparse, http.client, http.server, pathlib, json, ipaddress

def serve(port, target_port, token, target_host="127.0.0.1", listen_addr="127.0.0.1", allowed_sources=None):
    class Handler(http.server.BaseHTTPRequestHandler):
        def send_error(self, code, message=None, explain=None):
            data = json.dumps({"accepted":False,"status":code}).encode()
            self.send_response(code)
            self.send_header('Content-Type','application/json')
            self.send_header('Content-Length',str(len(data)))
            self.end_headers();self.wfile.write(data)
        def do_POST(self):
            if allowed_sources and self.client_address[0] not in allowed_sources:
                self.send_error(403);return
            try:
                size = int(self.headers.get('Content-Length', '-1'))
                if size < 0 or size > 64 * 1024 * 1024:
                    self.send_error(413); return
                body = self.rfile.read(size)
                conn = http.client.HTTPConnection(target_host, target_port, timeout=30)
                try:
                    conn.request('POST', self.path, body, {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token})
                    response = conn.getresponse(); response.read(); data = json.dumps({"accepted":response.status == 200}).encode()
                    self.send_response(response.status); self.send_header('Content-Type', 'application/json'); self.send_header('Content-Length', str(len(data))); self.end_headers(); self.wfile.write(data)
                finally:
                    conn.close()
            except (OSError, ValueError, http.client.HTTPException):
                self.send_error(503, 'Observer unavailable; retry')
        def log_message(self, *_): pass
    http.server.HTTPServer((listen_addr, port), Handler).serve_forever()
if __name__ == '__main__':
    p = argparse.ArgumentParser(); p.add_argument('--token-file', required=True); p.add_argument('--listen-port', type=int, default=50302); p.add_argument('--target-port', type=int, default=50303); p.add_argument('--target-host', default='127.0.0.1'); p.add_argument('--listen-addr', default='127.0.0.1'); p.add_argument('--allow-source', action='append', type=lambda s: str(ipaddress.ip_address(s)), help='Only accept this source IP; repeat for multiple trusted L1 nodes')
    a = p.parse_args(); token = pathlib.Path(a.token_file).read_text().strip()
    if len(token) < 32: raise ValueError('Token must be at least 32 characters')
    serve(a.listen_port, a.target_port, token, a.target_host, a.listen_addr, a.allow_source)

"""Trusted local ingress shim for stacks-core 4.1 (no outbound custom headers).
No ACK until the authenticated sequencer durably accepts the event. Isolate
this listener to the L1 node's namespace/firewall; do not publish it remotely.
"""
import argparse, http.client, http.server, pathlib

def serve(port, target_port, token):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            try:
                size = int(self.headers.get('Content-Length', '-1'))
                if size < 0 or size > 64 * 1024 * 1024:
                    self.send_error(413); return
                body = self.rfile.read(size)
                conn = http.client.HTTPConnection('127.0.0.1', target_port, timeout=30)
                try:
                    conn.request('POST', self.path, body, {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token})
                    response = conn.getresponse(); data = response.read()
                    self.send_response(response.status); self.send_header('Content-Length', str(len(data))); self.end_headers(); self.wfile.write(data)
                finally:
                    conn.close()
            except (OSError, ValueError, http.client.HTTPException):
                self.send_error(503, 'Observer unavailable; retry')
        def log_message(self, *_): pass
    http.server.HTTPServer(('127.0.0.1', port), Handler).serve_forever()
if __name__ == '__main__':
    p = argparse.ArgumentParser(); p.add_argument('--token-file', required=True); p.add_argument('--listen-port', type=int, default=50302); p.add_argument('--target-port', type=int, default=50303)
    a = p.parse_args(); token = pathlib.Path(a.token_file).read_text().strip()
    if len(token) < 32: raise ValueError('Token must be at least 32 characters')
    serve(a.listen_port, a.target_port, token)

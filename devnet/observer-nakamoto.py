"""Local Docker devnet capture; binds Docker gateway for L1, loopback for L2."""
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from pathlib import Path
import json, time, threading, os
out = Path(os.environ.get('JUICE_RUN_DIR','artifacts/nakamoto'))
out.mkdir(parents=True, exist_ok=True)
class Handler(BaseHTTPRequestHandler):
 protocol_version='HTTP/1.1'
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  with (out/f'{self.server.label}-events.jsonl').open('a') as f:
   f.write(json.dumps({'received_at':time.time(),'path':self.path,'body':body})+'\n')
  self.send_response(200); self.send_header('Content-Length','2'); self.end_headers(); self.wfile.write(b'{}')
 def log_message(self,*args): pass
for host,port,label in [('127.0.0.1',29445,'l2'),('172.17.0.1',29446,'l1')]:
 server=ThreadingHTTPServer((host,port),Handler); server.label=label
 threading.Thread(target=server.serve_forever,daemon=True).start()
threading.Event().wait()

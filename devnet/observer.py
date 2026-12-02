"""Record local node events with wall-clock arrival times; no remote calls."""
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from pathlib import Path
import json, time, threading
out = Path(__file__).resolve().parents[1]/'artifacts/devnet'
class Handler(BaseHTTPRequestHandler):
 protocol_version="HTTP/1.1"
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  with (out/f'{self.server.label}-events.jsonl').open('a') as f:
   f.write(json.dumps({'received_at':time.time(),'path':self.path,'body':body})+'\n')
  self.send_response(200); self.send_header('Content-Length','2'); self.end_headers(); self.wfile.write(b'{}')
 def log_message(self,*args): pass
for port,label in [(29445,'l2'),(29446,'l1')]:
 server=ThreadingHTTPServer(('127.0.0.1',port),Handler); server.label=label
 threading.Thread(target=server.serve_forever,daemon=True).start()
threading.Event().wait()

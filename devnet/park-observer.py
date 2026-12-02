"""After stopping L2, durably capture its L1 notifications so L1 can drain.
This does NOT credit deposits or mine L2 blocks; it is shutdown plumbing only.
The production solution is a durable, nonblocking event queue with replay.
"""
from http.server import ThreadingHTTPServer,BaseHTTPRequestHandler
from pathlib import Path
import os,json,time
out=Path(os.environ.get('JUICE_RUN_DIR','artifacts/nakamoto-final'))
class Handler(BaseHTTPRequestHandler):
 protocol_version='HTTP/1.1'
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  with (out/'parked-l1-events.jsonl').open('a') as f:
   f.write(json.dumps({'received_at':time.time(),'path':self.path,'body':body})+'\n');f.flush();os.fsync(f.fileno())
  self.send_response(200);self.send_header('Content-Length','2');self.end_headers();self.wfile.write(b'{}')
 def log_message(self,*args):pass
ThreadingHTTPServer(('172.17.0.1',29303),Handler).serve_forever()

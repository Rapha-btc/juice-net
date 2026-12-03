"""Test-only loopback gateway into Docker's internal network (no Internet route)."""
import ipaddress,select,socket,socketserver,sys
port=int(sys.argv[1]);host=sys.argv[2];target=int(sys.argv[3])
assert ipaddress.ip_address(host).is_private and not ipaddress.ip_address(host).is_loopback
class H(socketserver.BaseRequestHandler):
 def handle(self):
  try:
   with socket.create_connection((host,target),timeout=10) as remote:
    while True:
     ready,_,_=select.select([self.request,remote],[],[],30)
     if not ready:return
     for source in ready:
      data=source.recv(65536)
      if not data:return
      (remote if source is self.request else self.request).sendall(data)
  except OSError:return
class S(socketserver.ThreadingTCPServer):allow_reuse_address=True;daemon_threads=True
S(('127.0.0.1',port),H).serve_forever()

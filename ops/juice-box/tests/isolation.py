"""Check actual local container limits and namespace/auth boundaries, no public I/O."""
from pathlib import Path
import json, subprocess, sys
out=Path(sys.argv[1]).resolve()
m=json.loads((out/'containers.json').read_text());names=m['names']
def docker(*args):
    return subprocess.check_output(['docker',*args],text=True).strip()
seq=json.loads(docker('inspect',names['sequencer']))[0]
l1=json.loads(docker('inspect',names['l1']))[0]
assert seq['HostConfig']['Memory']==8589934592
assert seq['HostConfig']['MemorySwap']==8589934592
assert seq['HostConfig']['NanoCpus']==2000000000
assert not seq['HostConfig']['PortBindings']
ip=json.loads(docker('network','inspect',m['network']))[0]['IPAM']['Config'][0]['Gateway']
# A separate namespace on the SAME network must be rejected by the source allowlist.
probe='''import socket,sys,urllib.request,urllib.error,json
req=urllib.request.Request('http://'+sys.argv[1]+':50302/new_mempool_tx',data=b'[]')
try:urllib.request.urlopen(req,timeout=3)
except urllib.error.HTTPError as e:assert e.code==403,e.code
else:raise AssertionError('Shim accepted an untrusted source IP')
for headers in [{},{'Authorization':'Bearer incorrect-token'}]:
 req=urllib.request.Request('http://sequencer:50303/new_block',data=b'{}',headers=headers)
 try:urllib.request.urlopen(req,timeout=3)
 except urllib.error.HTTPError as e:assert e.code==401,e.code
 else:raise AssertionError('Observer accepted unauthenticated input')
print('untrusted namespace refused; direct observer requires token')'''
print(docker('run','--rm','--network',m['network'],'--entrypoint','python3','juice-net-sequencer:local','-c',probe,ip))
# The allowed L1 container can reach the gateway shim. Harmless callback only, no fabricated block.
trusted="import urllib.request; r=urllib.request.urlopen(urllib.request.Request('http://"+ip+":50302/new_mempool_tx',data=b'[]'),timeout=5);assert r.status==200;print('trusted namespace callback accepted')"
print(docker('exec',names['l1'],'python3','-c',trusted))
result={'passed':True,'memory':seq['HostConfig']['Memory'],'memory_swap':seq['HostConfig']['MemorySwap'],'cpus':2,'untrusted_shim_status':403,'missing_wrong_token_status':401,'trusted_callback_status':200}
(out/'isolation-result.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps(result))

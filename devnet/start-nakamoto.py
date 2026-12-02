"""Start a fresh, real Bitcoin + Stacks 3.3 + signer devnet, all local-only."""
from pathlib import Path
import subprocess as sp, json, urllib.request, time
root=Path(__file__).resolve().parents[1]; out=root/'artifacts/nakamoto/l1-manual'; cfg=root/'devnet/nakamoto'
assert not out.exists(), 'Use a fresh data directory; never silently reset an existing devnet'
out.mkdir(parents=True)
def run(*args): return sp.check_output(args,text=True).strip()
sp.run(['docker','network','create','juice-net-nakamoto'],stdout=sp.DEVNULL,check=False)
run('docker','run','-d','--name','juice-net-bitcoin','--network','juice-net-nakamoto','--user','0','-p','127.0.0.1:28143:28143','-p','127.0.0.1:28144:28144','-v',f'{cfg}/bitcoin.conf:/bitcoin.conf:ro','-v',f'{out}/bitcoin:/data','--entrypoint','/usr/local/bin/bitcoind','lncm/bitcoind:v27.2','-conf=/bitcoin.conf','-datadir=/data','-printtoconsole')
def btc(method,params):
 req=urllib.request.Request('http://127.0.0.1:28143',data=json.dumps({'jsonrpc':'1.0','id':1,'method':method,'params':params}).encode(),headers={'Authorization':'Basic ZGV2bmV0OmRldm5ldA==','Content-Type':'application/json'})
 r=json.load(urllib.request.urlopen(req,timeout=30)); assert not r.get('error'),r; return r['result']
for _ in range(30):
 try: btc('getblockcount',[]);break
 except Exception: time.sleep(1)
btc('createwallet',['',False,False,'',False,False])
btc('importpubkey',['0239810ebf35e6f6c26062c99f3e183708d377720617c90a986859ec9c95d00be9','',False])
btc('generatetoaddress',[101,'n3GRiDLKWuKLCw1DZmV75W1mE35qmW2tQm'])
run('docker','run','-d','--name','juice-net-nakamoto','--network','juice-net-nakamoto','--add-host','host.docker.internal:host-gateway','-p','127.0.0.1:28443:28443','-p','127.0.0.1:28444:28444','-e','BLOCKSTACK_USE_TEST_GENESIS_CHAINSTATE=1','-v',f'{cfg}/Stacks.toml:/Stacks.toml:ro','-v',f'{out}/stacks:/devnet','--entrypoint','stacks-node','ghcr.io/stacks-network/stacks-core:3.3.0.0.6-alpine','start','--config','/Stacks.toml')
run('docker','run','-d','--name','juice-net-signer','--network','juice-net-nakamoto','-v',f'{cfg}/Signer.toml:/Signer.toml:ro','-v',f'{out}/signer:/data','-w','/data','--entrypoint','stacks-signer','ghcr.io/stacks-network/stacks-signer:3.3.0.0.6.0-alpine','run','--config','/Signer.toml')
print('Local Nakamoto containers started; run mine-nakamoto.cjs next.')

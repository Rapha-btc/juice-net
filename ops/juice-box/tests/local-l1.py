"""Start an isolated, disposable Bitcoin + current stacks-core/signer devnet.
Only locally built binaries and an internal Docker network; no public RPC URLs.
Use --stop to remove ONLY the containers/network listed in this run's manifest.
"""
from pathlib import Path
import argparse,json,os,re,secrets,subprocess,time,tomllib,urllib.request
ROOT=Path(__file__).resolve().parents[3]
p=argparse.ArgumentParser();p.add_argument('run_dir');p.add_argument('--stop',action='store_true');a=p.parse_args();out=Path(a.run_dir).resolve()
def docker(*args):return subprocess.check_output(['docker',*args],text=True).strip()
if a.stop:
    for file in out.glob('forward-*.pid'):
        pid=int(file.read_text());cmd=Path(f'/proc/{pid}/cmdline')
        if cmd.exists() and b'tcp-forward.py' in cmd.read_bytes():os.kill(pid,15)
    manifest=json.loads((out/'containers.json').read_text())
    for name in reversed(manifest['containers']):subprocess.run(['docker','rm','-f',name],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    subprocess.run(['docker','network','rm',manifest['network']],stdout=subprocess.DEVNULL)
    raise SystemExit()
assert not out.exists(),'Fresh run directory required'
os.umask(0o077);out.mkdir(parents=True);(out/'secrets').mkdir();(out/'l1').mkdir();(out/'signer').mkdir();(out/'capture').mkdir();(out/'l2').mkdir()
for name in ['admin-key','l1-miner-key','l2-miner-key','l2-peer-seed']:(out/'secrets'/name).write_text(secrets.token_hex(32)+'01')
(out/'secrets/observer-token').write_text(secrets.token_urlsafe(32))
auth=secrets.token_urlsafe(32)
js="const fs=require('fs'),t=require('./devnet/node_modules/@stacks/transactions');let o={};for(let n of ['admin-key','l1-miner-key'])o[n]=t.getAddressFromPrivateKey(fs.readFileSync(process.argv[1]+'/secrets/'+n,'utf8').trim(),t.TransactionVersion.Testnet);console.log(JSON.stringify(o))"
addresses=json.loads(subprocess.check_output(['node','-e',js,str(out)],cwd=ROOT,text=True));(out/'addresses.json').write_text(json.dumps(addresses))
network='juice-local-'+secrets.token_hex(3);names={k:network+'-'+k for k in ['bitcoin','l1','signer','capture','sequencer','proxy']}
(out/'containers.json').write_text(json.dumps({'network':network,'containers':list(names.values()),'names':names},indent=2))
docker('network','create','--internal',network)
config=(ROOT/'devnet/nakamoto/Stacks.toml').read_text()
config=config.replace('juice-net-bitcoin',names['bitcoin']).replace('juice-net-signer',names['signer']).replace('"/devnet"','"/data"')
config=re.sub(r'\[\[events_observer\]\][\s\S]*?(?=^\[|\Z)',lambda m:m[0] if 'stackerdb' in m[0] else '',config,flags=re.M)
config=config.replace('rpc_ssl = false\n','').replace('wallet_name = ""','wallet_name = "miner"')
config=config.replace('[node]', '[node]\npox_5_sbtc_contract = '+json.dumps(addresses['admin-key']+'.sbtc-token')+'\npox_5_sbtc_registry_contract = '+json.dumps(addresses['admin-key']+'.sbtc-registry'),1)
config=config.replace('miner = true','event_dispatcher_blocking = false\nevent_dispatcher_queue_size = 1000\nminer = true',1)
config=config.replace('auth_token = "12345"','auth_token = '+json.dumps(auth))
config += '\n[[burnchain.epochs]]\nepoch_name = "3.4"\nstart_height = 150\n[[burnchain.epochs]]\nepoch_name = "4.0"\nstart_height = 162\n[[burnchain.epochs]]\nepoch_name = "4.1"\nstart_height = 1000000\n'
for address in addresses.values():config += f'\n[[ustx_balance]]\naddress = "{address}"\namount = 100000000000000\n'
config += f'\n[[events_observer]]\nendpoint = "{names["capture"]}:50304"\nevents_keys = ["*"]\ndisable_retries = false\n'
(out/'Stacks.toml').write_text(config)
signer=(ROOT/'devnet/nakamoto/Signer.toml').read_text().replace('juice-net-nakamoto',names['l1']).replace('auth_password = "12345"','auth_password = '+json.dumps(auth)).replace('"stacks-signer-0.sqlite"','"/data/signer.sqlite"')
(out/'Signer.toml').write_text(signer)
capture='''import http.server,json,os
class H(http.server.BaseHTTPRequestHandler):
 protocol_version="HTTP/1.1"
 def do_POST(self):
  body=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
  with open('/data/events.jsonl','a') as f:f.write(json.dumps({'path':self.path,'body':body})+'\\n');f.flush();os.fsync(f.fileno())
  self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length','2');self.end_headers();self.wfile.write(b'{}')
 def log_message(self,*args):pass
http.server.ThreadingHTTPServer(('0.0.0.0',50304),H).serve_forever()
'''
(out/'capture.py').write_text(capture)
image='juice-net-sequencer:local'
docker('run','-d','--name',names['capture'],'--network',network,'-v',f'{out}/capture:/data','-v',f'{out}/capture.py:/capture.py:ro','--entrypoint','python3',image,'/capture.py')
docker('run','-d','--name',names['bitcoin'],'--network',network,'--user','0','--tmpfs','/data:rw,size=256m','-p','127.0.0.1:38143:28143','-v',f'{ROOT}/devnet/nakamoto/bitcoin.conf:/bitcoin.conf:ro','--entrypoint','/usr/local/bin/bitcoind','lncm/bitcoind:v27.2','-conf=/bitcoin.conf','-datadir=/data','-printtoconsole')
def forward(name,port,target):
    ip=docker('inspect','--format','{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}',name)
    assert ip, 'Container exited before its network was ready; inspect its startup log'
    log=(out/f'forward-{port}.log').open('w')
    process=subprocess.Popen(['python3',str(ROOT/'ops/juice-box/tests/tcp-forward.py'),str(port),ip,str(target)],stdout=log,stderr=log,start_new_session=True)
    (out/f'forward-{port}.pid').write_text(str(process.pid))
forward(names['bitcoin'],38143,28143)
def btc(method,params):
 req=urllib.request.Request('http://127.0.0.1:38143',data=json.dumps({'jsonrpc':'1.0','id':1,'method':method,'params':params}).encode(),headers={'Authorization':'Basic ZGV2bmV0OmRldm5ldA==','Content-Type':'application/json'})
 r=json.load(urllib.request.urlopen(req,timeout=10));assert not r.get('error'),r;return r['result']
for _ in range(30):
 try:btc('getblockcount',[]);break
 except Exception:time.sleep(1)
btc('createwallet',['miner',False,False,'',False,False]);btc('importpubkey',['0239810ebf35e6f6c26062c99f3e183708d377720617c90a986859ec9c95d00be9','',False]);btc('generatetoaddress',[101,'n3GRiDLKWuKLCw1DZmV75W1mE35qmW2tQm'])
binaries=ROOT/'artifacts/l1-core-build/target/release'
for binary in ['stacks-node','stacks-signer']:assert (binaries/binary).exists(),'Build portable current stacks-core binaries first'
docker('run','-d','--name',names['l1'],'--network',network,'-p','127.0.0.1:38443:28443','-e','BLOCKSTACK_USE_TEST_GENESIS_CHAINSTATE=1','-v',f'{out}/Stacks.toml:/Stacks.toml:ro','-v',f'{out}/l1:/data','-v',f'{binaries}/stacks-node:/usr/local/bin/stacks-node:ro','--entrypoint','stacks-node',image,'start','--config','/Stacks.toml')
docker('run','-d','--name',names['signer'],'--network',network,'-v',f'{out}/Signer.toml:/Signer.toml:ro','-v',f'{out}/signer:/data','-v',f'{binaries}/stacks-signer:/usr/local/bin/stacks-signer:ro','--entrypoint','stacks-signer',image,'run','--config','/Signer.toml')
forward(names['l1'],38443,28443)
print(json.dumps({'run_dir':str(out),'network':network,'l1_rpc':'http://127.0.0.1:38443'}))

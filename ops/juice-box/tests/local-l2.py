"""Attach the capped sequencer and authenticated proxy to the local L1 test only."""
from pathlib import Path
import argparse,json,os,subprocess
ROOT=Path(__file__).resolve().parents[3]
p=argparse.ArgumentParser();p.add_argument('run_dir');p.add_argument('--broadcast',action='store_true');p.add_argument('--restart',action='store_true');p.add_argument('--attach',action='store_true');p.add_argument('--restore-dir');a=p.parse_args();out=Path(a.run_dir).resolve()
m=json.loads((out/'containers.json').read_text());n=m['names'];network=m['network'];addresses=json.loads((out/'addresses.json').read_text());checkpoint=json.loads((out/'checkpoint.json').read_text())
def docker(*args):return subprocess.check_output(['docker',*args],text=True).strip()
attach=a.attach or not (a.broadcast or a.restart)
gateway=json.loads(docker('network','inspect',network))[0]['IPAM']['Config'][0]['Gateway']
if attach:
    config=(out/'Stacks.toml').read_text()
    endpoint='endpoint = "'+gateway+':50302"'
    if 'endpoint = "127.0.0.1:50302"' in config:
        config=config.replace('endpoint = "127.0.0.1:50302"',endpoint)
    elif endpoint not in config:
        config+='\n[[events_observer]]\n'+endpoint+'\nevents_keys = ["*"]\ndisable_retries = false\n'
    (out/'Stacks.toml').write_text(config)
    docker('restart',n['l1'])
for service in ['sequencer','proxy']:
    if n[service] in docker('ps','-a','--format','{{.Names}}').splitlines():docker('rm','-f',n[service])
bridge=(out/'bridge-name').read_text().strip() if (out/'bridge-name').exists() else 'juice-net-subnet'
env={
 'JUICE_DATA_DIR':'/data','JUICE_CONTAINER_ISOLATED':'1','JUICE_LOCAL_SEQUENCER':'1','JUICE_SEQUENCER_PROFILE':'fake-testnet',
 'JUICE_SLOT_MS':'500','JUICE_L1_POLL_MS':'500','JUICE_L1_CONFIRMATIONS':'1','JUICE_MAX_UNCOMMITTED':'200','JUICE_L1_NETWORK':'testnet',
 'JUICE_L1_RPC':f'http://{n["l1"]}:28443','JUICE_BRIDGE':addresses['admin-key']+'.'+bridge,
 'JUICE_L1_START_HEIGHT':str(checkpoint['height']),'JUICE_L1_START_HASH':checkpoint['hash'],
 'JUICE_OBSERVER_TOKEN_FILE':'/run/secrets/observer-token','JUICE_L1_KEY_FILE':'/run/secrets/l1-miner-key',
 'JUICE_NODE_KEY_FILE':'/run/secrets/l2-miner-key','JUICE_NODE_SEED_FILE':'/run/secrets/l2-peer-seed',
 'JUICE_BRIDGE_SOURCE_SHA256':(out/'bridge.sha256').read_text().strip(),
 'JUICE_L1_BROADCAST':'1' if a.broadcast else '0','STACKS_EVENT_OBSERVER':n['capture']+':50304'}
data=Path(a.restore_dir).resolve() if a.restore_dir else out/'l2'
args=['run','-d','--name',n['sequencer'],'--network',network,'--network-alias','sequencer','--memory','8g','--memory-swap','8g','--cpus','2','--read-only','--cap-drop','ALL','--security-opt','no-new-privileges','--tmpfs','/run/juice:uid=1000,gid=1000,mode=0700','--tmpfs','/tmp:uid=1000,gid=1000,mode=0700,size=256m','-v',str(data)+':/data','-v',str(out/'secrets')+':/run/secrets:ro']
for k,v in env.items():args += ['-e',k+'='+v]
docker(*args,'juice-net-sequencer:local')
ip=docker('inspect','--format','{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}',n['sequencer'])
l1_ip=json.loads(docker('inspect',n['l1']))[0]['NetworkSettings']['Networks'][network]['IPAddress']
docker('run','-d','--name',n['proxy'],'--network','host','--read-only','--cap-drop','ALL','--security-opt','no-new-privileges','-v',f'{out}/secrets:/run/secrets:ro','--entrypoint','python3','juice-net-sequencer:local','/usr/local/bin/juice-observer-proxy','--token-file','/run/secrets/observer-token','--listen-addr',gateway,'--allow-source',l1_ip,'--target-host',ip)
# On replacement Docker may assign another IP: stop only our prior test gateway.
pidfile=out/'forward-30443.pid'
if pidfile.exists():
    pid=int(pidfile.read_text())
    cmd=Path(f'/proc/{pid}/cmdline')
    if cmd.exists() and b'tcp-forward.py' in cmd.read_bytes():os.kill(pid,15)
log=(out/'forward-30443.log').open('w')
process=subprocess.Popen(['python3',str(ROOT/'ops/juice-box/tests/tcp-forward.py'),'30443',ip,'30443'],stdout=log,stderr=log,start_new_session=True);pidfile.write_text(str(process.pid))
print(json.dumps({'sequencer':n['sequencer'],'rpc':'http://127.0.0.1:30443','broadcast':a.broadcast,'memory':8589934592,'cpus':2,'confirmations':1}))

# Replay any events emitted between the checkpoint and attaching the observer.
# This uses the local native L1 capture, not fabricated deposit events.
import time,urllib.request,urllib.error
for _ in range(100):
    try:
        urllib.request.urlopen('http://127.0.0.1:30443/v2/info',timeout=2);break
    except Exception:time.sleep(.2)
else:raise RuntimeError('Sequencer failed to start')
if attach:
    token=(out/'secrets/observer-token').read_text().strip()
    records=[json.loads(line) for line in (out/'capture/events.jsonl').read_text().splitlines()]
    for record in records:
        if record['path']!='/new_block' or record['body']['block_height']<=checkpoint['height']:continue
        if not any(tx.get('raw_tx','').startswith('0x8080000000') for tx in record['body'].get('transactions',[])):continue
        req=urllib.request.Request('http://'+ip+':50303/new_block',data=json.dumps(record['body']).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+token})
        with urllib.request.urlopen(req,timeout=10) as response:assert response.status==200
    # Two fresh burn blocks let the restarted L1 miner refresh its VRF tenure.
    (out/'l1-attached').write_text('1')
    (out/'pause-mining').unlink(missing_ok=True)

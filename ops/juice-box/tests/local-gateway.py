"""Start only the public RPC gateway on the disposable internal test network."""
from pathlib import Path
import json,os,subprocess,sys
ROOT=Path(__file__).resolve().parents[3];out=Path(sys.argv[1]).resolve()
m=json.loads((out/'containers.json').read_text());name=m['network']+'-gateway'
def docker(*args):return subprocess.check_output(['docker',*args],text=True).strip()
if name in docker('ps','-a','--format','{{.Names}}').splitlines():docker('rm','-f',name)
docker('run','-d','--name',name,'--network',m['network'],'--read-only','--cap-drop','ALL','--security-opt','no-new-privileges','--memory','256m','--cpus','.5','--pids-limit','64','--entrypoint','python3','juice-net-sequencer:local','/usr/local/bin/juice-rpc-gateway','--listen-addr','0.0.0.0','--target-host','sequencer')
if name not in m['containers']:m['containers'].append(name)
m['names']['gateway']=name;(out/'containers.json').write_text(json.dumps(m,indent=2)+'\n')
ip=json.loads(docker('inspect',name))[0]['NetworkSettings']['Networks'][m['network']]['IPAddress']
pidfile=out/'forward-30445.pid'
if pidfile.exists():
    pid=int(pidfile.read_text());cmd=Path(f'/proc/{pid}/cmdline')
    if cmd.exists() and b'tcp-forward.py' in cmd.read_bytes():os.kill(pid,15)
log=(out/'forward-30445.log').open('w')
process=subprocess.Popen(['python3',str(ROOT/'ops/juice-box/tests/tcp-forward.py'),'30445',ip,'30445'],stdout=log,stderr=log,start_new_session=True);pidfile.write_text(str(process.pid))
print(json.dumps({'gateway':'http://127.0.0.1:30445','upstream':'sequencer:30443','keys_mounted':False}))

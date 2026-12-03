"""SIGKILL + full-directory backup/restore of the disposable real-L1 test node."""
from pathlib import Path
import json,runpy,subprocess,sys,time,urllib.request
ROOT=Path(__file__).resolve().parents[3];out=Path(sys.argv[1]).resolve()
recover=runpy.run_path(str(ROOT/'ops/juice-box/recovery.py'))
names=json.loads((out/'containers.json').read_text())['names']
source=out/'l2';backup=out/'snapshot';destination=out/'restored'
for _ in range(300):
    before=recover['status'](source)
    if before['outbox'] and before['unsettled_roots']>=200:break
    time.sleep(.2)
else:raise AssertionError('Need an actual pending signed outbox before killing')
subprocess.run(['docker','kill',names['sequencer']],check=True,stdout=subprocess.DEVNULL)
# Snapshot after death captures the exact durable cursor, not a pre-kill race.
killed=recover['status'](source)
assert killed['outbox'], 'Outbox settled at kill; retry deliberately with a new run'
snapshot=recover['snapshot'](source,backup)
recover['restore'](backup,destination)
assert recover['status'](destination)==killed
(out/'recovery-before.json').write_text(json.dumps(killed,indent=2)+'\n')
print(json.dumps({'killed_with_pending_outbox':killed['outbox']['txid'],'snapshot_files':snapshot['files'],'restore_identical':True}),flush=True)
subprocess.run(['python3',str(ROOT/'ops/juice-box/tests/local-l2.py'),str(out),'--broadcast','--restore-dir',str(destination)],check=True)
end=time.time()+120
while time.time()<end:
    after=recover['status'](destination)
    if not after['halted'] and int(after['released'])>int(killed['released']) and (not after['outbox'] or after['outbox']['txid']!=killed['outbox']['txid']):break
    time.sleep(.5)
else:raise AssertionError('Restored cursor/outbox did not progress')
# Existing withdrawal burned 100 out of a single 1000-unit deposit.
address=json.loads((out/'addresses.json').read_text())['admin-key']
principal=subprocess.check_output(['node','-e',"const t=require('./devnet/node_modules/@stacks/transactions');process.stdout.write(t.cvToHex(t.standardPrincipalCV(process.argv[1])))",address],cwd=ROOT,text=True)
body=json.dumps({'sender':address,'arguments':[principal]}).encode()
req=urllib.request.Request(f'http://127.0.0.1:30443/v2/contracts/call-read/{address}/juice-net-test-token/balance',data=body,headers={'Content-Type':'application/json'})
result=json.load(urllib.request.urlopen(req,timeout=5))
assert result['okay'] and result['result']=='0x01'+format(900,'032x'),result
record={'passed':True,'sigkill':True,'full_backlog_before':killed['unsettled_roots'],'pending_txid':killed['outbox']['txid'],'same_snapshot_state':True,'l2_balance_after':900,'released_before':int(killed['released']),'released_after':int(after['released']),'halted':after['halted'],'snapshot_files':snapshot['files']}
(out/'recovery-result.json').write_text(json.dumps(record,indent=2)+'\n')
print(json.dumps(record))

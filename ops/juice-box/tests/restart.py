"""One local mockstack node, authenticated synthetic L1 events, two SIGKILLs.
No L1 node, external network, Docker or real keys. Evidence omits all secrets.
"""
from pathlib import Path
import json, os, secrets, sqlite3, subprocess, time, urllib.request, urllib.error
ROOT=Path(__file__).resolve().parents[3]
OUT=ROOT/'artifacts'/('sequencer-restart-'+str(time.time_ns())); OUT.mkdir(parents=True)
os.umask(0o077)
for name in ['holder-key','l2-key','seed','l1-key']:(OUT/name).write_text(secrets.token_hex(32)+'01')
TOKEN=secrets.token_urlsafe(32); (OUT/'observer-token').write_text(TOKEN)
config=f'''[node]
working_dir = "{OUT}/state"
rpc_bind = "127.0.0.1:39453"
p2p_bind = "127.0.0.1:39454"
data_url = "http://127.0.0.1:39453"
p2p_address = "127.0.0.1:39454"
seed = "{(OUT/'seed').read_text()}"
local_peer_seed = "{(OUT/'seed').read_text()}"
mining_key = "{(OUT/'l2-key').read_text()}"
miner = true
mine_microblocks = false
wait_time_for_microblocks = 0
wait_before_first_anchored_block = 0
[burnchain]
chain = "mockstack"
mode = "subnet"
peer_host = "127.0.0.1"
rpc_port = 9
first_burn_header_height = 1
contract_identifier = "SP000000000000000000002Q6VF78.bridge"
observer_port = 39313
[miner]
first_attempt_time_ms = 100
subsequent_attempt_time_ms = 100
'''
(OUT/'node.toml').write_text(config)
ENV={**os.environ,'JUICE_LOCAL_SEQUENCER':'1','JUICE_SEQUENCER_PROFILE':'fake-mainnet','JUICE_SLOT_MS':'500','JUICE_L1_CONFIRMATIONS':'6','JUICE_L1_START_HEIGHT':'0','JUICE_L1_START_HASH':'00'*32,'JUICE_L1_KEY_FILE':str(OUT/'l1-key'),'JUICE_L1_RPC':'http://127.0.0.1:9','JUICE_L1_BROADCAST':'0','JUICE_OBSERVER_TOKEN_FILE':str(OUT/'observer-token'),'JUICE_TEST_DIR':str(OUT)}
def js(action):return json.loads(subprocess.check_output(['node',str(Path(__file__).with_name('fixture.cjs')),action],env=ENV))
F=js('fixtures'); address=F['address']; report={'address':address,'checks':{},'transactions':[]}; node=None; logs=[]
def request(path,body=None,port=39453,token=None):
    headers={'Content-Type':'application/json'}
    if token:headers['Authorization']='Bearer '+token
    r=urllib.request.Request(f'http://127.0.0.1:{port}'+path,data=json.dumps(body).encode() if body is not None else None,headers=headers)
    with urllib.request.urlopen(r,timeout=5) as res:
        b=res.read();return json.loads(b) if b and b!=b'OK' else None
def until(fn):
    end=time.time()+60; last=None
    while time.time()<end:
        try:
            value=fn()
            if value:return value
        except Exception as e:last=str(e)
        time.sleep(.2)
    raise AssertionError('timeout '+str(last))
def start():
    global node
    log=(OUT/f'node-{len(logs)}.log').open('w');logs.append(log)
    node=subprocess.Popen([str(ROOT/'target/release/subnet-node'),'start','--config',str(OUT/'node.toml')],env=ENV,cwd=ROOT,stdout=log,stderr=subprocess.STDOUT)
    return until(lambda: (i:=request('/v2/info'))['stacks_tip_height']>=2 and i)
def kill():
    global node
    node.kill();node.wait(timeout=10);node=None

def b(h,events=(),fork=0):return {'block_height':h,'block_time':h+100,'burn_block_time':1,'burn_block_height':100,'tenure_height':1,'index_block_hash':'0x'+f'{h+fork:064x}','parent_index_block_hash':'0x'+f'{h-1+fork:064x}','events':list(events)}
def ingest(block):return request('/new_block',block,39313,TOKEN)
def stx():return int(request('/v2/accounts/'+address+'?proof=0')['balance'],16)
def ft():
    # uint serialization of 1234 = 0x01 + 16-byte big endian integer
    return request('/v2/contracts/call-read/'+address+'/fake-token/balance',{'sender':address,'arguments':[principal]})['result']
# Public Clarity principal serialization comes from the fixture's sender CV bytes.
principal=F['stx']['contract_event']['raw_value'] # replaced below using SDK, never a secret
principal=subprocess.check_output(['node','-e',"const t=require('./devnet/node_modules/@stacks/transactions');console.log(t.cvToHex(t.standardPrincipalCV(process.argv[1])))",address],cwd=ROOT).decode().strip()
try:
    first=start();report['initial_height']=first['stacks_tip_height']
    try:request('/new_block',b(1),39313)
    except urllib.error.HTTPError as e:assert e.code==401
    else:raise AssertionError('unauthenticated event accepted')
    ingest(b(1,[F['stx']]))
    assert stx()==0
    # Crash AFTER observer ACK but BEFORE confirmation/credit.
    kill();start()
    ingest(b(1,[F['stx']])) # native observer replay
    for h in range(2,8):ingest(b(h))
    until(lambda:stx()==100000000)
    report['checks']['confirmed_deposit_once_after_sigkill']=True
    deployed=js('deploy');report['transactions'].append(deployed)
    until(lambda:request('/v2/contracts/source/'+address+'/fake-token?proof=0').get('source'))
    ingest(b(8,[F['register'],F['deposit']]))
    for h in range(9,15):ingest(b(h))
    expected='0x01'+f'{1234:032x}';until(lambda:ft()==expected)
    old=request('/v2/info')['stacks_tip_height'];balance=stx();kill();start()
    ingest(b(14));until(lambda:request('/v2/info')['stacks_tip_height']>old+1)
    assert ft()==expected and stx()==balance
    report['checks']['ft_credit_and_sp_transaction_survive_second_sigkill']=True
    report['checks']['same_tenure_blocks_count_separately']=True
    report['final_height']=request('/v2/info')['stacks_tip_height']
    with sqlite3.connect(OUT/'state/juice-sequencer.sqlite') as db:
        report['deposit_rows']=db.execute('SELECT COUNT(*) FROM deposits').fetchone()[0]
        report['released_l1_height']=db.execute("SELECT v FROM meta WHERE k='released'").fetchone()[0]
    assert report['deposit_rows']==3
    (OUT/'report.json').write_text(json.dumps(report,indent=2));print(json.dumps(report,indent=2))
finally:
    if node:kill()
    for log in logs:log.close()
    print(str(OUT))

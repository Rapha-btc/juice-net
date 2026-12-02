"""Validate contiguous full anchors, N=20 checkpoints, and measure event arrivals."""
from pathlib import Path
import json,statistics,math,os
p=Path(os.environ.get('JUICE_RUN_DIR','artifacts/nakamoto-final'))
def rows(name):return [json.loads(l) for l in (p/name).read_text().splitlines() if l]
events=rows('l2-events.jsonl');blocks=[r for r in events if r['path']=='/new_block']
assert len(blocks)>20
for a,b in zip(blocks,blocks[1:]):
 assert b['body']['block_height']==a['body']['block_height']+1
 assert b['body']['parent_block_hash']==a['body']['block_hash']
 assert b['body']['parent_microblock']=='0x'+'0'*64
checkpoints=rows('checkpoints.jsonl');byheight={b['body']['block_height']:b['body'] for b in blocks}
for i,c in enumerate(checkpoints):
 assert c['start']==i*20+1 and c['end']==(i+1)*20
 assert c['roots']==[byheight[h]['withdrawal_root'] for h in range(c['start'],c['end']+1)]
assert not [e for e in events if e['path']=='/new_microblocks']
def timing(rs):
 d=[(b['received_at']-a['received_at'])*1000 for a,b in zip(rs,rs[1:])];q=sorted(d)
 return {'intervals':len(d),'mean_ms':statistics.mean(d),'median_ms':statistics.median(d),'p95_ms':q[math.ceil(len(q)*.95)-1],'max_ms':max(d)}
l1=[r for r in rows('l1-events.jsonl') if r['path']=='/new_block' and blocks[0]['received_at']<=r['received_at']<=blocks[-1]['received_at']]
expected=set()
if (p/'loop-result.json').exists():
 loop=json.loads((p/'loop-result.json').read_text());expected.update(loop['txids'][k] for k in ['deploy','increment','withdrawL2'])
for f in p.glob('traffic-*.json'):expected.update(json.loads(f.read_text()))
if (p/'outage.json').exists():expected.add(json.loads((p/'outage.json').read_text())['txid'])
actual={tx['txid']:tx for b in blocks for tx in b['body']['transactions']}
assert expected and expected <= actual.keys()
assert all(actual[txid]['status']=='success' for txid in expected)
report={'blocks':len(blocks),'start':blocks[0]['received_at'],'end':blocks[-1]['received_at'],'anchors':timing(blocks),'l1':timing(l1),'microblockEvents':0,'checkpoints':len(checkpoints),'checkpointedHeight':checkpoints[-1]['end'],'parentChainAndAllBatchRootsMatch':True,'expectedUserTransactionsAnchored':len(expected),'allExpectedTransactionsSuccessful':True}
(p/'measurements.json').write_text(json.dumps(report,indent=2)+'\n');print(json.dumps(report,indent=2))

"""Measure node event arrival intervals; distinguish anchored blocks from microblocks."""
from pathlib import Path
import json, statistics, sys
out=Path(__file__).resolve().parents[1]/'artifacts/devnet'
start=float(sys.argv[1]) if len(sys.argv)>1 else 0
end=float(sys.argv[2]) if len(sys.argv)>2 else float('inf')
result={}
def summary(samples):
 if not samples:return {'intervals':0}
 ordered=sorted(samples)
 return {'intervals':len(samples),'mean_ms':round(statistics.mean(samples),2),'median_ms':round(statistics.median(samples),2),'min_ms':round(min(samples),2),'max_ms':round(max(samples),2),'p95_ms':round(ordered[min(len(ordered)-1,int(.95*len(ordered)))],2)}
for layer in ['l1','l2']:
 entries=[json.loads(line) for line in (out/f'{layer}-events.jsonl').read_text().splitlines()]
 seen=set(); anchors=[]; micros=[]; txids=set(); status={}
 for e in entries:
  if not start<=e['received_at']<=end:continue
  b=e['body']; now=e['received_at']
  if e['path']=='/new_block':
   key=b['index_block_hash']
   if key not in seen:
    seen.add(key);anchors.append((now,b['block_height'],key))
   for tx in b.get('transactions',[]):
    if tx['txid'] not in txids:
     txids.add(tx['txid']); status[tx['status']]=status.get(tx['status'],0)+1
  if e['path']=='/new_microblocks':
   for tx in b.get('transactions',[]):
    h=tx.get('microblock_hash')
    if h and h not in seen:
     seen.add(h);micros.append((now,b['parent_index_block_hash'],tx['microblock_sequence'],h))
 anchors.sort(); micros.sort()
 consecutive=[(b[0]-a[0])*1000 for a,b in zip(anchors,anchors[1:]) if b[1]==a[1]+1]
 # Only compare microblocks within the same parent stream and consecutive sequence.
 micro_intervals=[(b[0]-a[0])*1000 for a,b in zip(micros,micros[1:]) if a[1]==b[1] and b[2]==a[2]+1]
 result[layer]={'anchored_blocks':len(anchors),'heights':[v[1] for v in anchors],'anchor_arrival':summary(consecutive),'microblocks':len(micros),'microblock_arrival_same_stream':summary(micro_intervals),'anchored_tx_statuses':status}
print(json.dumps({'start':start,'end':end if end!=float('inf') else None,'method':'wall-clock event arrival; local single miner, not consensus finality or distributed latency','nodes':result},indent=2))

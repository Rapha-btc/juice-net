"""Render a fresh local Clarity 3 batch bridge and full-anchor subnet config."""
from pathlib import Path
import os,re
root=Path(__file__).resolve().parents[1]
out=Path(os.environ.get('JUICE_RUN_DIR',str(root/'artifacts/nakamoto'))).resolve(); (out/'contracts').mkdir(parents=True,exist_ok=True)
bridge=os.environ.get('JUICE_BRIDGE','juice-checkpoint-v4')
assert bridge in ['juice-checkpoint-v1','juice-checkpoint-v2','juice-checkpoint-v3','juice-checkpoint-v4']
values={'nft_trait':'.sip-traits.nft-trait','ft_trait':'.sip-traits.ft-trait','mint_from_subnet_trait':'.subnet-traits-v1.mint-from-subnet-trait','subnet_version_major':'u3','subnet_version_minor':'u0','subnet_version_patch':'u1','subnet_version_prerelease':'none','subnet_version_metadata':'none'}
source=(root/'core-contracts/contracts/templates/subnet.clar.mustache').read_text()
source=re.sub(r'\{\{\{(\w+)\}\}\}',lambda m:values[m[1]],source)
source=source.replace('(l1-block-height block-height)','(l1-block-height stacks-block-height)').replace('(get-block-info? id-header-hash','(get-stacks-block-info? id-header-hash')
source=source.replace('(define-public (commit-block','(define-private (commit-block')
source+='\n'+(root/'devnet/checkpoint-batch.clar').read_text()
(out/f'contracts/{bridge}.clar').write_text(source)
for src,dst in [('sip-traits','sip-traits'),('subnet-traits','subnet-traits-v1')]:
 (out/f'contracts/{dst}.clar').write_text((root/f'core-contracts/contracts/templates/helper/{src}.clar').read_text())
s=(root/'contrib/conf/subnet-l2.toml').read_text().replace('/tmp/subnet-l1',str(out/f'{bridge}-l2')).replace('19443','29443').replace('19444','29444').replace('20443','28443').replace('49303','29303').replace('https://127.','http://127.').replace('.subnet"',f'.{bridge}"').replace('chain = "stacks_layer_1"','chain = "mockstack"')
s=re.sub(r'^(?:mine_microblocks|microblock_frequency|wait_time_for_microblocks|wait_before_first_anchored_block)\s*=.*\n','',s,flags=re.M)
s=s.replace('miner = true','miner = true\nmine_microblocks = false\nmicroblock_frequency = 20\nwait_time_for_microblocks = 0\nwait_before_first_anchored_block = 0')
s+='\n[[events_observer]]\nendpoint = "127.0.0.1:29445"\nretry_count = 5\nevents_keys = ["*"]\n\n[miner]\nfirst_attempt_time_ms = 100\nsubsequent_attempt_time_ms = 100\n'
(out/'independent.toml').write_text(s)
print(out/'independent.toml')

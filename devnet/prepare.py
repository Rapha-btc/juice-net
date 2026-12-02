"""Generate loopback-only configs and render upstream templates with local traits."""
from pathlib import Path
import re
root = Path(__file__).resolve().parents[1]
out = root / 'artifacts' / 'devnet'
(out / 'contracts').mkdir(parents=True, exist_ok=True)
l1 = (root/'contrib/conf/stacks-l1-mocknet.toml').read_text()
l1 = l1.replace('# working_dir = "/dir/to/save/chainstate"', 'working_dir = "/juice-data/l1"').replace('20443','28443').replace('20444','28444').replace('localhost:50303','127.0.0.1:29303')
l1 = l1.replace('[burnchain]', '[burnchain]\ncommit_anchor_block_within = 10000')
l1 += '\n[[events_observer]]\nendpoint = "127.0.0.1:29446"\nretry_count = 5\nevents_keys = ["*"]\n'
(out/'l1.toml').write_text(l1)
l2 = (root/'contrib/conf/subnet-l2.toml').read_text().replace('/tmp/subnet-l1', str(out/'l2')).replace('19443','29443').replace('19444','29444').replace('20443','28443').replace('49303','29303').replace('https://127.', 'http://127.').replace('.subnet"','.subnet-v3-0-1"')
l2 = l2.replace('miner = true', 'miner = true\nmine_microblocks = true\nmicroblock_frequency = 15000')
l2 += '\n[[events_observer]]\nendpoint = "127.0.0.1:29445"\nretry_count = 5\nevents_keys = ["*"]\n'
(out/'l2.toml').write_text(l2)
values={'nft_trait':'.sip-traits.nft-trait', 'ft_trait':'.sip-traits.ft-trait', 'mint_from_subnet_trait':'.subnet-traits-v1.mint-from-subnet-trait', 'subnet_version_major':'u3', 'subnet_version_minor':'u0', 'subnet_version_patch':'u1', 'subnet_version_prerelease':'none', 'subnet_version_metadata':'none'}
s=(root/'core-contracts/contracts/templates/subnet.clar.mustache').read_text()
s=re.sub(r'\{\{\{(\w+)\}\}\}', lambda m:values[m[1]], s)
(out/'contracts/subnet-v3-0-1.clar').write_text(s)
for src,dst in [('sip-traits','sip-traits'),('subnet-traits','subnet-traits-v1')]:
 (out/f'contracts/{dst}.clar').write_text((root/f'core-contracts/contracts/templates/helper/{src}.clar').read_text())
print(out)

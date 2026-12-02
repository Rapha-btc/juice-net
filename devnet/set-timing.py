"""Set existing subnet scheduler knobs; this does not change L1 commit cadence."""
from pathlib import Path
import sys,re,shutil
out=Path(__file__).resolve().parents[1]/'artifacts/devnet'
ms=int(sys.argv[1]); assert 1<=ms<=60000
p=out/'l2.toml'
shutil.copyfile(p,out/f'l2-before-{ms}ms.toml')
s=p.read_text()
for name in ['microblock_frequency','wait_time_for_microblocks','wait_before_first_anchored_block']:
 s=re.sub(rf'^{name} = [\d_]+',f'{name} = {ms}',s,flags=re.M)
p.write_text(s)
print('Restart subnet-node after its prior process exits; L1 stays unchanged.')

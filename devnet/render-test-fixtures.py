"""Render upstream mocknet fixtures needed by Rust include_str! unit-test builds."""
from pathlib import Path
import re,json
base=Path(__file__).resolve().parents[1]/'core-contracts/contracts'; values={}
for name in ['common','mocknet']:
 for line in (base/f'config/{name}.yaml').read_text().splitlines():
  if not line.strip() or line.startswith('#'):continue
  key,value=line.split(':',1);value=value.strip();values[key]=json.loads(value) if value.startswith('"') else value
for f in (base/'templates').rglob('*'):
 if not f.is_file():continue
 p=base/'output/mocknet'/f.relative_to(base/'templates');p=p.with_name(p.name.removesuffix('.mustache'));p.parent.mkdir(parents=True,exist_ok=True)
 p.write_text(re.sub(r'\{\{\{(\w+)\}\}\}',lambda m:values[m[1]],f.read_text()))

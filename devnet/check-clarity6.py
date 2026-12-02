"""Compile untouched bridge logic at Clarity 6 to record migration errors."""
from pathlib import Path
import shutil
root=Path(__file__).resolve().parents[1]
out=root/'artifacts/clarity6'
(out/'contracts').mkdir(parents=True,exist_ok=True)
(out/'settings').mkdir(exist_ok=True)
shutil.copyfile(root/'core-contracts/settings/Devnet.toml',out/'settings/Devnet.toml')
s='[project]\nname="juice-net-clarity6-probe"\ntelemetry=false\ncache_dir=".cache"\n'
for name in ['sip-traits','subnet-traits-v1','subnet-v3-0-1']:
 shutil.copyfile(root/f'artifacts/devnet/contracts/{name}.clar',out/f'contracts/{name}.clar')
 s+=f'\n[contracts.{name}]\npath="contracts/{name}.clar"\nclarity_version=6\nepoch="4.0"\n'
for name,code in [('legacy-height','(define-read-only (height) block-height)'),('legacy-info','(define-read-only (info) (get-block-info? id-header-hash u1))')]:
 (out/f'contracts/{name}.clar').write_text(code)
 s+=f'\n[contracts.{name}]\npath="contracts/{name}.clar"\nclarity_version=6\nepoch="4.0"\n'
(out/'Clarinet.toml').write_text(s)

"""Offline, non-destructive snapshot/status tooling. Never deletes a cursor/outbox.
Backups and restores require the sequencer's same exclusive flock; stop it first.
"""
from pathlib import Path
import argparse,fcntl,hashlib,json,os,shutil,sqlite3

def digest(path):
    h=hashlib.sha256()
    with path.open('rb') as f:
        for b in iter(lambda:f.read(1024*1024),b''):h.update(b)
    return h.hexdigest()

def snapshot(source,destination):
    source=Path(source).resolve();destination=Path(destination).resolve()
    if destination.exists() or source in destination.parents:raise ValueError('Use a new destination outside the source')
    with (source/'juice-sequencer.lock').open('r+') as lock:
        fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        # Do not follow symlinks into secret mounts or a second chain directory.
        if any(p.is_symlink() for p in source.rglob('*')):raise ValueError('Snapshot refuses symlinks')
        destination.mkdir(parents=True,mode=0o700)
        shutil.copytree(source,destination/'data')
        files={str(p.relative_to(destination/'data')):digest(p) for p in sorted((destination/'data').rglob('*')) if p.is_file()}
        (destination/'manifest.json').write_text(json.dumps(files,indent=2)+'\n')
    return {'files':len(files),'destination':str(destination)}

def restore(backup,destination):
    backup=Path(backup).resolve();destination=Path(destination).resolve()
    if destination.exists():raise ValueError('Restore only into a fresh data directory')
    files=json.loads((backup/'manifest.json').read_text())
    data=backup/'data'
    if data.is_symlink() or any(p.is_symlink() for p in data.rglob('*')):raise ValueError('Restore refuses symlinks')
    actual={str(p.relative_to(data)) for p in data.rglob('*') if p.is_file()}
    if actual != set(files):raise ValueError('Backup file set differs from manifest')
    for name,sha in files.items():
        path=(data/name).resolve()
        if data not in path.parents or path.is_symlink() or digest(path)!=sha:raise ValueError('Backup integrity failure')
    shutil.copytree(data,destination)
    return {'files':len(files),'destination':str(destination)}

def status(source):
    path=Path(source).resolve()/'juice-sequencer.sqlite'
    db=sqlite3.connect(path.as_uri()+'?mode=ro',uri=True)
    meta=dict(db.execute('SELECT k,v FROM meta'))
    row=db.execute('SELECT body FROM outbox WHERE id=1').fetchone()
    outbox=json.loads(row[0]) if row else None
    if outbox:outbox.pop('raw',None)
    return {'tip':db.execute('SELECT height,hash FROM l1 ORDER BY height DESC LIMIT 1').fetchone(),
      'released':meta.get('released'),'halted':meta.get('halted'),
      'pending_deposits':db.execute('SELECT COUNT(*) FROM deposits WHERE slot IS NULL').fetchone()[0],
      'unsettled_roots':db.execute('SELECT COUNT(*) FROM proposals WHERE confirmed=0').fetchone()[0],
      'policy':json.loads(meta['policy']),'outbox':outbox}

if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('action',choices=['status','backup','restore']);p.add_argument('source');p.add_argument('destination',nargs='?');a=p.parse_args()
    os.umask(0o077)
    if a.action=='status':result=status(a.source)
    elif a.action=='backup':result=snapshot(a.source,a.destination)
    else:result=restore(a.source,a.destination)
    print(json.dumps(result,indent=2))

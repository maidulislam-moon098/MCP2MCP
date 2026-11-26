"""Explicit legacy upgrade preserves task history and requires new public pairing."""
from full_e2e import HumanLab
from e2e import BIN,rpc,eventually,terminal
from pathlib import Path
import tempfile,subprocess,json,stat
with tempfile.TemporaryDirectory(prefix='fabric-upgrade-') as temp:
 lab=HumanLab(Path(temp))
 try:
  tid=lab.delegate('before upgrade');eventually(lambda:terminal(lab.dirs[0],tid))
  for i in (0,1):
   r=subprocess.run([BIN,'--data-dir',lab.dirs[i],'upgrade-a2a'],capture_output=True,text=True,timeout=30)
   assert r.returncode==0,r.stderr+r.stdout
   assert rpc(lab.dirs[i],{'op':'status'})['transport']=='a2a'
   assert rpc(lab.dirs[i],{'op':'peers'})[0]['needs_pairing']
   assert list(lab.dirs[i].glob('config-before-a2a-*.toml'))
   assert stat.S_IMODE((lab.dirs[i]/'a2a-identity.json').stat().st_mode)==0o600
  assert rpc(lab.dirs[0],{'op':'task','task_id':tid})['state']=='succeeded'
  endpoints=[rpc(d,{'op':'status'})['a2a'] for d in lab.dirs[:2]]
  for i in (0,1):
   c=lab.f(i,'config_get');c['peers'][0]['a2a']=endpoints[1-i];lab.f(i,'config_set',c)
   lab.f(i,'daemon_stop')
   eventually(lambda:not (lab.dirs[i]/'daemon.json').exists())
   lab.start(i)
  eventually(lambda:rpc(lab.dirs[0],{'op':'peers'})[0]['connected'])
  after=lab.delegate('after upgrade');eventually(lambda:terminal(lab.dirs[0],after))
  print('PASS: explicit CLI migration, config backup, private certificates, preserved history, fresh pairing and A2A work',flush=True)
 finally:
  # Upgrade restarts daemon processes outside Lab's original Popen objects.
  for i in (0,1):
   try:lab.f(i,'daemon_stop')
   except Exception:pass
  lab.close()

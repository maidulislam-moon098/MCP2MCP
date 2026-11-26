"""Two local macOS services: mutual pairing, TLS identity, permissions and history."""
from e2e import BIN,rpc,eventually,port,terminal,ROOT
from pathlib import Path
import tempfile,subprocess,signal,json,time,ssl,urllib.request,base64,uuid

def run():
 with tempfile.TemporaryDirectory(prefix='fabric-pairing-') as temp:
  root=Path(temp);dirs=[root/'mac-a',root/'mac-b'];ps=[];logs=[]
  project=root/'project';project.mkdir();fixture=root/'codex';fixture.write_bytes((ROOT/'tests/fixtures/codex.py').read_bytes());fixture.chmod(0o700)
  ids=[]
  def f(i,action,args=None,human=True):return rpc(dirs[i],{'op':'fabric','action':action,'args':args or {}},(dirs[i]/'human.token').read_text() if human else None)
  def start(i):
   log=(dirs[i]/'test.log').open('a');logs.append(log);p=subprocess.Popen([BIN,'--data-dir',dirs[i],'serve'],stdout=log,stderr=log);ps.append(p);eventually(lambda:rpc(dirs[i],{'op':'status'}));return p
  def denied(fn):
   try:fn()
   except ValueError:return
   raise AssertionError('operation unexpectedly permitted')
  def record(i,tid):return next((r for r in f(i,'pairing_list')['requests'] if r['id']==tid),None)
  try:
   for i,d in enumerate(dirs):
    ids.append(json.loads(subprocess.check_output([BIN,'--data-dir',d,'init','--name',d.name,'--port',str(port())]))['peer_id'])
    # Restrict all tests to loopback; no local network access or discovery advertisement.
    cfg=(d/'config.toml').read_text();cfg=cfg.replace('auto_network = false','auto_network = true').replace('network_addresses = []','network_addresses = ["127.0.0.1"]')
    cfg+=f'\n[projects.demo]\npath={json.dumps(str(project))}\nruntime="codex"\nexecutable={json.dumps(str(fixture))}\napprovals=true\nwritable=false\n'
    (d/'config.toml').write_text(cfg);start(i)
   assert all(rpc(d,{'op':'status'})['pairing_available'] for d in dirs)
   # Test SPAKE2 short code invitation, wrong-code rejection, and single-use consumption.
   pake_inv=f(1,'pairing_invite')
   assert len(pake_inv['short_code'])==9 and '-' in pake_inv['short_code'] and '#' in pake_inv['compact_code']
   denied(lambda:f(0,'pairing_connect',{'short_code':'WRONG-CODE','address':pake_inv['address']}))
   pake_tid=f(0,'pairing_connect',{'short_code':pake_inv['compact_code']})['id']
   denied(lambda:f(0,'pairing_connect',{'short_code':pake_inv['compact_code']}))
   pake_a=record(0,pake_tid);pake_b=eventually(lambda:record(1,pake_tid))
   assert pake_a['verification']==pake_b['verification']
   f(0,'pairing_decide',{'id':pake_tid,'digest':pake_a['digest'],'decision':'deny'})
   print('PASS: SPAKE2 short-code pairing authenticates transcript, rejects wrong code, and enforces single-use',flush=True)

   code=f(1,'pairing_invite')['code'];assert code.startswith('FABRIC3-')
   denied(lambda:f(0,'pairing_connect',{'code':code},False))
   tid=f(0,'pairing_connect',{'code':code})['id'];b=eventually(lambda:record(1,tid));a=record(0,tid)
   assert a['verification']==b['verification'] and a['digest']==b['digest']
   words=a['verification'].split(' · ')
   assert len(words)==3 and all(w.isalpha() and w.isupper() for w in words),f'expected 3-word phrase, got: {a["verification"]}'
   assert a['verification_phrase']==a['verification']
   assert rpc(dirs[0],{'op':'peers'})==[] and rpc(dirs[1],{'op':'peers'})==[]
   denied(lambda:f(0,'pairing_decide',{'id':tid,'digest':a['digest'],'decision':'approve','verified':False,'projects':['demo']}))
   denied(lambda:f(0,'pairing_decide',{'id':tid,'digest':'changed','decision':'approve','verified':True,'projects':['demo']}))
   print('PASS: invitation, 3-word verification phrase, human-only control and digest/verification guards',flush=True)
   f(0,'pairing_decide',{'id':tid,'digest':a['digest'],'decision':'approve','verified':True,'projects':['demo']})
   time.sleep(2);assert rpc(dirs[0],{'op':'peers'})==[] and rpc(dirs[1],{'op':'peers'})==[]
   f(1,'pairing_decide',{'id':tid,'digest':b['digest'],'decision':'approve','verified':True,'projects':[]})
   eventually(lambda:record(0,tid)['state']=='paired');eventually(lambda:record(1,tid)['state']=='paired')
   eventually(lambda:rpc(dirs[0],{'op':'peers'})[0]['connected'])
   assert f(0,'config_get')['peers'][0]['allow_projects']==['demo']
   assert f(1,'config_get')['peers'][0]['allow_projects']==[]
   plist=f(0,'pairing_list')
   assert plist['readiness']['device_identity_verified'] and plist['readiness']['encrypted_connection_established']
   assert plist['readiness']['selected_project_available'] and plist['readiness']['ready_to_collaborate']
   assert plist['readiness']['sample_task_objective']=='Report your operating system and the name of the allowed project.'
   assert plist['routes'][ids[1]][0]['kind']=='local' and plist['routes'][ids[1]][0]['label']=='Connected locally'
   assert plist['environment']['previous_setup_found']==True
   print('PASS: one-sided approval grants nothing; two confirmations save both sides with readiness checklist and route classification',flush=True)
   # Both are paired, but B cannot execute work because B shared no project.
   t=rpc(dirs[0],{'op':'delegate','peer':ids[1],'project':'demo','objective':'blocked','request_id':str(uuid.uuid4())},(dirs[0]/'human.token').read_text())
   eventually(lambda:terminal(dirs[0],t['id'],'failed'))
   # B may request work on A's explicitly shared project.
   grant=f(1,'collaboration_request',{'peer':ids[0],'project':'demo','purpose':'inspect','request_id':str(uuid.uuid4())})
   f(1,'collaboration_decide',{'collaboration_id':grant['id'],'digest':grant['digest'],'decision':'approve'})
   eventually(lambda:any(card['id']==ids[0] for card in f(1,'cards')))
   t=f(1,'collaboration_delegate',{'collaboration_id':grant['id'],'objective':'inspect project','request_id':str(uuid.uuid4())})
   eventually(lambda:terminal(dirs[1],t['id']))
   print('PASS: authenticated A2A work honors both task consent and destination project grants',flush=True)
   original=(dirs[0]/'a2a-identity.json').read_bytes()
   # Change an address in configuration offline; the stable TLS identity must survive.
   f(0,'daemon_stop');eventually(lambda:not (dirs[0]/'daemon.json').exists())
   cfg=(dirs[0]/'config.toml').read_text().replace('network_addresses = ["127.0.0.1"]','network_addresses = ["127.0.0.1", "127.0.0.2"]')
   (dirs[0]/'config.toml').write_text(cfg)
   inspected=json.loads(subprocess.check_output([BIN,'--data-dir',dirs[0],'identity']))
   assert any('127.0.0.2' in u for u in inspected['a2a']['urls'])
   new_port=port()
   old_cfg=cfg.replace('["127.0.0.1", "127.0.0.2"]','["127.0.0.1"]')
   import re
   new_cfg=re.sub(r'/tcp/\d+',f'/tcp/{new_port}',old_cfg)
   (dirs[0]/'config.toml').write_text(new_cfg);start(0)
   assert (dirs[0]/'a2a-identity.json').read_bytes()==original
   # Refresh B's route to A's new port without re-pairing; identity and task history are preserved.
   a_inv=f(0,'pairing_invite')
   refreshed=f(1,'pairing_connect',{'refresh_peer':ids[0],'address':a_inv['address']})
   assert refreshed['refreshed']==True and any(str(new_port) in u for u in refreshed['urls'])
   eventually(lambda:rpc(dirs[1],{'op':'peers'})[0]['connected'])
   assert rpc(dirs[1],{'op':'task','task_id':t['id']})['state'] in ('succeeded','finished')
   print('PASS: changing network addresses/ports preserves device certificate, pairing and task history',flush=True)
  finally:
   for i,d in enumerate(dirs):
    if (d/'human.token').exists():
     try:f(i,'daemon_stop')
     except Exception:pass
   for p in ps:
    try:p.wait(timeout=10)
    except subprocess.TimeoutExpired:p.terminate();p.wait(timeout=5)
   for log in logs:log.close()
if __name__=='__main__':run()

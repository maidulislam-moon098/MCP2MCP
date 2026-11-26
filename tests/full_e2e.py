"""Integrated features on real encrypted transports, fixture runtimes, temporary data.
No model calls. Run after cargo build: python3 tests/full_e2e.py
"""
from e2e import ROOT, BIN, rpc, eventually, terminal, port
import json, os, signal, subprocess, tempfile, time, uuid, urllib.request
from pathlib import Path

class Lab:
    def __init__(self,root,relay=False):
        self.root=root;self.processes={};self.logs=[];self.dirs=[root/x for x in ('a','b','relay')];self.ports=[port() for _ in self.dirs];self.ids=[];self.gateway=port()
        self.project=root/'project';self.project.mkdir()
        for args in (["init","-q"],["config","user.name","Fabric Test"],["config","user.email","fabric@example.invalid"]):
            subprocess.run(['git','-C',self.project,*args],check=True)
        (self.project/'file.txt').write_text('original')
        subprocess.run(['git','-C',self.project,'add','.'],check=True)
        subprocess.run(['git','-C',self.project,'commit','-qm','base'],check=True)
        self.fixture=root/'codex';self.fixture.write_bytes((ROOT/'tests/fixtures/codex.py').read_bytes());self.fixture.chmod(0o700)
        for i,d in enumerate(self.dirs):self.ids.append(json.loads(subprocess.check_output([BIN,'--data-dir',d,'init','--name',d.name,'--port',str(self.ports[i])]))['peer_id'])
        a2a=os.environ.get('FABRIC_TEST_A2A','1')=='1' and not relay
        for i,d in enumerate(self.dirs):
            config=f'name = "{d.name}"\nlisten = '+ ('[]' if relay and i<2 else f'["/ip4/127.0.0.1/tcp/{self.ports[i]}"]')+'\nmax_concurrent = 2\ntask_timeout_seconds = 120\n'
            if a2a:config='transport = "a2a"\n'+config
            if i==0:config+=f'gateway = "127.0.0.1:{self.gateway}"\n'
            if i==2 and not a2a:config+=f'serve_relay = true\nexternal_addresses = ["/ip4/127.0.0.1/tcp/{self.ports[i]}"]\n'
            elif relay:config+=f'relays = ["/ip4/127.0.0.1/tcp/{self.ports[2]}/p2p/{self.ids[2]}"]\n'
            for j in range(3):
                if j==i or (i<2 and j==2):continue
                addresses=[] if relay else [f'/ip4/127.0.0.1/tcp/{self.ports[j]}']
                config+=f'\n[[peers]]\nname = "{self.dirs[j].name}"\nid = "{self.ids[j]}"\naddresses = {json.dumps(addresses)}\nallow_projects = ["demo"]\nallow_approvals = true\n'
            config+=f'\n[projects.demo]\npath = {json.dumps(str(self.project))}\nruntime = "codex"\nexecutable = {json.dumps(str(self.fixture))}\nwritable = true\ncapabilities = ["rust", "review"]\napprovals = true\n'
            (d/'config.toml').write_text(config)
        if a2a:
            endpoints=[json.loads(subprocess.check_output([BIN,'--data-dir',d,'identity']))['a2a'] for d in self.dirs]
            for i,d in enumerate(self.dirs):
                content=(d/'config.toml').read_text()
                for j in range(3):
                    marker=f'id = "{self.ids[j]}"\n'
                    ep=endpoints[j]
                    content=content.replace(marker,marker+'a2a = { urls = '+json.dumps(ep['urls'])+', certificate = '+json.dumps(ep['certificate'])+' }\n')
                (d/'config.toml').write_text(content)
        if relay:self.start(2)
        self.start(0);self.start(1)
    def start(self,i):
        d=self.dirs[i];log=(d/'test.log').open('a');self.logs.append(log);self.processes[i]=subprocess.Popen([BIN,'--data-dir',d,'serve'],stdout=log,stderr=log)
        eventually(lambda:rpc(d,{'op':'status'}))
    def stop(self,i):
        if i in self.processes:
            p=self.processes.pop(i);p.send_signal(signal.SIGINT);p.wait(timeout=15)
    def close(self):
        for i in list(self.processes):self.stop(i)
        for log in self.logs:log.close()
    def f(self,i,action,args=None,human=False):return rpc(self.dirs[i],{'op':'fabric','action':action,'args':args or {}},(self.dirs[i]/'human.token').read_text() if human else None)
    def done_job(self,i,job):
        def check():
            j=next(j for j in self.f(i,'jobs') if j['id']==job['id'])
            if j['state']=='failed':raise RuntimeError(j)
            return j['result'] if j['state']=='succeeded' else None
        return eventually(check)
    def delegate(self,text):return rpc(self.dirs[0],{'op':'delegate','peer':'b','project':'demo','objective':text})['id']

class HumanLab(Lab):
    """Legacy advanced workflows are explicitly initiated through the human interface."""
    def f(self,i,action,args=None,human=None):
        return super().f(i,action,args,action!='approval_decide' if human is None else human)
    def delegate(self,text):
        return rpc(self.dirs[0],{'op':'delegate','peer':'b','project':'demo','objective':text},(self.dirs[0]/'human.token').read_text())['id']

def run():
    with tempfile.TemporaryDirectory(prefix='fabric-full-') as temp:
        lab=HumanLab(Path(temp));a,b=lab.dirs[:2]
        try:
            eventually(lambda:lab.f(0,'cards'))
            offer=lab.f(0,'negotiate',{'project':'demo','objective':'negotiated','capabilities':['rust']})
            eventually(lambda:next(o for o in lab.f(0,'offers') if o['id']==offer['id'])['bids'])
            task=lab.f(0,'offer_accept',{'offer_id':offer['id'],'peer':lab.ids[1]})['id'];eventually(lambda:terminal(a,task))
            print('PASS: capability cards, offers, bids and assignment',flush=True)
            graph=lab.f(0,'graph_create',{'nodes':[{'id':'build','peer':'b','project':'demo','objective':'build'},{'id':'review','project':'demo','objective':'review','requires':['build'],'capabilities':['review']}]})
            eventually(lambda:lab.f(0,'graph_get',{'graph_id':graph['id']})['state']=='succeeded')
            try:lab.f(0,'graph_create',{'nodes':[{'id':'a','project':'demo','objective':'cycle','requires':['a']}]});raise AssertionError('cycle accepted')
            except ValueError:pass
            print('PASS: dependency scheduling, automatic peer selection, DAG validation',flush=True)
            task=lab.delegate('EDIT_ISOLATED');eventually(lambda:terminal(a,task))
            patch=lab.done_job(1,lab.f(1,'patch_create',{'task_id':task}))
            lab.f(1,'artifact_offer',{'task_id':task,'digest':patch['digest']})
            eventually(lambda:any(t['state']=='ready' and t['manifest']['digest']==patch['digest'] for t in lab.f(0,'transfers')))
            dst=Path(temp)/'changes.patch';lab.done_job(0,lab.f(0,'artifact_export',{'task_id':task,'digest':patch['digest'],'path':str(dst)},True));assert b'worker changes' in dst.read_bytes()
            work=lab.done_job(0,lab.f(0,'patch_apply',{'task_id':task,'digest':patch['digest'],'base_revision':patch['base_revision']},True))
            assert (Path(work['worktree'])/'file.txt').read_text()=='worker changes';assert (lab.project/'file.txt').read_text()=='original'
            # Multi-chunk transfer with a daemon restart while paused.
            payload=Path(temp)/'payload.bin';payload.write_bytes(os.urandom(700000));artifact=lab.done_job(1,lab.f(1,'artifact_import',{'task_id':task,'path':str(payload)},True));lab.f(1,'artifact_offer',{'task_id':task,'digest':artifact['digest']})
            transfer=eventually(lambda:next((t for t in lab.f(0,'transfers') if t['manifest']['digest']==artifact['digest']),None))
            lab.f(0,'transfer_pause',{'transfer_id':transfer['id']});lab.stop(0);lab.start(0);lab.f(0,'transfer_resume',{'transfer_id':transfer['id']})
            eventually(lambda:any(t['id']==transfer['id'] and t['state']=='ready' for t in lab.f(0,'transfers')))
            out=Path(temp)/'restored.bin';lab.done_job(0,lab.f(0,'artifact_export',{'task_id':task,'digest':artifact['digest'],'path':str(out)},True));assert out.read_bytes()==payload.read_bytes()
            lab.f(1,'capsule_put',{'task_id':task,'findings':['verified patch'],'artifacts':[patch['digest']]});eventually(lambda:(lab.f(0,'capsule_get',{'task_id':task}) or {}).get('findings')==['verified patch'])
            print('PASS: CAS, resumed chunk transfer, context capsule, patch creation and isolated integration',flush=True)
            task=lab.delegate('APPROVAL_TEST')
            approval=eventually(lambda:next((x for x in lab.f(0,'approvals') if x['task_id']==task and x['state']=='pending'),None))
            try:lab.f(0,'approval_decide',{'approval_id':approval['id'],'digest':approval['digest'],'decision':'approve'});raise AssertionError('agent approved')
            except ValueError:pass
            lab.f(0,'approval_decide',{'approval_id':approval['id'],'digest':approval['digest'],'decision':'approve'},True)
            eventually(lambda:terminal(a,task));assert 'APPROVED' in terminal(a,task)['result']
            print('PASS: exact remote approval and human/agent credential separation',flush=True)
            # Freeze while an executor remains active, transfer to that executor.
            graph=lab.f(0,'graph_create',{'nodes':[{'id':'wait','peer':'b','project':'demo','objective':'WAIT_FOR_CANCEL'}]})
            tid=graph['nodes'][0]['task_id'];eventually(lambda:rpc(b,{'op':'task','task_id':tid})['state']=='running')
            context_file=Path(temp)/'handoff-context.txt';context_file.write_text('Coordination context artifact')
            context_artifact=lab.done_job(0,lab.f(0,'artifact_import',{'task_id':tid,'path':str(context_file)},True))
            handoff=lab.f(0,'handoff',{'graph_id':graph['id'],'peer':'b'})
            eventually(lambda:lab.f(1,'graph_get',{'graph_id':graph['id']})['coordinator']==lab.ids[1])
            assert any(x['digest']==context_artifact['digest'] for x in lab.f(1,'artifacts',{'task_id':tid}))
            h=next(x for x in lab.f(1,'overview')['handoffs'] if x['id']==handoff['id']);assert h['phase']=='committed' and h['certificate']['signature']
            print('PASS: live coordinator handoff, barrier, signed commit, epoch installation',flush=True)
            lab.stop(1);lab.start(1) # release fixture waiting turn conservatively
            coordinator=lab.f(0,'task_start',{'project':'demo','objective':'COORDINATOR_TEST'})
            consent=eventually(lambda:next((g for g in lab.f(0,'collaboration_list')['collaborations'] if g.get('owner_task')==coordinator['id']),None))
            lab.f(0,'collaboration_decide',{'collaboration_id':consent['id'],'digest':consent['digest'],'decision':'approve'},True)
            eventually(lambda:any(q['state']=='answered' for q in lab.f(0,'overview')['questions']))
            eventually(lambda:terminal(a,coordinator['id']))
            child=lab.f(0,'children',{'task_id':coordinator['id']})[0]
            eventually(lambda:terminal(a,child['id']))
            print('PASS: managed coordinator, scoped nested delegation, question/answer and automatic resumption',flush=True)
            # A2A task visibility, idempotent message submission, SSE.
            token=(a/'a2a.token').read_text();url=f'http://127.0.0.1:{lab.gateway}/'
            def a2a(method,params):
                req=urllib.request.Request(url,json.dumps({'jsonrpc':'2.0','id':1,'method':method,'params':params}).encode(),{'Content-Type':'application/json','Authorization':'Bearer '+token})
                return json.load(urllib.request.urlopen(req,timeout=10))
            params={'message':{'kind':'message','role':'user','messageId':'repeatable-a2a','parts':[{'kind':'text','text':'A2A_TEST'}]},'metadata':{'peer':'b','project':'demo'}}
            assert 'error' in a2a('message/send',params)
            gateway_consent=next(g for g in lab.f(0,'collaboration_list')['collaborations'] if g['purpose']=='A2A_TEST')
            lab.f(0,'collaboration_decide',{'collaboration_id':gateway_consent['id'],'digest':gateway_consent['digest'],'decision':'approve'},True)
            result=a2a('message/send',params)['result'];assert a2a('message/send',params)['result']['id']==result['id'];eventually(lambda:a2a('tasks/get',{'id':result['id']})['result']['status']['state']=='completed')
            assert 'error' in a2a('tasks/get',{'id':task})
            req=urllib.request.Request(url,json.dumps({'jsonrpc':'2.0','id':2,'method':'tasks/resubscribe','params':{'id':result['id']}}).encode(),{'Content-Type':'application/json','Authorization':'Bearer '+token})
            assert b'"final":true' in urllib.request.urlopen(req,timeout=10).read()
            print('PASS: A2A message deduplication, ownership, task mapping and SSE',flush=True)
        except Exception:
            for d in lab.dirs:
                if (d/'test.log').exists():print(d.name,(d/'test.log').read_text()[-7000:])
            raise
        finally:lab.close()
if __name__=='__main__':run()

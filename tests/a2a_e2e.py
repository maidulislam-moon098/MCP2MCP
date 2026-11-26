"""HTTPS A2A interoperability/security checks using real TLS and fixture agents."""
import os
os.environ['FABRIC_TEST_A2A']='1'
from full_e2e import Lab
from e2e import rpc,eventually,terminal
from pathlib import Path
import tempfile,json,ssl,urllib.request,uuid,base64

def pem(label,s):return f'-----BEGIN {label}-----\n'+ '\n'.join(s[i:i+64] for i in range(0,len(s),64))+f'\n-----END {label}-----\n'
def client(lab,who=0,server=1,root=None):
    root=server if root is None else root
    trust=json.loads((lab.dirs[root]/'a2a-identity.json').read_text())
    ctx=ssl.create_default_context(cadata=pem('CERTIFICATE',trust['certificate']))
    if who is not None:
        own=json.loads((lab.dirs[who]/'a2a-identity.json').read_text())
        path=lab.root/f'client-{who}.pem';path.write_text(pem('CERTIFICATE',own['certificate'])+pem('PRIVATE KEY',own['key']));path.chmod(0o600)
        ctx.load_cert_chain(path)
    def call(method=None,params=None):
        data=None if method is None else json.dumps({'jsonrpc':'2.0','id':'test-request','method':method,'params':params or {}}).encode()
        url=f'https://127.0.0.1:{lab.ports[server]}/'+('.well-known/agent-card.json' if data is None else '')
        with urllib.request.urlopen(urllib.request.Request(url,data,{'Content-Type':'application/json'}),context=ctx,timeout=8) as r:return json.load(r)
    return call

def must_fail(fn):
    try:fn()
    except (OSError,ssl.SSLError):return
    raise AssertionError('connection unexpectedly accepted')
def run():
    with tempfile.TemporaryDirectory(prefix='fabric-a2a-') as temp:
        lab=Lab(Path(temp));a,b=lab.dirs[:2]
        try:
            eventually(lambda:all(p['connected'] for p in rpc(a,{'op':'peers'})))
            assert rpc(a,{'op':'status'})['transport']=='a2a'
            api=client(lab)
            card=api();assert card['protocolVersion']=='0.3.0' and card['securitySchemes']['device']['type']=='mutualTLS'
            must_fail(client(lab,None));must_fail(client(lab,2));must_fail(client(lab,0,root=0))
            print('PASS: mutual TLS rejects missing/unpaired client certificates and incorrect server trust',flush=True)
            params={'message':{'kind':'message','role':'user','messageId':'arbitrary-standard-a2a-id','parts':[{'kind':'text','text':'Inspect this project'}]},'metadata':{'project':'demo'}}
            accepted=api('message/send',params);assert 'result' in accepted,accepted
            tid=accepted['result']['id'];assert accepted['result']['kind']=='task'
            eventually(lambda:(api('tasks/get',{'id':tid})['result']['status']['state']=='completed'))
            assert api('message/send',params)['result']['id']==tid
            changed=json.loads(json.dumps(params));changed['message']['parts'][0]['text']='different work'
            assert 'error' in api('message/send',changed)
            assert 'error' in api('tasks/get',{'id':str(uuid.uuid4())})
            assert api('nonexistent')['error']['code']==-32601
            assert api('message/stream',params)['error']['code']==-32601
            print('PASS: standard A2A messages/tasks, arbitrary IDs, durable deduplication and conflict rejection',flush=True)
            other=json.loads(json.dumps(params));other['message']['messageId']='unauthorized-project';other['metadata']['project']='private'
            assert 'error' in api('message/send',other)
            ep=json.loads((lab.dirs[2]/'a2a-identity.json').read_text())
            lab.stop(1)
            cfg=(b/'config.toml').read_text();cfg+='\n[[peers]]\nname="third"\nid='+json.dumps(lab.ids[2])+'\naddresses=[]\nallow_projects=["demo"]\na2a={urls=["https://127.0.0.1:'+str(lab.ports[2])+'/"],certificate='+json.dumps(ep['certificate'])+'}\n'
            (b/'config.toml').write_text(cfg);lab.start(1)
            outsider=client(lab,2)
            assert outsider()['protocolVersion']=='0.3.0'
            assert 'error' in outsider('tasks/get',{'id':tid})
            assert 'error' in outsider('tasks/cancel',{'id':tid})
            follow={'message':{'kind':'message','role':'user','messageId':'cross-owner-message','taskId':tid,'parts':[{'kind':'text','text':'take over'}]}}
            assert 'error' in outsider('message/send',follow)
            assert api('message/send',params)['result']['id']==tid
            print('PASS: project grants, cross-device task isolation and deduplication after restart',flush=True)
            wait=json.loads(json.dumps(params));wait['message']['messageId']='cancel-work';wait['message']['parts'][0]['text']='WAIT_FOR_CANCEL'
            waiting=api('message/send',wait)['result']['id'];eventually(lambda:api('tasks/get',{'id':waiting})['result']['status']['state']=='working')
            assert 'result' in api('tasks/cancel',{'id':waiting})
            eventually(lambda:api('tasks/get',{'id':waiting})['result']['status']['state']=='canceled')
            lab.stop(1);eventually(lambda:not rpc(a,{'op':'peers'})[0]['connected'])
            lab.start(1);eventually(lambda:rpc(a,{'op':'peers'})[0]['connected'])
            print('PASS: standard cancellation and accurate disconnect/reconnect health',flush=True)
        finally:lab.close()
if __name__=='__main__':run()

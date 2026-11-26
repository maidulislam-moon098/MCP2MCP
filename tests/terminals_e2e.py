"""Real encrypted peers and real PTYs. No model calls or saved user configuration."""
from full_e2e import Lab
from e2e import rpc,eventually
from pathlib import Path
import tempfile,uuid,base64,json,sqlite3,time
class TerminalLab(Lab):
    def start(self,i):
        config=self.dirs[i]/'config.toml'
        data=config.read_text().replace('runtime = "codex"','runtime = "opencode"').replace(str(self.fixture),str(self.root/'terminal'))
        config.write_text(data)
        super().start(i)
    def f(self,i,action,args=None,human=True):return super().f(i,action,args,human)
def run():
    with tempfile.TemporaryDirectory(prefix='fabric-terminal-') as tmp:
        root=Path(tmp);fixture=root/'terminal';fixture.write_bytes((Path(__file__).parent/'fixtures/terminal.py').read_bytes());fixture.chmod(0o700)
        lab=TerminalLab(root)
        try:
            sid=str(uuid.uuid4());args={'peer':'b','project':'demo','objective':'remote visible work','session_id':sid,'cols':60,'rows':20}
            try:lab.f(0,'terminal_open',args);raise AssertionError('terminal started without opt-in')
            except ValueError as e:assert 'disabled' in str(e)
            for i in (0,1):
                c=lab.f(i,'config_get');c['projects']['demo']['terminal_enabled']=True;c['projects']['demo']['writable']=False
                lab.f(i,'config_set',c);lab.stop(i);lab.start(i)
            v=lab.f(0,'terminal_open',args);assert v['id']==sid
            assert lab.f(0,'terminal_open',args)['id']==sid
            output=bytearray();cursor=0
            def read_until(needle):
                def check():
                    nonlocal cursor
                    r=lab.f(0,'terminal_read',{'session_id':sid,'after':cursor});data=base64.b64decode(r['data']);assert r['start']==cursor;cursor=r['cursor'];output.extend(data)
                    return needle in output
                eventually(check)
            read_until('PTY_READY café 世界'.encode());read_until(b'PROMPT:remote visible work');read_until(b'PERMISSION:deny')
            print('PASS: terminal opt-in, real PTY, ANSI/UTF-8 output, prompt and read-only policy',flush=True)
            data={'session_id':sid,'data':base64.b64encode(b'hello\r').decode(),'input_id':str(uuid.uuid4())}
            try:lab.f(0,'terminal_input',data,False);raise AssertionError('agent took keyboard control')
            except ValueError:pass
            lab.f(0,'terminal_input',data);lab.f(0,'terminal_input',data);read_until(b'INPUT:68656c6c6f0d')
            time.sleep(.3);read_until(b'INPUT:68656c6c6f0d');assert output.count(b'INPUT:68656c6c6f0d')==1
            lab.f(0,'terminal_resize',{'session_id':sid,'cols':91,'rows':31});read_until(b'RESIZE:91x31')
            lab.f(0,'terminal_input',{'session_id':sid,'data':'Aw==','input_id':str(uuid.uuid4())});read_until(b'INTERRUPTED')
            print('PASS: human keyboard ownership, input deduplication, resize and Ctrl-C',flush=True)
            # Restart the viewing daemon: remote process keeps running, cursor resumes.
            lab.stop(0);lab.start(0)
            eventually(lambda:lab.f(0,'terminal_read',{'session_id':sid,'after':cursor})['session']['state']=='running')
            lab.f(0,'terminal_input',{'session_id':sid,'data':base64.b64encode(b'reconnect\r').decode(),'input_id':str(uuid.uuid4())});read_until(b'INPUT:7265636f6e6e6563740d')
            assert len(lab.f(0,'terminal_list'))==1
            print('PASS: viewing-device restart, session rediscovery and output replay',flush=True)
            # A third paired device may not read a terminal it did not initiate.
            lab.start(2)
            mirrored=lab.f(0,'terminal_list')[0];mirrored['owner']=lab.ids[2]
            with sqlite3.connect(lab.dirs[2]/'fabric.db') as db:db.execute('INSERT INTO objects(namespace,id,value) VALUES(?,?,?)',('terminal_sessions',sid,json.dumps(mirrored)))
            try:lab.f(2,'terminal_read',{'session_id':sid});raise AssertionError('third peer read terminal')
            except ValueError:pass
            print('PASS: other paired devices cannot hijack/read terminal sessions',flush=True)
            lab.f(0,'terminal_input',{'session_id':sid,'data':base64.b64encode(b'quit\r').decode(),'input_id':str(uuid.uuid4())});read_until(b'FINAL_SCREEN')
            eventually(lambda:lab.f(0,'terminal_read',{'session_id':sid,'after':cursor})['session']['state']=='exited')
            reverse=lab.f(1,'terminal_open',{'peer':'a','project':'demo','objective':'reverse','session_id':str(uuid.uuid4())})
            eventually(lambda:lab.f(1,'terminal_read',{'session_id':reverse['id']})['session']['state']=='running')
            lab.f(1,'terminal_close',{'session_id':reverse['id']})
            eventually(lambda:lab.f(1,'terminal_read',{'session_id':reverse['id']})['session']['state']=='closed')
            print('PASS: final output retained, reverse direction and remote stop',flush=True)
        finally:lab.close()
if __name__=='__main__':run()

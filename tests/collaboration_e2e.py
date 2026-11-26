"""Task consent over real encrypted peers; fixture agents, no model calls."""
from full_e2e import Lab
from e2e import rpc,eventually,terminal
from pathlib import Path
import tempfile,uuid,json,sqlite3,time

def denied(fn,part=None):
    try:fn()
    except ValueError as e:
        if part:assert part.lower() in str(e).lower(),str(e)
        return
    raise AssertionError('operation unexpectedly allowed')
def run():
    with tempfile.TemporaryDirectory(prefix='fabric-consent-') as temp:
        lab=Lab(Path(temp))
        try:
            def proposal(i,peer='b',purpose='Inspect the backend tests'):
                return lab.f(i,'collaboration_request',{'peer':peer,'project':'demo','purpose':purpose,'request_id':str(uuid.uuid4())})
            def assign(i,g,text='inspect'):
                return lab.f(i,'collaboration_delegate',{'collaboration_id':g['id'],'objective':text,'request_id':str(uuid.uuid4())})
            def decide(i,g):return lab.f(i,'collaboration_decide',{'collaboration_id':g['id'],'digest':g['digest'],'decision':'approve'},True)
            g=proposal(0)
            assert g['state']=='pending' and rpc(lab.dirs[1],{'op':'tasks'})==[]
            denied(lambda:assign(0,g),'not active')
            denied(lambda:lab.f(0,'collaboration_decide',{'collaboration_id':g['id'],'digest':g['digest'],'decision':'approve'}),'human')
            denied(lambda:lab.f(0,'collaboration_decide',{'collaboration_id':g['id'],'digest':'forged','decision':'approve'},True),'changed')
            denied(lambda:lab.delegate('bypass'),'permission')
            for action in ('terminal_open','graph_create','negotiate','offer_accept','child_delegate','handoff'):
                denied(lambda:lab.f(0,action,{}))
            print('PASS: no remote work before consent, human-only approval, exact digest and bypass guards',flush=True)
            decide(0,g);t=assign(0,g);eventually(lambda:terminal(lab.dirs[0],t['id']))
            assert 'CODEX_FIXTURE_OK' in terminal(lab.dirs[0],t['id'])['result']
            eventually(lambda:any(e['kind']=='runtime_progress' and 'CODEX_FIXTURE_OK' in e['text'] for e in rpc(lab.dirs[0],{'op':'events','task_id':t['id']})))
            second=assign(0,g,'follow-up investigation');eventually(lambda:terminal(lab.dirs[0],second['id']))
            assert lab.f(0,'collaboration_status',{'collaboration_id':g['id']})['grant']['state']=='approved'
            print('PASS: one approval covers multiple assignments and real remote results',flush=True)
            lab.f(0,'collaboration_control',{'collaboration_id':g['id'],'mode':'pause'},True)
            denied(lambda:assign(0,g),'not active')
            rpc(lab.dirs[0],{'op':'message','task_id':t['id'],'text':'approved follow-up','request_id':str(uuid.uuid4())})
            eventually(lambda:'approved follow-up' in (terminal(lab.dirs[0],t['id']) or {}).get('result',''))
            lab.f(0,'collaboration_control',{'collaboration_id':g['id'],'mode':'resume'},True)
            # Bidirectional questions are delivered to the initiating task.
            child=assign(0,g,'QUESTION_CHILD_TEST')
            q=eventually(lambda:next((q for q in lab.f(0,'overview')['questions'] if q['task_id']==child['id']),None))
            lab.f(0,'answer',{'question_id':q['id'],'text':'Use fixture tests'})
            eventually(lambda:terminal(lab.dirs[0],child['id']))
            print('PASS: pause blocks delegation while messages continue; remote questions and answers resume workers',flush=True)
            lab.f(0,'collaboration_control',{'collaboration_id':g['id'],'mode':'end'},True)
            denied(lambda:assign(0,g),'not active')
            denied(lambda:rpc(lab.dirs[0],{'op':'message','task_id':t['id'],'text':'blocked'}),'not active')
            def revoked():
                with sqlite3.connect(lab.dirs[1]/'fabric.db') as db:return db.execute("SELECT count(*) FROM objects WHERE namespace='collaboration_revoked'").fetchone()[0]>0
            eventually(revoked)
            lab.stop(0);lab.start(0)
            denied(lambda:assign(0,g),'not active')
            print('PASS: revocation propagated and survives restart',flush=True)
            reverse=proposal(1,'a','Check the frontend');decide(1,reverse);r=assign(1,reverse);eventually(lambda:terminal(lab.dirs[1],r['id']))
            lab.f(1,'collaboration_finish',{'collaboration_id':reverse['id']});denied(lambda:assign(1,reverse))
            expiry=proposal(0)
            with sqlite3.connect(lab.dirs[0]/'fabric.db') as db:
                expiry['expires_at']=0;db.execute('UPDATE objects SET value=? WHERE namespace=? AND id=?',(json.dumps(expiry),'collaborations',expiry['id']))
            denied(lambda:decide(0,expiry),'expired')
            print('PASS: reverse collaboration, explicit task completion and expiry',flush=True)

            # P4: Scoped limits (max_tasks, allowed_operations), renewable leases, and no onward delegation.
            scoped=lab.f(0,'collaboration_request',{'peer':'b','project':'demo','purpose':'Scoped single task check','request_id':str(uuid.uuid4()),'max_tasks':1,'allowed_operations':['inspect','test'],'allow_delegation':False,'lease_seconds':300})
            assert scoped['max_tasks']==1 and scoped['allow_delegation'] is False and scoped['allowed_operations']==['inspect','test']
            scoped=decide(0,scoped)
            assert scoped.get('lease_expires_at',0)>0
            denied(lambda:lab.f(0,'collaboration_delegate',{'collaboration_id':scoped['id'],'objective':'unauthorized op','operation':'deploy','request_id':str(uuid.uuid4())}),'not allowed')
            s_task=assign(0,scoped,'WAIT_FOR_CANCEL')
            eventually(lambda:rpc(lab.dirs[1],{'op':'task','task_id':s_task['id']})['state']=='running')
            # Remote worker cannot onward-delegate unless allow_delegation is true.
            denied(lambda:lab.f(1,'child_delegate',{'task_id':s_task['id'],'peer':'a','project':'demo','objective':'onward work'},True),'allow_delegation')
            # Max tasks limit (1) blocks a second task under the same collaboration.
            denied(lambda:assign(0,scoped,'second task beyond budget'),'limit reached')
            # Lease expiry blocks new work until renewed via collaboration_control 'renew'.
            with sqlite3.connect(lab.dirs[0]/'fabric.db') as db:
                row=json.loads(db.execute('SELECT value FROM objects WHERE namespace=? AND id=?',('collaborations',scoped['id'])).fetchone()[0])
                row['lease_expires_at']=0
                db.execute('UPDATE objects SET value=? WHERE namespace=? AND id=?',(json.dumps(row),'collaborations',scoped['id']))
            denied(lambda:rpc(lab.dirs[0],{'op':'message','task_id':s_task['id'],'text':'blocked by expired lease'}),'lease expired')
            renewed=lab.f(0,'collaboration_control',{'collaboration_id':scoped['id'],'mode':'renew','lease_seconds':600},True)
            assert renewed['lease_expires_at']>time.time()
            def lease_propagated():
                with sqlite3.connect(lab.dirs[1]/'fabric.db') as db:
                    return db.execute("SELECT count(*) FROM objects WHERE namespace='collaboration_leases'").fetchone()[0]>0
            eventually(lease_propagated)
            print('PASS: scoped limits, no onward delegation, lease expiry and renewal propagation',flush=True)

            # P5: Structured activity stream, reconciliation, and truthful stopping (stop_requested -> stopped).
            clist=lab.f(0,'collaboration_list',{},True)
            assert 'activity' in clist and len(clist['activity'])>0
            kinds={item['kind'] for item in clist['activity']}
            assert {'accepted','session_started','question'} <= kinds, kinds
            assert all({'timestamp','peer','kind','summary','task_id'} <= set(item.keys()) for item in clist['activity'])
            # Stop remote peer while s_task is running; reconcile reports status_unknown while offline.
            lab.stop(1)
            rec_offline=lab.f(0,'task_reconcile',{'task_id':s_task['id']})
            assert rec_offline['reconciliation_status']=='status_unknown' and rec_offline['reachable'] is False
            # Request stop while remote peer is offline: state must be stop_requested / cancellation_requested, NOT stopped!
            stopped_grant=lab.f(0,'collaboration_control',{'collaboration_id':scoped['id'],'mode':'stop'},True)
            assert stopped_grant['stop_status']=='stop_requested'
            t_offline=rpc(lab.dirs[0],{'op':'task','task_id':s_task['id']})
            assert t_offline['state']=='cancellation_requested' and t_offline.get('stop_status')=='stop_requested'
            # Bring remote peer back online: cancellation is confirmed and stop_status transitions to stopped.
            lab.start(1)
            eventually(lambda:terminal(lab.dirs[0],s_task['id'],'cancelled'))
            t_online=rpc(lab.dirs[0],{'op':'task','task_id':s_task['id']})
            assert t_online['state']=='cancelled' and t_online.get('stop_status')=='stopped'
            status_after=lab.f(0,'collaboration_status',{'collaboration_id':scoped['id']})
            assert status_after['grant']['stop_status']=='stopped'
            print('PASS: structured activity stream, offline reconciliation and truthful stopping',flush=True)
        finally:lab.close()
if __name__=='__main__':run()

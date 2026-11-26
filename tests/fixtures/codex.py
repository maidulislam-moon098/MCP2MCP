#!/usr/bin/env python3
"""Deterministic app-server fixture. No model calls; validates production adapter IO."""
import json
import sys
import uuid
import re, tomllib, urllib.request
from pathlib import Path


def emit(value):
    print(json.dumps(value), flush=True)


overrides={}
for arg in sys.argv[1:]:
    if arg.startswith('mcp_servers.fabric.'):
        key,value=arg.split('=',1)
        overrides[key]=tomllib.loads('value='+value)['value']
def fabric(action,args):
    directory=Path(overrides['mcp_servers.fabric.args'][1])
    token=overrides['mcp_servers.fabric.env.FABRIC_SESSION_TOKEN']
    endpoint=json.loads((directory/'daemon.json').read_text())['url']
    command={'op':'fabric','action':action,'args':args}
    request=urllib.request.Request(endpoint+'/rpc',json.dumps(command).encode(),{'Authorization':'Bearer '+token,'Content-Type':'application/json'})
    response=json.load(urllib.request.urlopen(request,timeout=10))
    assert 'error' not in response,response
    return response['ok']

session = None
turn = None
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params", {})
    reply = {"id": request.get("id")}
    if request.get("id") == "approval-1" and "result" in request:
        assert request["result"]["decision"] == "accept"
        emit({"method":"item/completed","params":{"threadId":session,"item":{"type":"agentMessage","text":"APPROVED"}}})
        emit({"method":"turn/completed","params":{"threadId":session,"turn":{"id":turn,"status":"completed"}}})
        continue
    if method == "initialized":
        continue
    if method == "initialize":
        reply["result"] = {"userAgent": "fabric-test-fixture"}
    elif method in ("thread/start", "thread/resume"):
        assert params["approvalPolicy"] in ("never", "on-request")
        assert params["sandbox"] in ("read-only", "workspace-write")
        session = params.get("threadId", "thread_" + str(uuid.uuid4()))
        reply["result"] = {"thread": {"id": session}}
    elif method == "turn/start":
        assert params["threadId"] == session
        turn = "turn_" + str(uuid.uuid4())
        text = params["input"][0]["text"]
        own=overrides.get('mcp_servers.fabric.env.FABRIC_TASK_ID')
        if 'COORDINATOR_TEST' in text:
            fabric('collaboration_request',{'peer':'b','project':'demo','purpose':'Coordinate the requested test work with Linux','request_id':str(uuid.uuid4())})
            fabric('task_yield',{'task_id':own})
        elif 'Collaboration permission is "approved"' in text:
            cid=re.search(r'collaboration_id "?([0-9a-f-]+)',text)
            fabric('collaboration_delegate',{'collaboration_id':cid.group(1),'objective':'QUESTION_CHILD_TEST','request_id':str(uuid.uuid4())})
            fabric('task_yield',{'task_id':own})
        elif 'QUESTION_CHILD_TEST' in text:
            fabric('question',{'task_id':own,'text':'Which test strategy should I use?'})
            fabric('task_yield',{'task_id':own})
        elif 'asks: Which test strategy' in text:
            qid=re.search(r'question_id ([0-9a-f-]+)',text).group(1)
            fabric('answer',{'task_id':own,'question_id':qid,'text':'Use the deterministic fixture suite.'})
            fabric('task_yield',{'task_id':own})
        if "EDIT_ISOLATED" in text:
            Path("file.txt").write_text("worker changes")
        reply["result"] = {"turn": {"id": turn}}
        if "APPROVAL_TEST" in text:
            emit(reply)
            emit({"id":"approval-1","method":"item/commandExecution/requestApproval","params":{"threadId":session,"turnId":turn,"itemId":"command-1","command":"echo approval-fixture","cwd":str(Path.cwd())}})
            continue
        if "WAIT_FOR_CANCEL" in text:
            emit(reply)
            continue
        # Deliberately notify BEFORE the RPC response. Real adapters must retain it.
        emit({"method": "item/completed", "params": {"threadId": session, "item": {"type": "agentMessage", "text": "CODEX_FIXTURE_OK: " + ("coordination turn" if any(x in text for x in ["COORDINATOR_TEST","QUESTION_CHILD_TEST","asks: Which test strategy"]) else text.split("\n\n", 1)[-1])}}})
        emit({"method": "turn/completed", "params": {"threadId": session, "turn": {"id": turn, "status": "completed"}}})
    elif method == "turn/interrupt":
        emit({"method": "turn/completed", "params": {"threadId": session, "turn": {"id": turn, "status": "interrupted"}}})
        reply["result"] = {}
    else:
        raise AssertionError(method)
    emit(reply)

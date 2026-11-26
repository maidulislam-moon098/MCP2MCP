"""Two real daemons + encrypted peer connections + protocol fixture agents.

Run after cargo build: python3 tests/e2e.py
All identities, configs, databases and agent state are temporary. No model usage.
"""
import json
import os
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/debug/fabric"


def eventually(fn, timeout=25):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            value = fn()
            if value:
                return value
        except (OSError, ValueError, KeyError, AssertionError) as error:
            last = error
        time.sleep(0.1)
    raise AssertionError(f"condition timed out: {last}")


def rpc(directory, command, token=None):
    endpoint = json.loads((directory / "daemon.json").read_text())
    token = token or (directory / "local.token").read_text()
    req = urllib.request.Request(endpoint["url"] + "/rpc", json.dumps(command).encode(), {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
    try:
        response = urllib.request.urlopen(req, timeout=10)
    except urllib.error.HTTPError as error:
        response = error
    data = json.load(response)
    if "error" in data:
        raise ValueError(data["error"])
    return data["ok"]


def terminal(directory, task, state="succeeded"):
    value = rpc(directory, {"op": "task", "task_id": task})
    if value["state"] in ("failed", "recovery_required") and state not in ("failed", "recovery_required"):
        raise RuntimeError(value)
    return value if value["state"] == state else None


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def mcp_request(process, method, params, request_id):
    process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params}) + "\n")
    process.stdin.flush()
    while True:
        line = process.stdout.readline()
        assert line, "MCP process closed unexpectedly"
        value = json.loads(line)
        if value.get("id") == request_id:
            assert "error" not in value, value
            return value["result"]


def run():
    # These transport regressions model explicit human requests. Agent consent is
    # exercised separately in collaboration_e2e.py and the MCP discovery below.
    def user_rpc(directory, command, token=None):
        if token is None and command.get('op') in ('delegate','message'):
            token=(directory/'human.token').read_text()
        return rpc(directory,command,token)

    with tempfile.TemporaryDirectory(prefix="fabric-e2e-") as tmp:
        tmp = Path(tmp)
        project = tmp / "project"
        project.mkdir()
        subprocess.run(["git", "init", "-q", project], check=True)
        subprocess.run(["git", "-C", project, "config", "user.name", "Fabric Tests"], check=True)
        subprocess.run(["git", "-C", project, "config", "user.email", "fabric-tests@example.invalid"], check=True)
        (project / "file.txt").write_text("original")
        subprocess.run(["git", "-C", project, "add", "file.txt"], check=True)
        subprocess.run(["git", "-C", project, "commit", "-qm", "base"], check=True)
        processes = []
        logs = []
        for fixture in ("codex", "opencode"):
            path = tmp / fixture
            path.write_bytes((ROOT / "tests/fixtures" / (fixture + ".py")).read_bytes())
            path.chmod(0o700)
        a, b = tmp / "a", tmp / "b"
        ports = [port(), port()]
        ids = []
        for directory, name, p in zip((a, b), ("alpha", "beta"), ports):
            value = subprocess.check_output([BIN, "--data-dir", directory, "init", "--name", name, "--port", str(p)], text=True)
            ids.append(json.loads(value)["peer_id"])
        endpoints = [json.loads(subprocess.check_output([BIN, "--data-dir", d, "identity"], text=True))["a2a"] for d in (a, b)]
        for index, directory in enumerate((a, b)):
            peer_id = ids[1-index]
            address = f"/ip4/127.0.0.1/tcp/{ports[1-index]}"
            ep = endpoints[1-index]
            a2a_toml = f'a2a = {{ urls = {json.dumps(ep["urls"])}, certificate = {json.dumps(ep["certificate"])} }}\n'
            with (directory / "config.toml").open("a") as config:
                config.write(f'\n[[peers]]\nname = "other"\nid = "{peer_id}"\n{a2a_toml}addresses = ["{address}"]\nallow_projects = ["demo"]\n')
                config.write(f'\n[projects.demo]\npath = {json.dumps(str(project))}\nruntime = "codex"\nexecutable = {json.dumps(str(tmp / "codex"))}\nwritable = false\n')

        def start(directory):
            log = (directory / "test.log").open("a")
            logs.append(log)
            process = subprocess.Popen([BIN, "--data-dir", directory, "serve"], stdout=log, stderr=log)
            processes.append(process)
            eventually(lambda: user_rpc(directory, {"op": "status"}) if process.poll() is None else (_ for _ in ()).throw(RuntimeError((directory / "test.log").read_text())))
            return process

        try:
            pa = start(a)
            # Submit while beta is offline. Also retry the identical request.
            request_id = str(uuid.uuid4())
            submit = {"op": "delegate", "peer": "other", "project": "demo", "objective": "hello from alpha", "request_id": request_id}
            task = user_rpc(a, submit)["id"]
            assert user_rpc(a, submit)["id"] == task
            assert user_rpc(a, {"op": "task", "task_id": task})["state"] == "queued"
            # Restart the sender while the durable outbox is still pending.
            pa.send_signal(signal.SIGINT); pa.wait(timeout=10)
            pa = start(a)
            pb = start(b)
            result = eventually(lambda: terminal(a, task))
            assert "CODEX_FIXTURE_OK: hello from alpha" in result["result"], result
            assert len(user_rpc(b, {"op": "tasks"})) == 1
            print("PASS: QUIC delivery, offline queue, sender restart, dedup, Codex adapter", flush=True)

            # Origin's message starts a separate turn on the existing managed session.
            original_session = user_rpc(b, {"op": "task", "task_id": task})["session"]
            user_rpc(a, {"op": "message", "task_id": task, "text": "follow up"})
            eventually(lambda: "follow up" in (terminal(a, task) or {}).get("result", ""))
            assert user_rpc(b, {"op": "task", "task_id": task})["session"] == original_session
            print("PASS: follow-up resumes the same managed session", flush=True)

            # Human participants can message their existing task. Scoped tokens are covered separately.
            waiting = user_rpc(a, {"op": "delegate", "peer": "other", "project": "demo", "objective": "WAIT_FOR_CANCEL"})["id"]
            eventually(lambda: terminal(a, waiting, "running"))
            user_rpc(b, {"op": "message", "task_id": waiting, "text": "question from beta"})
            eventually(lambda: any(e["text"] == "question from beta" for e in user_rpc(a, {"op": "events", "task_id": waiting})))
            user_rpc(a, {"op": "cancel", "task_id": waiting})
            eventually(lambda: terminal(a, waiting, "cancelled"))
            print("PASS: peer messages and confirmed cancellation", flush=True)

            denied = user_rpc(a, {"op": "delegate", "peer": "other", "project": "forbidden", "objective": "must not run"})["id"]
            rejected = eventually(lambda: terminal(a, denied, "failed"))
            assert "not authorized" in rejected["result"]
            try:
                user_rpc(a, {"op": "status"}, token="invalid")
                raise AssertionError("invalid local token accepted")
            except ValueError:
                pass
            print("PASS: project grants and local API authentication", flush=True)

            # Kill a running executor: its runtime outcome is unknown, never retried.
            crash = user_rpc(a, {"op": "delegate", "peer": "other", "project": "demo", "objective": "WAIT_FOR_CANCEL"})["id"]
            eventually(lambda: terminal(a, crash, "running"))
            pb.kill(); pb.wait(timeout=10)
            pb = start(b)
            eventually(lambda: terminal(a, crash, "recovery_required"))
            print("PASS: crash recovery does not rerun an ambiguous execution", flush=True)

            # MCP SDK handshake, discover tools, execute a real local-daemon call.
            mcp = subprocess.Popen([BIN, "--data-dir", a, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            processes.append(mcp)
            mcp_request(mcp, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1"}}, 1)
            mcp.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n"); mcp.stdin.flush()
            tools = mcp_request(mcp, "tools/list", {}, 2)["tools"]
            assert {t["name"] for t in tools} >= {"collaboration_request", "collaboration_delegate", "peer_message", "events_wait"}
            call = mcp_request(mcp, "tools/call", {"name": "peers_list", "arguments": {}}, 3)
            assert not call.get("isError"), call
            mcp.stdin.close(); mcp.wait(timeout=10)
            print("PASS: MCP handshake, tool discovery, and tool execution", flush=True)

            pb.send_signal(signal.SIGINT); pb.wait(timeout=10)
            config = (b / "config.toml").read_text().replace("writable = false", "writable = true")
            (b / "config.toml").write_text(config)
            pb = start(b)
            isolated = user_rpc(a, {"op": "delegate", "peer": "other", "project": "demo", "objective": "EDIT_ISOLATED"})["id"]
            result = eventually(lambda: terminal(a, isolated))
            assert (project / "file.txt").read_text() == "original"
            assert Path(result["workspace"]).joinpath("file.txt").read_text() == "worker changes"
            assert result["base_revision"]
            print("PASS: writable task isolated in a persistent Git worktree", flush=True)

            # Restart both and change alpha's executor to OpenCode. Beta now originates work in reverse.
            for process in (pa, pb):
                process.send_signal(signal.SIGINT); process.wait(timeout=10)
            config = (a / "config.toml").read_text()
            config = config.replace('runtime = "codex"', 'runtime = "opencode"').replace(str(tmp / "codex"), str(tmp / "opencode"))
            (a / "config.toml").write_text(config)
            pa, pb = start(a), start(b)
            reverse = user_rpc(b, {"op": "delegate", "peer": "other", "project": "demo", "objective": "hello from beta"})["id"]
            result = eventually(lambda: terminal(b, reverse))
            assert "OPENCODE_FIXTURE_OK: hello from beta" in result["result"], result
            print("PASS: reverse delegation over TCP and OpenCode adapter", flush=True)
        except BaseException:
            for directory in (a, b):
                if (directory / "test.log").exists():
                    print((directory / "test.log").read_text()[-8000:])
            raise
        finally:
            for process in processes:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.kill(); process.wait()
            for log in logs:
                log.close()


if __name__ == "__main__":
    run()

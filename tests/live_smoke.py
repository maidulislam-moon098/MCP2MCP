"""Optional real-runtime smoke test. Uses the locally authenticated agent account.

python3 tests/live_smoke.py codex
python3 tests/live_smoke.py opencode
Creates temporary daemons and a read-only project. Makes one model request.
"""
import json
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
from e2e import BIN, eventually, port, rpc, terminal


def main(runtime, model=None):
    assert runtime in ("codex", "opencode")
    executable = shutil.which(runtime)
    assert executable, f"{runtime} is not installed"
    with tempfile.TemporaryDirectory(prefix="fabric-live-") as tmp:
        root = Path(tmp)
        project = root / "project"
        project.mkdir()
        a, b = root / "a", root / "b"
        ports = [port(), port()]
        ids = []
        processes, logs = [], []
        for directory, p in zip((a, b), ports):
            ids.append(json.loads(subprocess.check_output([BIN, "--data-dir", directory, "init", "--name", directory.name, "--port", str(p)], text=True))["peer_id"])
        for index, directory in enumerate((a, b)):
            with (directory / "config.toml").open("a") as file:
                file.write(f'\n[[peers]]\nname = "other"\nid = "{ids[1-index]}"\naddresses = ["/ip4/127.0.0.1/udp/{ports[1-index]}/quic-v1"]\nallow_projects = ["smoke"]\n')
                file.write(f'\n[projects.smoke]\npath = {json.dumps(str(project))}\nruntime = "{runtime}"\nexecutable = {json.dumps(executable)}\nwritable = false\n')
                if model:
                    file.write(f'model = {json.dumps(model)}\n')
        try:
            for directory in (a, b):
                log = (directory / "smoke.log").open("w")
                logs.append(log)
                processes.append(subprocess.Popen([BIN, "--data-dir", directory, "serve"], stdout=log, stderr=log))
                eventually(lambda: rpc(directory, {"op": "status"}))
            task = rpc(a, {"op": "delegate", "peer": "other", "project": "smoke", "objective": "Use the fabric MCP task_status tool to read this task's current state. Then reply exactly FABRIC_LIVE_OK if that tool worked. Do not read files, run commands, or modify anything."})["id"]
            result = eventually(lambda: terminal(a, task), timeout=150)
            assert "FABRIC_LIVE_OK" in result["result"], result
            assert any(event["kind"] == "worker_status_read" for event in rpc(b, {"op": "events", "task_id": task})), "The model did not actually call the scoped task-status API"
            print(json.dumps({"runtime": runtime, "state": result["state"], "result": result["result"]}, indent=2))
        finally:
            for process in processes:
                if process.poll() is None:
                    process.send_signal(signal.SIGINT)
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill(); process.wait()
            for log in logs:
                log.close()


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else "codex", sys.argv[2] if len(sys.argv) > 2 else None)

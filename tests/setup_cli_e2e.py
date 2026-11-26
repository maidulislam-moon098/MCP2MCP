"""Headless setup with a fake installed agent and isolated agent settings."""
from pathlib import Path
from e2e import BIN,rpc,eventually
import tempfile,subprocess,os,json,stat
with tempfile.TemporaryDirectory(prefix='fabric-cli-') as temp:
 root=Path(temp);project=root/'project';project.mkdir();directory=root/'device';bin_dir=root/'bin';bin_dir.mkdir()
 executable=bin_dir/'opencode';executable.write_text('#!/bin/sh\nexit 0\n');executable.chmod(0o700)
 settings=root/'opencode.jsonc';settings.write_text('{// existing settings\n"model":"test/model", "mcp":{}}')
 env={**os.environ,'PATH':str(bin_dir)+os.pathsep+os.environ['PATH'],'OPENCODE_CONFIG':str(settings)}
 try:
  r=subprocess.run([BIN,'--data-dir',directory,'setup'],input=f'Test computer\n{project}\nopencode\n127.0.0.1\nn\ny\n',text=True,capture_output=True,env=env,timeout=30)
  assert r.returncode==0,r.stderr+r.stdout
  c=json.loads(settings.read_text());assert c['model']=='test/model';assert Path(c['mcp']['agent-fabric']['command'][2]).resolve()==directory.resolve()
  assert list(root.glob('opencode.fabric-backup-*'))
  assert stat.S_IMODE(settings.stat().st_mode)==0o600
  assert rpc(directory,{'op':'status'})['name']=='Test computer'
  print('PASS: terminal-only setup, daemon startup, MCP registration, settings backup and private file permissions')
 finally:
  if (directory/'human.token').exists():
   try:rpc(directory,{'op':'fabric','action':'daemon_stop','args':{}},(directory/'human.token').read_text())
   except Exception:pass

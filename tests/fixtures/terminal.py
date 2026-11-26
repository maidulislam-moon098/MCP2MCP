#!/usr/bin/env python3
"""PTY fixture: no models, no filesystem operations; exercises raw interactive I/O."""
import os,sys,tty,signal,json
assert os.isatty(0) and os.isatty(1),'a real PTY is required'
tty.setraw(0)
def out(s):os.write(1,s.encode())
def resize(*_):
    size=os.get_terminal_size(0);out(f'\r\nRESIZE:{size.columns}x{size.lines}\r\n')
signal.signal(signal.SIGWINCH,resize)
out('\x1b[32mPTY_READY café 世界\x1b[0m\r\n')
if '--prompt' in sys.argv:out('PROMPT:'+sys.argv[sys.argv.index('--prompt')+1]+'\r\n')
if 'OPENCODE_CONFIG_CONTENT' in os.environ:
    config=json.loads(os.environ['OPENCODE_CONFIG_CONTENT']);out('PERMISSION:'+config['permission']['*']+'\r\n')
while True:
    data=os.read(0,4096)
    if not data:break
    if data==b'\x03':out('INTERRUPTED\r\n');continue
    out('INPUT:'+data.hex()+'\r\n')
    if data==b'quit\r':out('FINAL_SCREEN\r\n');break

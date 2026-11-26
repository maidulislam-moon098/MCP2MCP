#!/usr/bin/env python3
"""Generate opt-in launchd/systemd service definitions. Does not install or start them."""
import argparse
import platform
import plistlib
import shlex
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = ROOT / 'packaging' / 'linux' / 'agent-fabric.service.in'


def systemd_quote(value) -> str:
    s = str(value).replace('\\', '\\\\').replace('"', '\\"').replace('%', '%%').replace('$', '$$')
    return f'"{s}"'


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary', type=Path, required=True)
    p.add_argument('--data-dir', type=Path, default=None)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--system', default=platform.system(), choices=('Darwin', 'Linux'))
    a = p.parse_args()
    binary = a.binary.resolve(strict=True)
    directory = a.data_dir.resolve(strict=True) if a.data_dir else None
    a.output.parent.mkdir(parents=True, exist_ok=True)
    if a.system == 'Darwin':
        program_args = [str(binary)]
        if directory:
            program_args += ['--data-dir', str(directory)]
        program_args.append('serve')
        plist = {
            'Label': 'dev.agentfabric.daemon',
            'ProgramArguments': program_args,
            'KeepAlive': True,
            'RunAtLoad': True,
        }
        if directory:
            plist['StandardErrorPath'] = str(directory / 'service.log')
            plist['StandardOutPath'] = str(directory / 'service.log')
        a.output.write_bytes(plistlib.dumps(plist))
        print('Service definition generated. Install explicitly with launchctl bootstrap gui/$(id -u) '
              + shlex.quote(str(a.output.resolve())))
    elif a.system == 'Linux':
        fabric_exec = systemd_quote(binary)
        if directory:
            fabric_exec += f' --data-dir {systemd_quote(directory)}'
        a.output.write_text(TEMPLATE.read_text().replace('@FABRIC@', fabric_exec))
        print('Service definition generated. Copy it to ~/.config/systemd/user/agent-fabric.service, '
              'then run systemctl --user enable --now agent-fabric.service')
    else:
        raise SystemExit('Use Windows Task Scheduler to run fabric.exe --data-dir <directory> serve at sign-in.')


if __name__ == '__main__':
    main()

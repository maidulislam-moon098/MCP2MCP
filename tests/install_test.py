"""Verify the user-local Linux installer and service templates without touching real user settings."""
import os
import plistlib
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

with tempfile.TemporaryDirectory(prefix='fabric-install-') as tmp:
    root = Path(tmp)
    release = root / 'release'
    release.mkdir()
    shim = root / 'shim-bin'
    shim.mkdir()
    (shim / 'uname').write_text('#!/bin/sh\necho Linux\n')
    (shim / 'uname').chmod(0o755)
    systemctl_log = root / 'systemctl.log'
    (shim / 'systemctl').write_text(f'#!/bin/sh\necho "$@" >> "{systemctl_log}"\n')
    (shim / 'systemctl').chmod(0o755)

    for name in ('fabric', 'fabric-desktop'):
        (release / name).write_text('#!/bin/sh\nexit 0\n')
        (release / name).chmod(0o755)
    (release / 'install.sh').write_bytes((ROOT / 'scripts/install-linux.sh').read_bytes())
    (release / 'install.sh').chmod(0o755)
    (release / 'agent-fabric.service.in').write_bytes(
        (ROOT / 'packaging/linux/agent-fabric.service.in').read_bytes()
    )
    (release / 'agent-fabric.svg').write_bytes(
        (ROOT / 'desktop/src-tauri/icons/icon.svg').read_bytes()
    )

    data = root / 'local-root' / 'app data'
    bin_dir = root / 'local-root' / 'bin'
    cfg_dir = root / 'config-root'
    env = {
        **os.environ,
        'PATH': str(shim) + os.pathsep + os.environ['PATH'],
        'XDG_DATA_HOME': str(data),
        'XDG_CONFIG_HOME': str(cfg_dir),
    }

    subprocess.run(['sh', str(release / 'install.sh')], env=env, check=True)
    app = data / 'agent-fabric'
    assert (app / 'fabric').read_bytes() == (release / 'fabric').read_bytes()
    assert os.access(app / 'fabric-desktop', os.X_OK)
    assert (bin_dir / 'fabric').resolve() == (app / 'fabric').resolve()
    assert (bin_dir / 'fabric-desktop').resolve() == (app / 'fabric-desktop').resolve()
    assert (data / 'icons/hicolor/scalable/apps/agent-fabric.svg').is_file()

    desktop = (data / 'applications/agent-fabric.desktop').read_text()
    assert f'Exec="{app}/fabric-desktop"' in desktop
    assert 'Icon=agent-fabric' in desktop

    unit = (app / 'agent-fabric.service').read_text()
    assert f'ExecStart="{app}/fabric" serve' in unit
    assert 'Restart=on-failure' in unit
    assert not (cfg_dir / 'systemd/user/agent-fabric.service').exists()

    # Staged update + --enable-service
    (release / 'fabric').write_text('#!/bin/sh\necho updated\n')
    subprocess.run(['sh', str(release / 'install.sh'), '--enable-service'], env=env, check=True)
    assert 'updated' in (app / 'fabric').read_text()
    assert not (app / 'fabric.new').exists()
    assert (cfg_dir / 'systemd/user/agent-fabric.service').read_text() == unit
    logged = systemctl_log.read_text()
    assert '--user daemon-reload' in logged
    assert '--user enable --now agent-fabric.service' in logged

    # Verify scripts/install-service.py for both Linux systemd and macOS launchd
    state_dir = root / 'device state'
    state_dir.mkdir()
    linux_unit_out = root / 'generated' / 'agent-fabric.service'
    subprocess.run(
        [
            sys.executable,
            str(ROOT / 'scripts/install-service.py'),
            '--binary', str(app / 'fabric'),
            '--data-dir', str(state_dir),
            '--output', str(linux_unit_out),
            '--system', 'Linux',
        ],
        check=True,
    )
    rendered_linux = linux_unit_out.read_text()
    assert f'ExecStart="{(app / "fabric").resolve()}" --data-dir "{state_dir.resolve()}" serve' in rendered_linux
    assert 'Restart=on-failure' in rendered_linux

    darwin_plist_out = root / 'generated' / 'dev.agentfabric.daemon.plist'
    subprocess.run(
        [
            sys.executable,
            str(ROOT / 'scripts/install-service.py'),
            '--binary', str(app / 'fabric'),
            '--data-dir', str(state_dir),
            '--output', str(darwin_plist_out),
            '--system', 'Darwin',
        ],
        check=True,
    )
    plist = plistlib.loads(darwin_plist_out.read_bytes())
    assert plist['Label'] == 'dev.agentfabric.daemon'
    assert plist['ProgramArguments'] == [str((app / 'fabric').resolve()), '--data-dir', str(state_dir.resolve()), 'serve']

print('PASS: Linux user-local install, symlinks, icon, systemd --user unit, staged update, and service generator')

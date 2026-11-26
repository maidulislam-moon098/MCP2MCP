#!/usr/bin/env python3
"""Build a portable bundle on the target OS; never installs background services.

Linux:  dist/mcp2mcp-linux-<arch>.tar.gz (+ .zip) with fabric, fabric-desktop,
        install.sh, agent-fabric.service.in and the icon (all from packaging/linux).
        --deb additionally builds a Debian package with Tauri's bundler.
macOS:  dist/mcp2mcp-darwin-<arch>/mcp2mcp.app, signed ad-hoc by default
        (--sign-identity "Developer ID Application: ..." for distribution), and
        --dmg for a drag-to-Applications disk image.
"""
import argparse
import json
import os
import platform
import plistlib
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LINUX = ROOT / 'packaging' / 'linux'
TAURI = ROOT / 'desktop' / 'src-tauri'
DOCS = ('START-HERE.md', 'README.md', 'CHANGELOG.md', 'OPERATIONS.md', 'VALIDATION.md', 'DESIGN-0.3.md',
        'A2A-MIGRATION.md', 'A2A-PROTOCOL.md', 'MACOS-0.5.md', 'LICENSE')


def run(*cmd, **kw):
    print('+', ' '.join(str(c) for c in cmd), flush=True)
    subprocess.run([str(c) for c in cmd], check=True, **kw)


def version():
    return json.loads((TAURI / 'tauri.conf.json').read_text())['version']


def render_unit(fabric_exec: str) -> str:
    """Fill packaging/linux/agent-fabric.service.in; fabric_exec is already systemd-quoted."""
    return (LINUX / 'agent-fabric.service.in').read_text().replace('@FABRIC@', fabric_exec)


def systemd_quote(value) -> str:
    s = str(value).replace('\\', '\\\\').replace('"', '\\"').replace('%', '%%').replace('$', '$$')
    return f'"{s}"'


def tauri_cli():
    if os.environ.get('FABRIC_TAURI_CLI'):
        return os.environ['FABRIC_TAURI_CLI'].split()
    if shutil.which('cargo-tauri'):
        return ['cargo', 'tauri']
    if shutil.which('npx'):
        return ['npx', '--yes', '@tauri-apps/cli@^2']
    raise SystemExit('--deb needs the Tauri CLI: cargo install tauri-cli --version "^2" --locked')


def codesign(path: Path, identity: str):
    args = ['codesign', '--force', '--sign', identity]
    if identity != '-':
        args += ['--options', 'runtime', '--timestamp']
    run(*args, path)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out-root', type=Path, default=ROOT / 'dist', help='Output directory for app and installer')
    p.add_argument('--release', action='store_true')
    p.add_argument('--daemon-only', action='store_true')
    p.add_argument('--dmg', action='store_true', help='Create a drag-to-Applications disk image on macOS')
    p.add_argument('--deb', action='store_true', help='Also build a .deb with the Tauri bundler on Linux')
    p.add_argument('--sign-identity', default=os.environ.get('FABRIC_SIGN_IDENTITY', '-'),
                   help='macOS codesign identity; "-" (default) signs ad-hoc')
    a = p.parse_args()
    system = platform.system()
    if a.dmg and (system != 'Darwin' or a.daemon_only):
        raise SystemExit('--dmg needs a macOS desktop build')
    if a.deb and (system != 'Linux' or a.daemon_only or not a.release):
        raise SystemExit('--deb needs a Linux --release desktop build')

    profile = 'release' if a.release else 'debug'
    flags = ['--locked'] + (['--release'] if a.release else [])
    target = ROOT / 'target'
    env = {**os.environ, 'CARGO_TARGET_DIR': str(target)}
    run('cargo', 'build', *flags, cwd=ROOT, env=env)
    if not a.daemon_only:
        run('cargo', 'build', *flags, '--manifest-path', TAURI / 'Cargo.toml', '--features', 'custom-protocol',
            cwd=ROOT, env=env)

    label = f'mcp2mcp-{system.lower()}-{platform.machine()}'
    out = a.out_root / label
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    ext = '.exe' if os.name == 'nt' else ''
    shutil.copy2(target / profile / f'fabric{ext}', out / f'fabric{ext}')
    if not a.daemon_only:
        shutil.copy2(target / profile / f'fabric-desktop{ext}', out / f'fabric-desktop{ext}')
        if system == 'Darwin':
            build_app(out, a.sign_identity)
        elif system == 'Linux':
            shutil.copy2(LINUX / 'install.sh', out / 'install.sh')
            (out / 'install.sh').chmod(0o755)
            shutil.copy2(LINUX / 'agent-fabric.service.in', out / 'agent-fabric.service.in')
            (out / 'agent-fabric.service').write_text(render_unit('"%h/.local/bin/fabric"'))
            shutil.copy2(TAURI / 'icons' / 'icon.svg', out / 'agent-fabric.svg')
    for name in DOCS:
        if (ROOT / name).is_file():
            shutil.copy2(ROOT / name, out / name)
    if (ROOT / 'docs').is_dir():
        shutil.copytree(ROOT / 'docs', out / 'docs', dirs_exist_ok=True)
    if (ROOT / 'examples').is_dir():
        shutil.copytree(ROOT / 'examples', out / 'examples', dirs_exist_ok=True)

    archives = [shutil.make_archive(str(out), 'zip', out.parent, out.name)]
    if system == 'Linux':
        archives.append(shutil.make_archive(str(out), 'gztar', out.parent, out.name))
    print(f'Portable bundle: {out}')
    for archive in archives:
        print(f'Archive: {archive}')
    if a.dmg:
        build_dmg(out, a.sign_identity)
    if a.deb:
        build_deb(a.out_root, target, env)
    write_checksums(a.out_root)


def write_checksums(out_root: Path):
    import hashlib
    artifacts = sorted(
        p for p in out_root.iterdir()
        if p.is_file() and (p.name.endswith('.tar.gz') or p.suffix in ('.zip', '.deb', '.dmg'))
    )
    if not artifacts:
        return
    sums = out_root / 'SHA256SUMS'
    sums.write_text(''.join(f'{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n' for p in artifacts))
    print(f'Checksums: {sums}')


def build_app(out: Path, identity: str):
    app = out / 'mcp2mcp.app'
    contents = app / 'Contents'
    (contents / 'MacOS').mkdir(parents=True, exist_ok=True)
    for name in ('fabric', 'fabric-desktop'):
        shutil.copy2(out / name, contents / 'MacOS' / name)
    (contents / 'Resources').mkdir(exist_ok=True)
    shutil.copy2(TAURI / 'icons' / 'AgentFabric.icns', contents / 'Resources' / 'AgentFabric.icns')
    v = version()
    (contents / 'Info.plist').write_bytes(plistlib.dumps({
        'CFBundleName': 'mcp2mcp', 'CFBundleDisplayName': 'mcp2mcp',
        'CFBundleIdentifier': 'dev.agentfabric.desktop', 'CFBundleVersion': v,
        'CFBundleShortVersionString': v, 'CFBundleExecutable': 'fabric-desktop',
        'CFBundlePackageType': 'APPL', 'LSMinimumSystemVersion': '10.15', 'NSHighResolutionCapable': True,
        'CFBundleIconFile': 'AgentFabric.icns',
        'NSLocalNetworkUsageDescription': 'Find and connect to your other computers. '
                                          'Pairing and project access require your confirmation.',
        'NSBonjourServices': ['_fabric-pair._tcp'],
    }))
    # Sign nested code first, then the bundle (no --deep: it is deprecated for signing).
    codesign(contents / 'MacOS' / 'fabric', identity)
    codesign(app, identity)
    run('codesign', '--verify', '--strict', '--verbose=2', app)


def build_dmg(out: Path, identity: str):
    import tempfile
    dmg = out.with_suffix('.dmg')
    with tempfile.TemporaryDirectory(prefix='fabric-dmg-') as staging:
        stage = Path(staging)
        shutil.copytree(out / 'mcp2mcp.app', stage / 'mcp2mcp.app', symlinks=True)
        (stage / 'Applications').symlink_to('/Applications')
        if (ROOT / 'START-HERE.md').is_file():
            shutil.copy2(ROOT / 'START-HERE.md', stage / 'START-HERE.md')
        size = sum(f.stat().st_size for f in (stage / 'mcp2mcp.app').rglob('*') if f.is_file())
        image_mb = max(256, size // (1024 * 1024) + 96)
        run('hdiutil', 'create', '-volname', 'mcp2mcp', '-srcfolder', stage, '-size', f'{image_mb}m',
            '-fs', 'HFS+', '-ov', '-format', 'UDZO', dmg)
    if identity != '-':
        run('codesign', '--force', '--sign', identity, '--timestamp', dmg)
    print(f'Disk image: {dmg}')


def build_deb(out_root: Path, target: Path, env: dict):
    """Tauri's deb bundler packages fabric-desktop; tauri.conf.json bundle.linux.deb.files
    pulls the staged daemon and user unit from dist/deb (paths relative to src-tauri)."""
    stage = ROOT / 'dist' / 'deb'
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)
    shutil.copy2(target / 'release' / 'fabric', stage / 'fabric')
    (stage / 'agent-fabric.service').write_text(render_unit(systemd_quote('/usr/bin/fabric')))
    bundle_dir = target / 'release' / 'bundle' / 'deb'
    if bundle_dir.exists():
        shutil.rmtree(bundle_dir)
    run(*tauri_cli(), 'build', '--ci', '--bundles', 'deb', '--', '--locked', cwd=TAURI, env=env)
    debs = sorted(bundle_dir.glob('*.deb'))
    if len(debs) != 1:
        raise SystemExit(f'expected one .deb in {bundle_dir}, found {debs}')
    out_root.mkdir(parents=True, exist_ok=True)
    final = out_root / debs[0].name
    shutil.copy2(debs[0], final)
    listing = subprocess.run(['dpkg-deb', '--contents', str(final)], check=True, capture_output=True,
                             text=True).stdout
    for required in ('./usr/bin/fabric\n', './usr/bin/fabric-desktop\n', 'systemd/user/agent-fabric.service\n'):
        if required not in listing.replace(' -> ', '\n') + '\n' and not any(
                line.endswith(required.strip()) for line in listing.splitlines()):
            raise SystemExit(f'{final} is missing {required.strip()}:\n{listing}')
    print(f'Debian package: {final}')


if __name__ == '__main__':
    sys.exit(main())

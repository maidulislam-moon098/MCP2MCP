#!/usr/bin/env python3
"""Reproducible file allowlist. Never include build caches or private device state."""
from pathlib import Path
import shutil,zipfile,hashlib
root=Path(__file__).resolve().parents[1]
out=root/'dist/mcp2mcp-linux-source'
if out.exists():shutil.rmtree(out)
out.mkdir(parents=True)
files=['Cargo.toml','Cargo.lock','LICENSE','desktop/src-tauri/Cargo.toml','desktop/src-tauri/Cargo.lock','desktop/src-tauri/build.rs','desktop/src-tauri/tauri.conf.json','scripts/install-linux.sh']
for folder in ['src','packaging/linux','desktop/src-tauri/src','desktop/src-tauri/capabilities','desktop/src-tauri/icons','desktop/ui']:
 files += [str(p.relative_to(root)) for p in (root/folder).rglob('*') if p.is_file() and p.name!='.DS_Store']
for rel in sorted(set(files)):
 src=root/rel;dst=out/rel;dst.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(src,dst)
shutil.copy2(root/'scripts/build-and-install-linux.sh',out/'build-and-install.sh')
archive=out.with_suffix('.zip')
with zipfile.ZipFile(archive,'w',zipfile.ZIP_DEFLATED) as z:
 for p in sorted(out.rglob('*')):
  if p.is_file():z.write(p,p.relative_to(out.parent))
assert (out/'src/collaboration.rs').is_file() and (out/'desktop/ui/vendor/xterm.js').is_file()
archive.with_suffix('.zip.sha256').write_text(hashlib.sha256(archive.read_bytes()).hexdigest()+'  '+archive.name+'\n')
print(f'{archive} · {archive.stat().st_size:,} bytes · {len(files)+1} files')

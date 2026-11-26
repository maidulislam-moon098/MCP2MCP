#!/bin/sh
# Run from an extracted Linux source package; builds locally and installs per user.
set -eu
case "$(uname -s)" in Linux) ;; *) echo 'This package is for Linux.' >&2; exit 1;; esac
package_root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ ! -f "$package_root/Cargo.toml" ]; then
    package_root=$(CDPATH= cd -- "$package_root/.." && pwd)
fi
if [ -d "$HOME/.cargo/bin" ]; then PATH="$HOME/.cargo/bin:$PATH"; export PATH; fi
for tool in cargo git cc pkg-config; do
    command -v "$tool" >/dev/null 2>&1 || { echo "Missing $tool. Install Rust (rustup.rs), git, a C compiler and pkg-config." >&2; exit 1; }
done
if [ "${1:-}" != "--cli-only" ]; then
pkg-config --exists gtk+-3.0 webkit2gtk-4.1 || {
    echo 'GTK 3 and WebKitGTK 4.1 development packages are required (Ubuntu: libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev).' >&2
    exit 1
}
fi
CARGO_TARGET_DIR="$package_root/target"
export CARGO_TARGET_DIR
cargo build --release --locked --manifest-path "$package_root/Cargo.toml"
if [ "${1:-}" = "--cli-only" ]; then
    mkdir -p "$HOME/.local/bin"
    install -m 755 "$CARGO_TARGET_DIR/release/fabric" "$HOME/.local/bin/fabric.new"
    mv -f "$HOME/.local/bin/fabric.new" "$HOME/.local/bin/fabric"
    echo 'Installed. Run ~/.local/bin/fabric setup'
    exit 0
fi
cargo build --release --locked --manifest-path "$package_root/desktop/src-tauri/Cargo.toml" --features custom-protocol
release_dir="$package_root/dist/linux"
mkdir -p "$release_dir"
install -m 755 "$CARGO_TARGET_DIR/release/fabric" "$release_dir/fabric"
install -m 755 "$CARGO_TARGET_DIR/release/fabric-desktop" "$release_dir/fabric-desktop"
install -m 755 "$package_root/scripts/install-linux.sh" "$release_dir/install.sh"
if [ -f "$package_root/packaging/linux/agent-fabric.service.in" ]; then
    install -m 644 "$package_root/packaging/linux/agent-fabric.service.in" "$release_dir/agent-fabric.service.in"
fi
if [ -f "$package_root/desktop/src-tauri/icons/icon.svg" ]; then
    install -m 644 "$package_root/desktop/src-tauri/icons/icon.svg" "$release_dir/agent-fabric.svg"
fi
sh "$release_dir/install.sh"

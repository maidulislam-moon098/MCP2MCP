#!/bin/sh
# User-local installation from an extracted Linux release. No sudo or Rust needed.
#
#   sh install.sh                   install binaries, menu entry, icon and service unit
#   sh install.sh --enable-service  additionally enable and start the systemd --user service
#
# Layout (XDG defaults):
#   ~/.local/share/agent-fabric/{fabric,fabric-desktop,agent-fabric.service}
#   ~/.local/bin/{fabric,fabric-desktop}            -> symlinks to the above
#   ~/.local/share/applications/agent-fabric.desktop
#   ~/.local/share/icons/hicolor/scalable/apps/agent-fabric.svg
# The systemd unit is only copied to ~/.config/systemd/user with --enable-service.
set -eu
source_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case "$(uname -s)" in Linux) ;; *) echo 'Use mcp2mcp.app on macOS.' >&2; exit 1;; esac
enable_service=0
for arg in "$@"; do
    case "$arg" in
        --enable-service) enable_service=1 ;;
        -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
        *) echo "Unknown option: $arg" >&2; exit 2 ;;
    esac
done
[ -x "$source_dir/fabric" ] && [ -x "$source_dir/fabric-desktop" ] || { echo 'Extract the complete Linux release first.' >&2; exit 1; }
install_root=${XDG_DATA_HOME:-"$HOME/.local/share"}
# ~/.local/share -> ~/.local/bin unless XDG_BIN_HOME says otherwise.
bin_dir=${XDG_BIN_HOME:-"$(dirname -- "$install_root")/bin"}
app_dir="$install_root/agent-fabric"
mkdir -p "$app_dir" "$install_root/applications" "$bin_dir"
# Stage replacements so an already running daemon keeps its executable intact.
for program in fabric fabric-desktop; do
    install -m 755 "$source_dir/$program" "$app_dir/$program.new"
    mv -f "$app_dir/$program.new" "$app_dir/$program"
    ln -sfn "$app_dir/$program" "$bin_dir/$program"
done
icon_line=
if [ -f "$source_dir/agent-fabric.svg" ]; then
    icon_dir="$install_root/icons/hicolor/scalable/apps"
    mkdir -p "$icon_dir"
    install -m 644 "$source_dir/agent-fabric.svg" "$icon_dir/agent-fabric.svg"
    icon_line='Icon=agent-fabric'
fi
# Desktop Exec field escaping is different from shell quoting.
escaped_app=$(printf '%s' "$app_dir/fabric-desktop" | sed 's/\\/\\\\/g; s/"/\\"/g; s/`/\\`/g; s/\$/\\$/g; s/%/%%/g')
cat > "$install_root/applications/agent-fabric.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=mcp2mcp
Comment=Connect your coding agents across computers
Exec="$escaped_app"
$icon_line
Terminal=false
Categories=Development;
StartupNotify=true
DESKTOP
# systemd unit: quote for ExecStart (backslash, double quote, % specifiers, $ variables).
if [ -f "$source_dir/agent-fabric.service.in" ]; then
    quoted=$(printf '%s' "$app_dir/fabric" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g; s/\$/$$/g')
    FABRIC_EXEC="\"$quoted\"" awk '{ i = index($0, "@FABRIC@"); if (i) $0 = substr($0, 1, i - 1) ENVIRON["FABRIC_EXEC"] substr($0, i + 8); print }' \
        "$source_dir/agent-fabric.service.in" > "$app_dir/agent-fabric.service.new"
    mv -f "$app_dir/agent-fabric.service.new" "$app_dir/agent-fabric.service"
elif [ -f "$source_dir/agent-fabric.service" ]; then
    install -m 644 "$source_dir/agent-fabric.service" "$app_dir/agent-fabric.service.new"
    mv -f "$app_dir/agent-fabric.service.new" "$app_dir/agent-fabric.service"
fi
if [ -f "$app_dir/agent-fabric.service" ]; then
    unit_dir="${XDG_CONFIG_HOME:-"$HOME/.config"}/systemd/user"
    if [ "$enable_service" = 1 ]; then
        mkdir -p "$unit_dir"
        install -m 644 "$app_dir/agent-fabric.service" "$unit_dir/agent-fabric.service"
        systemctl --user daemon-reload
        systemctl --user enable --now agent-fabric.service
        echo 'Background service enabled: systemctl --user status agent-fabric.service'
    else
        printf '\nOptional background service:\n  install -D -m 644 %s %s/agent-fabric.service\n  systemctl --user enable --now agent-fabric.service\n' "$app_dir/agent-fabric.service" "$unit_dir"
    fi
fi
case ":$PATH:" in *":$bin_dir:"*) ;; *) printf '\nAdd %s to PATH to run fabric from a terminal.\n' "$bin_dir" ;; esac
printf '\nInstalled. Open mcp2mcp from your applications menu, or run fabric setup.\n'

# mcp2mcp

> **Early preview — v0.6.0.** mcp2mcp is under active development. New
> versions will add features and may change how things work; see
> [Releases](../../releases) for what's new in each one.

Connect the coding agents on your different computers so they can work together.
mcp2mcp links your agents across multiple computers over
encrypted, mutually verified A2A connection on your local network or Tailscale. Agents of 
both pc can work together, collaborate and command each other to perform task on their working 
pc whenever needed. 

**Works with:** Codex · Claude Code · OpenCode · Cursor · Gemini CLI · Aider ·
Goose · Windsurf · GitHub Copilot

- **Pair in seconds** — computers find each other automatically; confirm a
  3-word phrase on both screens.
- **You stay in control** — choose which projects each computer may use, and
  approve requests as they come in.
- **Safe changes** — remote tasks run in a separate Git worktree, so your
  working copy is never touched.
- **Runs quietly** — closing the window keeps it running in the menu bar or
  system tray.

## Install

**macOS (Apple Silicon):** download the `.dmg` from
[Releases](../../releases), open it and drag **mcp2mcp** into
Applications. The first time, right-click the app and choose **Open**.

**Linux:** download the Linux source zip from [Releases](../../releases),
unzip it and run:

```sh
sh build-and-install.sh
```

This needs Rust and the GTK/WebKit development packages (on Ubuntu:
`libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev`).

## Build from source

```sh
python3 scripts/build.py --release --dmg   # macOS app + disk image
python3 scripts/build.py --release --deb   # Linux archive + .deb (on Linux)
```

## License

MIT — see [LICENSE](LICENSE).

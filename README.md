# macbridge

One Windows app for a remote Mac (reached over Tailscale):

- **Viewer**: VNC client with correct DPI scaling (Fit / 1:1), auto-reconnect, Apple Screen Sharing login (user + password).
- **MCP server** for agents (Claude Code etc.): `screenshot`, `click`, `double_click`, `drag`, `scroll`, `type_text`, `key` over VNC, and `ssh_exec` for plain terminal access without images.
- **Agent mode**: start a long-running Claude Code on the Mac (detached in `screen`, survives disconnects) and watch its log.

The agent sees exactly the screen you see, so you can watch it work.

## Build

Needs Rust and the MSVC C++ build tools.

```powershell
cargo build --release   # target\release\macbridge.exe
```

## Use

```powershell
macbridge setup --host 100.x.y.z --user <mac user>   # once; password goes to Windows Credential Manager
macbridge                                            # GUI; reconnects automatically afterwards
```

(Or just start `macbridge` and fill in the form on first run.)

Give an agent access (the GUI has a "Copy command" button; the token is stable across restarts):

```powershell
claude mcp add --transport http macbridge http://127.0.0.1:7433/mcp --header "Authorization: Bearer <token>"
```

The MCP endpoint listens on `127.0.0.1` only and needs the bearer token.

Other commands: `macbridge serve` (MCP without GUI), `macbridge exec "<cmd>"`, `macbridge probe --out shot.png`.

## Mac prerequisites

- System Settings > General > Sharing: **Screen Sharing** and **Remote Login** on.
- For agent mode: Claude Code installed and signed in on the Mac (`curl -fsSL https://claude.ai/install.sh | bash`, then `claude` once). `screen` is preinstalled on macOS.
- For iOS simulator work: full Xcode selected (`xcode-select -s /Applications/Xcode.app`).

## Notes

- Screenshots are max 1280 px wide; click coordinates refer to the latest screenshot.
- Ctrl on Windows is Cmd on the Mac, Alt is Option. Pasting types the Windows clipboard text; the clipboards are not synced.
- SSH accepts any host key (Tailscale-only setup).
- "Skip permission prompts" in agent mode runs `claude -p --dangerously-skip-permissions`; use it on a dedicated Mac.

Design and plan: `docs/superpowers/`.

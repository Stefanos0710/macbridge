# Changelog

## 1.1.0

- **Sunshine / Moonlight** video in the macbridge window, next to VNC. **Auto** prefers an already paired Sunshine host and falls back to VNC; a changed host certificate stops the connection.
- Streaming settings for resolution, frame rate, bitrate, codec, hardware decoding, fallback and reconnect, with live diagnostics.
- New MCP tools: `use_password`, and `schedule_add` / `schedule_list` / `schedule_remove` to run commands on the Mac later.
- `macbridge.exe` now carries the macbridge icon, so Explorer and pinned taskbar shortcuts no longer show the generic one.

### Install

Download `macbridge.exe` (or the zip) below and start it. The file is not code-signed, so Windows SmartScreen may warn you: choose **More info** > **Run anyway** if you trust this repository. Compare the download with `SHA256SUMS.txt` to check it arrived intact.

The download works over VNC on its own. Sunshine / Moonlight additionally needs a helper you [build from source](docs/streaming-upgrade.md#windows-client-build). That path has been tested against a local mock, not yet against a real Sunshine Mac.

## 1.0.0

First public release.

- Remote Mac desktop over VNC / Apple Screen Sharing (user and password login), with fit, 1:1 and full-screen views and automatic reconnect.
- Full colour, fast 16-bit and Ultra stream modes with live update and bandwidth figures.
- Saved connection profiles; passwords and the MCP token live in Windows Credential Manager.
- MCP server on localhost: screenshot, mouse, keyboard and SSH tools for Claude Code and other clients.
- Long-running Claude Code sessions on the Mac that survive disconnects.
- Save the file selected in Finder to Windows, and manage the Mac's power settings.

### Install

Download `macbridge.exe` (or the zip) below and start it. The file is not code-signed, so Windows SmartScreen may warn you: choose **More info** > **Run anyway** if you trust this repository. Compare the download with `SHA256SUMS.txt` to check it arrived intact.

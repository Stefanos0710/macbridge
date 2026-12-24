<div align="center">
  <img src="assets/logo.png" width="112" alt="macbridge logo" />
  <h1>macbridge</h1>
  <p><strong>Your Mac desktop, one Windows app.</strong><br />Screen sharing, SSH and coding-agent tools in one place.</p>
  <a href="https://github.com/Stefanos0710/macbridge/actions/workflows/windows.yml"><img src="https://github.com/Stefanos0710/macbridge/actions/workflows/windows.yml/badge.svg" alt="Windows build and tests" /></a>
  <a href="https://github.com/Stefanos0710/macbridge/releases/latest"><img src="https://img.shields.io/github/v/release/Stefanos0710/macbridge" alt="Latest release" /></a>
  <img src="https://img.shields.io/badge/platform-Windows-1473e6" alt="Windows" />
  <img src="https://img.shields.io/badge/built%20with-Rust-dea584" alt="Rust" />
  <p><a href="https://github.com/Stefanos0710/macbridge/releases/latest"><strong>Download for Windows</strong></a></p>
</div>

## What you can do

macbridge connects Windows to a Mac over your private network. View and control the Mac desktop, run terminal commands over SSH, and let a [Model Context Protocol](https://modelcontextprotocol.io/) client work on the same screen while you watch.

| Feature | What it does |
| --- | --- |
| Remote desktop | Use Sunshine / Moonlight or VNC in the same window, with automatic fallback, reconnect, fit-to-window and pixel-perfect 1:1 viewing. |
| Streaming | Request H.264 or HEVC with optional D3D11VA decoding, or select VNC full color, Fast or Ultra. |
| File downloads | Select a file in Finder and save it to Windows through a save dialog. |
| Agent control | Let Claude Code or another MCP client take screenshots, click, type, scroll and run SSH commands. |
| Detached sessions | Start a Claude Code task on the Mac through SSH. It keeps running in `screen` when the viewer disconnects. |
| Saved connections | Save named Mac profiles with their address, port and username. Keep passwords and the MCP token in Windows Credential Manager. |
| Power controls | Manage system sleep, display sleep and Low Power Mode over SSH. |

## Getting started

### 1. Prepare the Mac

In **System Settings → General → Sharing**, enable **Screen Sharing** for VNC and **Remote Login** for SSH features. Ensure the Windows PC can reach the Mac over a private network such as Tailscale. For Sunshine, follow the [Intel Mac and Windows helper setup](docs/streaming-upgrade.md#sunshine-on-an-intel-mac).

For detached agent sessions, install Claude Code on the Mac and run `claude` once to sign in.

#### Connect with Tailscale

1. Install [Tailscale](https://tailscale.com/download) on Windows and macOS, sign in, and connect both devices to the same tailnet.
2. Find the Mac's Tailscale IP address or MagicDNS name in Tailscale. Enter it as the Mac address in macbridge, with port `5900` and your Mac account username and password.
3. Keep the Mac awake and connected. Screen Sharing provides the desktop, and Remote Login provides SSH for terminal and power controls.

To inspect the route from Windows, run `tailscale ping <mac-address>` and `tailscale status`. Tailscale reports whether the connection is direct or relayed. A direct connection can reduce latency when available. See [Tailscale connection types](https://tailscale.com/docs/reference/connection-types) and its [connectivity troubleshooting guide](https://tailscale.com/docs/reference/troubleshooting/connectivity/connect-device-failure).

### 2. Install on Windows

**Download:** get `macbridge.exe` from the [latest release](https://github.com/Stefanos0710/macbridge/releases/latest) and start it. No installer is needed. The file is not code-signed, so SmartScreen may ask you to confirm (**More info** > **Run anyway**).

**Or build from source.** Build prerequisites are [Rust](https://www.rust-lang.org/tools/install) and the MSVC C++ build tools.

```powershell
git clone https://github.com/Stefanos0710/macbridge.git
cd macbridge
.\scripts\install.ps1
```

The installer builds the release executable, copies it to `~\macbridge\macbridge.exe` and creates a branded **macbridge** desktop shortcut. Start macbridge and enter the Mac's address and username. Add the Mac password for SSH and authenticated VNC. Select **Save & connect** to create a named connection profile. The next launch uses the last connected profile and the saved streaming preferences.

To rebuild and update an existing installation, run the installer again after pulling changes.

### Manage connections

Open **Connections** in the toolbar to select an existing profile or add a new one. Use **Save profile** to keep its name, IP address or hostname, port and username without starting a connection. Passwords are optional when saving a profile. Leave the password field empty when connecting with a previously saved password. Existing installations automatically include their last saved connection in the profile list.

### Adjust the stream

Choose **Connections** or **Settings** to select a backend. **Auto (Recommended)** tries an already paired Sunshine host first and falls back to VNC when enabled. **Sunshine / Moonlight** starts first-time pairing in the viewer. **VNC** uses the saved Screen Sharing port. The optional [native Moonlight helper](docs/streaming-upgrade.md#windows-client-build) is built separately. The regular installer and release remain usable with VNC alone.

Start with **1080p**, **60 fps**, **20 Mb/s**, **H.264** and **Prefer hardware decoding**. Change the requested resolution, frame rate, bitrate, codec and reconnect policy in **Settings**, then select **Apply & reconnect**. Hover over the active backend to see measurements and the fallback reason. The optional bitrate policy reconnects at a lower rate after eight consecutive poor-quality reports.

Select **Full screen** in the viewer toolbar or press **F11** to fill the display. Press **F11** again or move the pointer to the top edge and choose **Exit full screen**.

VNC defaults to **Full color**, using 24-bit color and preferring ZRLE compression. Choose **Fast stream** in the viewer toolbar to request 16-bit color and prefer Zlib compression. Switching modes reconnects the screen-sharing session. The toolbar shows received updates per second and bandwidth. Hover over the statistics to see the last encoding and average receive/decode time.

**Ultra** requests uncompressed 16-bit updates and displays smaller strips as they arrive. It is intended for fast links and can require substantially more bandwidth. The server chooses from the supported encodings, so results depend on the Mac and network. Choose **Settings** in the viewer toolbar to adjust scroll sensitivity and direction for the current session.

Updates per second measure incoming screen updates and can drop to zero when the screen is idle. The receive/decode time does not include all delay between an action on the Mac and the image appearing on Windows. The frame rate and latency depend on the Mac's screen-sharing server, screen content and network connection.

### Save files from the Mac

1. In the remote Mac desktop, open Finder and select one file.
2. Select **Save selected file** in the macbridge toolbar. In full screen, move the pointer to the top edge to reveal the button.
3. Choose a folder and filename in the Windows save dialog. The transfer's progress and result appear in the **Agent & MCP** panel.

Remote Login must be enabled for the connected Mac account. macOS may ask you to allow Finder automation the first time. Select a new filename in an existing folder on a filesystem that supports hard links. The app publishes the file after the Mac reports success.

To enter paths directly, open **Agent & MCP** and expand **Enter paths manually** under **Save a Mac file**. Use an absolute Mac path and an absolute Windows destination path.

### Manage Mac power

Open **Power settings** to disable or restore system sleep, wake the display, or refresh the Mac's power settings. **Power save** first attempts to keep the system awake, enables Low Power Mode when available, and sleeps the display. Changes to system settings require an administrator account on the Mac. Verify lid-closed access on your particular Mac; waking the display requires the Mac to remain reachable over SSH.

### 3. Connect Claude Code

Open the **Agent & MCP** panel and select **Copy Claude Code command**. Run the copied command in your Windows terminal to register macbridge with the local Claude Code client:

```powershell
claude mcp add --transport http macbridge http://127.0.0.1:7433/mcp --header "Authorization: Bearer <token>"
```

The GUI and MCP server share the same remote desktop session. The endpoint is bound to `127.0.0.1`, requires its bearer token and stays available while macbridge runs.

## MCP tools

| Tool | Purpose |
| --- | --- |
| `screenshot` | Capture the latest Mac screen. |
| `click`, `double_click`, `drag` | Interact with the desktop using screenshot coordinates. |
| `scroll`, `type_text`, `key` | Send scrolling, text and keyboard input. |
| `use_password` | Send the saved Mac password to a focused, masked password field without submitting it. |
| `ssh_exec` | Run terminal commands on the Mac and retrieve their output. |

Screenshot width defaults to a maximum of 1280 pixels. Click coordinates refer to the latest screenshot, and the viewer handles Windows DPI scaling.

The password tool takes no arguments. Use it only with a trusted MCP client after confirming the focused field is masked. A visible text field can expose the password in a later screenshot.

## Command line

The application also supports headless workflows and connection diagnostics.

```powershell
macbridge setup --host 100.x.y.z --user <mac-user>
macbridge probe --out shot.png
macbridge exec "uname -a"
macbridge serve
macbridge agent status
```

The release executable uses the Windows GUI subsystem. To wait for a CLI operation or see its output, use `Start-Process -Wait` or pipe the command to `Out-Host`.

Headless commands use the saved backend settings and require prior GUI pairing for Moonlight. A probe with `--password-env` explicitly uses VNC. Use `macbridge serve --print-command` only when you need the registration command containing the bearer token.

## Keyboard and session behavior

- Windows Ctrl maps to Mac Cmd and Alt maps to Option. Pasting types the Windows clipboard text into the remote desktop.
- Detached sessions use the macOS `screen` utility, with their logs stored under `~/.macbridge` on the Mac.
- SSH currently accepts any host key. Use a private, trusted network.
- The **Skip permission prompts** option in agent mode runs `claude -p --dangerously-skip-permissions`. Enable it only when appropriate for a dedicated Mac.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| Waiting for your Mac | Make sure the Mac is awake, connected to the same private network, and has Screen Sharing enabled. Check the saved address and port in **Connections**. |
| Login failed | Check the Mac account username and password in **Connections** and confirm the account can use Screen Sharing. |
| Screen feels delayed | Try **Fast stream**, check the displayed receive statistics, and compare the result with **Full color**. |
| Moonlight unavailable | Inspect the VNC fallback reason or select **Sunshine / Moonlight** for the connection error. Check helper dependencies, pairing and the [Sunshine troubleshooting guide](docs/streaming-upgrade.md#troubleshooting). |
| Cannot save the selected file | Select exactly one file in Finder, check Remote Login and allow Finder automation on the Mac if prompted. Choose a new destination filename on Windows. |
| SSH or power controls unavailable | Enable Remote Login for the Mac account. Power settings that change system configuration require administrator privileges. |

The status indicator displays connection errors. Hover over the stream statistics to inspect the last encoding and receive/decode time.

## Development

```powershell
cargo test --locked
cargo build --release --locked
```

The release executable is available at `target\release\macbridge.exe`. The Rust session actor shares the egui viewer and MCP desktop controls across VNC and the optional native Moonlight backend. SSH runs independently. See the [architecture, verification and MacBook checklist](docs/streaming-upgrade.md).

Design and implementation notes are in [`docs/superpowers/`](docs/superpowers/).

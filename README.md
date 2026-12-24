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
| Remote desktop | Connect over VNC or Apple Screen Sharing, automatically reconnect, and switch between fit-to-window and pixel-perfect 1:1 viewing. |
| Stream modes | Choose full color, compressed 16-bit updates, or Ultra mode for fast networks. |
| File downloads | Select a file in Finder and save it to Windows through a save dialog. |
| Agent control | Let Claude Code or another MCP client take screenshots, click, type, scroll and run SSH commands. |
| Detached sessions | Start a Claude Code task on the Mac through SSH. It keeps running in `screen` when the viewer disconnects. |
| Saved connections | Save named Mac profiles with their address, port and username. Keep passwords and the MCP token in Windows Credential Manager. |
| Power controls | Manage system sleep, display sleep and Low Power Mode over SSH. |

## Getting started

### 1. Prepare the Mac

In **System Settings → General → Sharing**, enable **Screen Sharing** and **Remote Login** for the account you want to use. Ensure the Windows PC can reach the Mac over a private network such as Tailscale.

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

The installer builds the release executable, copies it to `~\macbridge\macbridge.exe` and creates a branded **macbridge** desktop shortcut. Start macbridge and enter the Mac's address, username and password when prompted. Select **Save & connect** to create a named connection profile and connect to the Mac. The next launch will reconnect using your saved login.

To rebuild and update an existing installation, run the installer again after pulling changes.

### Manage connections

Open **Connections** in the toolbar to select an existing profile or add a new one. Use **Save profile** to keep its name, IP address or hostname, port and username without starting a connection. Passwords are optional when saving a profile. Leave the password field empty when connecting with a previously saved password. Existing installations automatically include their last saved connection in the profile list.

### Adjust the stream

Select **Full screen** in the viewer toolbar or press **F11** to fill the display. Press **F11** again or move the pointer to the top edge and choose **Exit full screen**.

The viewer starts in **Full color**, using 24-bit color and preferring ZRLE compression. Choose **Fast stream** in the viewer toolbar to request 16-bit color and prefer Zlib compression. Switching modes reconnects the screen-sharing session. The toolbar shows received updates per second and bandwidth. Hover over the statistics to see the last encoding and average receive/decode time.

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
| `use_password` | Type the connected Mac profile's saved login password into the focused password field. Takes no arguments. |
| `ssh_exec` | Run terminal commands on the Mac and retrieve their output. |
| `schedule_add`, `schedule_list`, `schedule_remove` | Run a command on the Mac later: weekly on chosen weekdays, or once on a date. Stored on the Mac as a launchd agent. |

Screenshot width defaults to a maximum of 1280 pixels. Click coordinates refer to the latest screenshot, and the viewer handles Windows DPI scaling.

When a macOS login or administrator dialog asks for your Mac password, the agent can focus the masked password field, call `use_password` with `{}`, then submit the dialog if needed. MacBridge uses the existing profile password from Windows Credential Manager. The MCP request and response contain no password, and the tool does not press Return. Use this tool with trusted MCP clients and masked password fields only: screen sharing cannot verify which app or field receives the keystrokes, and visible text could appear in a later screenshot.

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
| Cannot save the selected file | Select exactly one file in Finder, check Remote Login and allow Finder automation on the Mac if prompted. Choose a new destination filename on Windows. |
| SSH or power controls unavailable | Enable Remote Login for the Mac account. Power settings that change system configuration require administrator privileges. |

The status indicator displays connection errors. Hover over the stream statistics to inspect the last encoding and receive/decode time.

## Development

```powershell
cargo test --locked
cargo build --release --locked
```

The release executable is available at `target\release\macbridge.exe`. The Rust application uses egui for the interface, an RFB client for the shared screen, SSH for terminal access, and an HTTP MCP endpoint for agent tools.

Design and implementation notes are in [`docs/superpowers/`](docs/superpowers/).

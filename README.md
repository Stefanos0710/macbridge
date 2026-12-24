<div align="center">
  <img src="assets/logo.png" width="112" alt="macbridge logo" />
  <h1>macbridge</h1>
  <p><strong>Your Mac desktop, one Windows app.</strong><br />Screen streaming, SSH and coding-agent tools in one window.</p>
  <p>
    <a href="https://github.com/Stefanos0710/macbridge/actions/workflows/windows.yml"><img src="https://github.com/Stefanos0710/macbridge/actions/workflows/windows.yml/badge.svg" alt="Windows build and tests" /></a>
    <a href="https://github.com/Stefanos0710/macbridge/releases/latest"><img src="https://img.shields.io/github/v/release/Stefanos0710/macbridge" alt="Latest release" /></a>
    <img src="https://img.shields.io/badge/platform-Windows-1473e6" alt="Windows" />
    <img src="https://img.shields.io/badge/built%20with-Rust-dea584" alt="Rust" />
  </p>
  <p><a href="https://github.com/Stefanos0710/macbridge/releases/latest"><strong>⬇ Download for Windows</strong></a></p>
  <p>
    <a href="#-quick-start">Quick start</a> ·
    <a href="#-streaming">Streaming</a> ·
    <a href="#-agent-tools">Agent tools</a> ·
    <a href="#-troubleshooting">Troubleshooting</a>
  </p>
</div>

```mermaid
flowchart LR
    subgraph win["🪟 Windows"]
        app["macbridge"]
        agent["Claude Code<br/>or any MCP client"]
    end
    subgraph mac["🍎 Mac"]
        video["Sunshine or<br/>Screen Sharing"]
        ssh["Remote Login"]
    end
    agent -- "MCP on localhost" --> app
    app -- "video and input" --> video
    app -- "SSH" --> ssh
```

## ✨ Highlights

<table>
<tr>
<td width="50%" valign="top">

### 🖥️ Remote desktop
Sunshine / Moonlight or VNC in the same window. **Auto** picks one for you and reconnects on its own.

</td>
<td width="50%" valign="top">

### 🤖 Agent control
Claude Code can see the screen, click, type and run commands, while you watch.

</td>
</tr>
<tr>
<td valign="top">

### 📁 Files
Select a file in Finder and save it to Windows through a normal save dialog.

</td>
<td valign="top">

### ⏰ Scheduled jobs
Run commands on the Mac later, weekly or once. macOS runs them even when macbridge is closed.

</td>
</tr>
<tr>
<td valign="top">

### 🔋 Power
Control system sleep, display sleep and Low Power Mode over SSH.

</td>
<td valign="top">

### 🔐 Credentials
Named connection profiles. Passwords and the MCP token stay in Windows Credential Manager.

</td>
</tr>
</table>

## 🚀 Quick start

**1. Prepare the Mac.** In **System Settings → General → Sharing**, turn on **Screen Sharing** and **Remote Login**. Both computers need to reach each other over a private network such as [Tailscale](https://tailscale.com/download).

**2. Install on Windows.** Download `macbridge.exe` from the [latest release](https://github.com/Stefanos0710/macbridge/releases/latest) and start it. No installer needed.

> [!NOTE]
> The file is not code-signed, so SmartScreen may ask you to confirm: **More info** → **Run anyway**.

**3. Connect.** Enter the Mac's address, username and password, then select **Save & connect**. The next start reconnects to the same profile.

<details>
<summary><b>Build from source</b></summary>

You need [Rust](https://www.rust-lang.org/tools/install) and the MSVC C++ build tools.

```powershell
git clone https://github.com/Stefanos0710/macbridge.git
cd macbridge
.\scripts\install.ps1
```

The script builds the release executable, copies it to `~\macbridge\macbridge.exe` and creates a desktop shortcut. Run it again after pulling changes.

</details>

<details>
<summary><b>Connecting with Tailscale</b></summary>

1. Install Tailscale on Windows and macOS and sign both in to the same tailnet.
2. Enter the Mac's Tailscale IP address or MagicDNS name in macbridge, with port `5900` for VNC.
3. Keep the Mac awake and connected.

`tailscale ping <mac-address>` shows whether the route is direct or relayed; a direct one is usually faster. See [connection types](https://tailscale.com/docs/reference/connection-types) and [connectivity troubleshooting](https://tailscale.com/docs/reference/troubleshooting/connectivity/connect-device-failure).

</details>

<details>
<summary><b>Connection profiles</b></summary>

Open **Connections** to pick a profile or add one. **Save profile** stores name, address, port and username without connecting. Passwords are optional when saving; leave the field empty to use a previously saved one.

</details>

## 🎬 Streaming

Choose the backend under **Connections** or **Settings**.

| Backend | What it does | Needs on the Mac | Needs on Windows |
| --- | --- | --- | --- |
| **Auto** (recommended) | Uses an already paired Sunshine host, otherwise VNC | Screen Sharing, optionally Sunshine | Nothing extra |
| **Sunshine / Moonlight** | H.264 or HEVC video with optional hardware decoding | [Sunshine](docs/streaming-upgrade.md#sunshine-on-an-intel-mac) | [Moonlight helper](docs/streaming-upgrade.md#windows-client-build) |
| **VNC** | Full color, Fast (16-bit) or Ultra (uncompressed) | Screen Sharing | Nothing extra |

> [!IMPORTANT]
> The Moonlight helper is **not** part of the release download; you build it from source. Without it, macbridge uses VNC. The Sunshine path has been tested against a local mock, not yet against a real Sunshine Mac.

First-time pairing: choose **Sunshine / Moonlight**, connect, and enter the PIN shown in macbridge on Sunshine's **PIN** page. If the host's certificate changes later, the connection stops instead of falling back.

Press **F11** for full screen.

<details>
<summary><b>Stream settings in detail</b></summary>

**Sunshine / Moonlight:** good starting values are 1080p, 60 fps, 20 Mb/s, H.264 and **Prefer hardware decoding**. Change them under **Settings**, then select **Apply & reconnect**. Hover over the active backend to see measurements and, if it fell back, why. The optional bitrate policy reconnects at a lower rate after eight poor-quality reports in a row.

**VNC:** **Full color** uses 24-bit color with ZRLE. **Fast stream** requests 16-bit color with Zlib. **Ultra** requests uncompressed 16-bit updates for fast links and needs much more bandwidth. Switching reconnects. The toolbar shows updates per second (zero on an idle screen) and bandwidth. These numbers do not include the full delay between an action and the picture changing.

Scroll sensitivity and direction are under **Settings** for the current session.

</details>

<details>
<summary><b>Saving files from the Mac</b></summary>

1. In the remote desktop, select one file in Finder.
2. Select **Save selected file** in the toolbar (in full screen, move the pointer to the top edge).
3. Choose a folder and name. Progress appears in the **Agent & MCP** panel.

Needs Remote Login. macOS may ask once to allow Finder automation. Use a new filename in an existing folder on a filesystem that supports hard links. To type paths instead, open **Agent & MCP** → **Save a Mac file** → **Enter paths manually**.

</details>

<details>
<summary><b>Power settings</b></summary>

**Power settings** can disable or restore system sleep and wake the display. **Power save** keeps the system awake, enables Low Power Mode when available and sleeps the display. Changing system settings needs an administrator account on the Mac. Check lid-closed access on your own Mac before relying on it.

</details>

## 🤖 Agent tools

Open **Agent & MCP** → **Copy Claude Code command** and run it in a Windows terminal:

```powershell
claude mcp add --transport http macbridge http://127.0.0.1:7433/mcp --header "Authorization: Bearer <token>"
```

The window and the MCP server share one session. The endpoint listens on `127.0.0.1` only, requires its bearer token and stays available while macbridge runs.

| Tool | Purpose |
| --- | --- |
| `screenshot` | Capture the Mac screen (at most 1280 px wide by default) |
| `click`, `double_click`, `drag` | Point at things, using coordinates from the last screenshot |
| `scroll`, `type_text`, `key` | Scroll and type |
| `use_password` | Type the saved Mac password into a focused password field |
| `ssh_exec` | Run a terminal command and get its output |
| `schedule_add`, `schedule_list`, `schedule_remove` | Run a command later, weekly or once (stored as a launchd agent) |

> [!WARNING]
> `use_password` never returns the password and does not press Return. It cannot check which field has focus, so use it only with a trusted MCP client and a masked field. In a visible field the password would show up in the next screenshot.

For long-running work, macbridge can also start a Claude Code task on the Mac. It runs in `screen` and survives disconnects; logs are in `~/.macbridge` on the Mac. Install Claude Code there and run `claude` once to sign in.

## ⌨️ Command line

```powershell
macbridge setup --host 100.x.y.z --user <mac-user>
macbridge probe --out shot.png
macbridge exec "uname -a"
macbridge serve
macbridge agent status
```

The executable is a Windows GUI program: use `Start-Process -Wait`, or pipe to `Out-Host`, to see CLI output. Headless commands use the saved streaming settings; Moonlight must have been paired in the window first.

## 🧭 Good to know

- Windows **Ctrl** is Mac **Cmd**, **Alt** is **Option**. Pasting types your Windows clipboard on the Mac.
- SSH currently accepts any host key. Use a private, trusted network.
- **Skip permission prompts** in agent mode runs `claude -p --dangerously-skip-permissions`. Only use it on a Mac dedicated to that.

## 🛠️ Troubleshooting

| Symptom | Check |
| --- | --- |
| Waiting for your Mac | Is the Mac awake, on the same network, with Screen Sharing on? Check address and port in **Connections**. |
| Login failed | Check username and password, and that the account may use Screen Sharing. |
| Screen feels delayed | Try **Fast stream** and compare the statistics with **Full color**. |
| Auto uses VNC, not Sunshine | Hover over the statistics for the reason. See [Sunshine troubleshooting](docs/streaming-upgrade.md#troubleshooting). |
| Cannot save a file | Select exactly one file, check Remote Login, allow Finder automation. |
| SSH or power controls unavailable | Turn on Remote Login. Some power settings need an administrator account. |

## 🧑‍💻 Development

```powershell
cargo test --locked
cargo build --release --locked
```

egui draws the window, one session task serves both the viewer and the MCP tools, and SSH runs independently. See [architecture, verification and MacBook checklist](docs/streaming-upgrade.md) and the design notes in [`docs/superpowers/`](docs/superpowers/).

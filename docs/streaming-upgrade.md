# Streaming upgrade

## Implementation plan

- [x] Inspect the existing VNC actor, egui renderer, SSH, MCP, profile storage and tests. Preserve the existing working tree on its original branch.
- [x] Move protocol-specific transport and flow control behind a common desktop session interface. Verify existing RFB behavior.
- [x] Integrate Sunshine pairing, authenticated launch, video and input through the official Moonlight core. Build and verify the native component independently.
- [x] Add persisted backend selection, fallback/reconnection and streaming settings with clear diagnostics.
- [x] Test malformed data, synthetic frames, input translation, session changes, cancellations, fallback and native decoding.
- [x] Document setup, licensing, limitations and the physical hardware test procedure.

## Existing architecture

The GUI and authenticated localhost MCP server share one Tokio session actor. It owns the screen connection, framebuffer and input stream. The RFB decoder already supports Apple ARD authentication, CopyRect, ZRLE, Zlib, RGB565 and raw strips. SSH, file downloads, power controls and detached agents use a separate SSH handle pinned to the selected host. Tailscale provides ordinary private IP connectivity to both transports.

The VNC renderer uploads changed regions to an egui texture. That approach works well for mostly static desktops. Whole-frame video needs bounded delivery and ownership transfer to avoid queuing obsolete frames. Connection negotiation previously blocked the actor from processing configuration changes until its timeout.

## Sunshine on an Intel Mac

1. Check `sw_vers` and `uname -m`. The [Sunshine 2026.1206.211850 instructions](https://docs.lizardbyte.dev/projects/sunshine/v2026.1206.211850/md_docs_2getting__started.html) list an Intel **Sunshine-macOS-x86_64.dmg** for macOS 15 or newer. Check the release assets for a compatible Intel build. Newer upstream development documentation lists Apple Silicon for the DMG. An Intel Mac needs an x86_64-compatible release or a compatible source build.
2. Drag Sunshine into Applications and start it in the logged-in desktop session. Grant screen recording and keyboard/mouse control under **Privacy & Security**. Check **Troubleshooting → Permissions** in Sunshine and quit and reopen the app if prompted. Allow Local Network access if requested. Microphone and system audio permissions depend on the host's audio options. The client discards audio.
3. Open `https://localhost:47990` on the Mac and set the administrative login. Confirm the application list contains **Desktop**. Start with the default encoder and a connected, awake display. Enable Screen Sharing for VNC recovery and Remote Login for SSH tools.
4. Use the same tailnet on both devices. Enter the Mac's Tailscale IP or MagicDNS name in MacBridge. Check `tailscale ping <mac-address>` for a direct path. Restrict Sunshine access to the trusted network. No router port forwarding is required. The [Sunshine port family](https://github.com/LizardByte/Sunshine/blob/master/docs/configuration.md#port) defaults to TCP 47984, 47989 and 48010 plus UDP 47998, 47999 and 48000. The admin interface uses TCP 47990. For a custom family, enter the HTTP port in **Settings** and keep the VNC port independent.

## Windows client build

VNC requires only the normal Rust build. Moonlight adds a local Windows x64 helper. It uses MSVC C++20, CMake 3.24+, Git, OpenSSL 3, Expat and FFmpeg development files for avcodec, avutil and swscale. The following PowerShell commands assume an activated environment whose `Library` directory contains the matching headers, import libraries and runtime DLLs. The tested toolchain used Visual Studio 2022 Build Tools, CMake 4.2, OpenSSL 3.5, Expat 2.7 and FFmpeg libavcodec 60.

```powershell
cargo build --release --locked
$prefix = Join-Path $env:CONDA_PREFIX 'Library'
$env:PATH = "$prefix\bin;$env:PATH"
.\scripts\build-moonlight.ps1 -LibraryPrefix $prefix
$env:MACBRIDGE_MOONLIGHT_HELPER = (Resolve-Path .\target\moonlight\build\Release\macbridge-moonlight.exe).Path
.\target\release\macbridge.exe
```

The script fetches pinned upstream source and submodules into the ignored build directory. It builds the core and OpenSSL-backed curl statically. Keep matching DLLs on the process PATH. Alternatively put the helper next to the viewer executable. The environment variable takes precedence and must be an absolute path to a trusted executable. The helper receives desktop input, including any text sent by MCP. No separate Moonlight window or local network listener is needed.

## Pairing and operation

1. Open **Connections**, choose **Sunshine / Moonlight**, enter the host and Mac username, and select **Save & connect**. A Mac password is optional for Sunshine. Save it for VNC and SSH.
2. On the Mac, open the Sunshine **PIN** page and enter the four digits shown in MacBridge. Complete the request within two minutes. Pairing uses the official Moonlight challenge exchange. A successful exchange stores the client identity and pinned server certificate as Windows user-scoped DPAPI ciphertext under `%LOCALAPPDATA%\macbridge\moonlight`. The lookup key is the hash of the host and Sunshine HTTP port. The PIN is transient.
3. After pairing, choose **Auto (Recommended)** to prefer the existing pairing and use VNC on ordinary availability failures. Auto and headless tools never start an unsolicited pairing. A certificate mismatch or revoked pairing stops the attempt for manual review. Explicit VNC never starts the helper.
4. Use **Disconnect** to stop the desktop stream and **Reconnect** to start a new session. SSH remains available independently. When the host has an existing Desktop session, MacBridge requests resume. It refuses to displace another application.

## Architecture and diagnostics

- `src/session.rs` owns the lifecycle, revision checks, fallback, retry delay and framebuffer. A profile change cancels pending input, clears the previous image and invalidates screenshot coordinates. The GUI and MCP use the same session. `src/backend.rs` encapsulates VNC requests and incremental updates. `src/streaming.rs` holds validated application-wide preferences in the existing JSON configuration.
- `src/moonlight.rs` supervises a child process with private pipes, a bounded control channel and a latest-frame watch channel. Records have a one-byte kind, little-endian length and validated payload. The child sends a protocol version before any frames. Shutdown requests a graceful stop, then terminates a stuck process. The native process owns the single global Moonlight connection and joins its worker threads. No native pointers cross into Rust.
- `native/moonlight/host.cpp` uses upstream pairing and the [Moonlight Qt launch contract](https://github.com/moonlight-stream/moonlight-qt/blob/master/app/backend/nvhttp.cpp). It accepts self-signed Sunshine hosts with an exact pinned leaf and mutual TLS. A separate verified CA trust path is outside this implementation. Client keys never appear in command-line arguments. The helper suppresses protocol logs and reports fixed diagnostic messages.
- `native/moonlight/decoder.cpp` feeds complete Annex B access units to FFmpeg. It requests a fresh IDR on decoder failure. Only decoded frames can be superseded. The native writer and Rust viewer each retain the newest pending frame. RGBA storage is shared between the framebuffer and upload path. D3D11VA frames require a CPU download and conversion before the GPU texture upload. This preserves screenshots and the existing renderer at the cost of memory bandwidth.
- Moonlight diagnostics show texture uploads per second, decoded FPS, encoded payload rate, mean decode and conversion time, estimated ENet RTT, reported connection quality and frames dropped before upload. Missing measurements are marked unavailable. Upload FPS measures viewer activity rather than monitor refresh. RTT and decode time cannot measure input-to-display latency. VNC reports updates and bandwidth separately.
- Optional adaptive bitrate reduces the requested rate by 25% after eight consecutive poor-link reports, with a 2 Mb/s floor. It requires automatic reconnection and opens a new stream. A manual reconnect returns to the saved rate. The default is off.

## Dependencies and distribution

The helper uses [moonlight-common-c](https://github.com/moonlight-stream/moonlight-common-c/tree/b9260364ceec3cdf41cd617aab11a7a0bdbdbc6c) under GPLv3, its pinned ENet and nanors submodules, [curl](https://github.com/curl/curl/tree/e84766b621302deca6061aa5687a24e73bfaabbe), OpenSSL, Expat and [FFmpeg](https://ffmpeg.org/legal.html). The helper source carries GPL-3.0-only identifiers. The Rust client has no new Cargo dependencies. The evaluated [Rust implementation](https://github.com/MrCreativ3001/moonlight-common-rust) also uses GPLv3 or later and its pure Rust path lacks video encryption. Using bindgen would still require linking the native library and managing its global callback state. The separate process also isolates native failures from the viewer.

The main repository lacks a project-wide license grant. The regular release workflow ships the Rust executable alone. Before distributing a combined package, review compatibility and supply the applicable licenses, notices, corresponding source and build instructions. FFmpeg licensing depends on the selected build and enabled codecs. Separate processes alone do not settle the licensing question.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| Auto selects VNC | Hover over the VNC statistics. Check the helper path, matching DLLs, saved pairing and Tailscale connectivity. Select the explicit Moonlight mode to see the failure. |
| Pairing rejected or certificate changed | Verify the Mac and Sunshine identity locally. For an intentional host certificate replacement, revoke the old client in Sunshine, move the matching local DPAPI file aside and pair again. Never accept a replacement certificate silently. |
| Blank desktop or no input | Confirm an active display, a logged-in Mac session and Sunshine's screen and input permissions. Check the **Desktop** application and encoder logs on the host. |
| HEVC refused or software decoding | Check host codec support and the viewer's actual decoder label. Try H.264 or a lower resolution. A GPU preference cannot guarantee a particular adapter. |
| Poor remote performance | Check the Tailscale route and packet loss. Try 720p at 30 fps and 8 Mb/s, or lower the bitrate before increasing resolution. |
| Keyboard shortcuts differ | Windows Ctrl maps to Mac Command through Sunshine's right Option mapping. Verify the Mac keyboard layout and test UTF-8 input separately. |

## Verification without the Mac

```powershell
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --locked session::tests::auto_fallback_reconnects_vnc_and_closes_on_shutdown -- --ignored --exact
python native/moonlight/test_decoder.py $env:MACBRIDGE_MOONLIGHT_HELPER
python native/moonlight/test_host.py $env:MACBRIDGE_MOONLIGHT_HELPER
```

The Python tests require Python 3.10+, FFmpeg with libx264 and libx265, and OpenSSL on PATH. The host test uses loopback-only HTTP and mutual TLS with disposable certificates and storage. It checks pairing rejection and cleanup, certificate replacement refusal and authenticated desktop launch parameters. The mock intentionally rejects the launch before RTSP. The decoder test generates individual red frames at 128×72, 1080p and 1440p. A single-frame test cannot establish sustained throughput.

## Physical MacBook checklist

- [ ] Confirm the Intel launch, macOS permissions, fresh PIN pairing, saved identity reuse and certificate-change rejection.
- [ ] Start 1080p60 H.264 at 20 Mb/s on a direct Tailscale path. Record host encoder, Windows GPU adapter, actual decoder, upload FPS, RTT, conversion time, drops and CPU usage over ten minutes.
- [ ] Repeat at 1440p, with HEVC when advertised and at higher refresh rates only when supported. Check aspect ratio, color fidelity and monitor scaling.
- [ ] Test pointer corners, drag, scroll, Ctrl→Command, shortcuts, Unicode, clipboard paste, MCP screenshots and password input into a trusted masked field. Verify SSH, Finder downloads, power controls and detached agents.
- [ ] Switch profiles and backends while connected. Stop Sunshine, interrupt Tailscale, restore connectivity and test both fallback settings, explicit VNC and manual disconnect.
- [ ] Measure input-to-display timing with a high-speed camera on a local path and again over the internet. The 20–40 ms local goal and stable 60 FPS remain targets until measured.

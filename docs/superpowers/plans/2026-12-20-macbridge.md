# macbridge Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. Steps use checkbox syntax.

**Goal:** One Windows Rust app that shows the Mac screen over VNC (correct DPI scaling), serves the same screen plus SSH as an MCP server, and starts long agent runs on the Mac in tmux.

**Architecture:** One tokio process. A `Session` actor owns the RFB connection and framebuffer and exposes `Handle` (screenshot, pointer, key, size). The egui GUI and the MCP server both use the same `Handle`, so the user watches the agent live. SSH (`russh`) is a separate `Ssh` object used by MCP terminal tools and by agent mode. Own RFB client instead of a crate because macOS Screen Sharing needs Apple ARD auth (type 30), which common crates lack.

**Tech Stack:** Rust 2024, tokio, eframe/egui, russh, rmcp (streamable HTTP, axum), keyring, flate2, aes, md-5, num-bigint, image.

**Spec:** `docs/superpowers/specs/2026-12-20-macbridge-design.md`

## Global Constraints

- MCP listens on `127.0.0.1` only, bearer token required.
- Credentials only in Windows Credential Manager (`keyring`), never in files, logs or git.
- Screenshot default max width 1280, PNG.
- Windows Ctrl maps to Mac Cmd by default.
- Commit after every task, short messages, no co-author lines.

## Review Focus

- Mac sleeps / Tailscale drops: viewer reconnects, MCP tools return a clear error, not a hang.
- Window resized or DPI changed: pointer coordinates still land on the right Mac pixel.
- Server sends encodings we did not request or a zero-size rect: no panic.
- Shell command with huge output: truncated, not OOM.
- Wrong password: clear message, no retry loop that locks the account.

---

### Task 1: Scaffold + coordinate math
**Files:** `Cargo.toml`, `src/main.rs`, `src/scale.rs`
**Produces:** `scale::fit(view: (f32,f32), fb: (u32,u32)) -> Rect`; `scale::to_fb(pos, rect, fb) -> Option<(u16,u16)>`
- [ ] Test: `to_fb` maps view center to fb center; outside rect returns `None`; 2x-DPI fb in a 1/3-size view still maps edges exactly.
- [ ] Implement, `cargo test` green, commit.

### Task 2: RFB core (`src/rfb.rs`)
**Produces:** `rfb::connect(stream, Auth) -> Result<Conn>`; `Conn::next_event() -> Event` (`Resize`, `Update{rect,rgba}`, `CopyRect`); `Conn::pointer(x,y,buttons)`, `Conn::key(keysym,down)`, `Conn::request(incremental)`.
- [ ] Tests with in-memory fake server: handshake None-auth, VNC-auth, ARD-auth round trip; Raw rect; CopyRect; zero-size rect ignored.
- [ ] Implement RFB 3.8, security types 1/2/30, encodings Raw/CopyRect/ZRLE, commit per feature.

### Task 3: Session actor (`src/session.rs`)
**Produces:** `Session::spawn(cfg) -> Handle`; `Handle::{screenshot(max_w)->Vec<u8> PNG, pointer, key, type_text, size, frame_rx}`; auto-reconnect with backoff.
- [ ] Test: framebuffer composes Update+CopyRect; screenshot downscale keeps aspect.

### Task 4: Credentials + CLI (`src/creds.rs`, `src/main.rs`)
- [ ] `creds::{load,save}` via keyring; `macbridge setup --host --user` prompts password once.

### Task 5: egui viewer (`src/app.rs`)
- [ ] First-run connect form, then auto-connect; fit/1:1/zoom, status bar, keymap Ctrl→Cmd, DPI-correct pointer using Task 1.

### Task 6: SSH (`src/ssh.rs`)
**Produces:** `Ssh::exec(cmd, timeout) -> ExecResult{stdout,stderr,code}` (output capped 256 KiB); persistent shell.
- [ ] Test against local `exec` stub trait; truncation test.

### Task 7: MCP server (`src/mcp.rs`)
- [ ] Tools: `screenshot, click, double_click, drag, type_text, key, scroll, screen_size, ssh_exec`; bearer-token axum layer; app prints `claude mcp add` line.

### Task 8: Agent mode (`src/agent.rs`)
- [ ] `start(prompt)`, `status()`, `log(n)` via tmux over SSH; GUI panel.

### Task 9: Docs + push
- [ ] README, push to origin/main.

# Streaming upgrade

## Implementation plan

- [x] Inspect the existing VNC actor, egui renderer, SSH, MCP, profile storage and tests. Preserve the existing working tree on its original branch.
- [x] Move protocol-specific transport and flow control behind a common desktop session interface. Verify existing RFB behavior.
- [x] Integrate Sunshine pairing, authenticated launch, video and input through the official Moonlight core. Build and verify the native component independently.
- [ ] Add persisted backend selection, fallback/reconnection and streaming settings with clear diagnostics.
- [ ] Test malformed data, synthetic frames, input translation, session changes, cancellations, fallback and native decoding.
- [ ] Document setup, licensing, limitations and the physical hardware test procedure. Commit and push the verified changes.

## Existing architecture

The GUI and authenticated localhost MCP server share one Tokio session actor. It owns the screen connection, framebuffer and input stream. The RFB decoder already supports Apple ARD authentication, CopyRect, ZRLE, Zlib, RGB565 and raw strips. SSH, file downloads, power controls and detached agents use a separate SSH handle pinned to the selected host. Tailscale provides ordinary private IP connectivity to both transports.

The VNC renderer uploads changed regions to an egui texture. That approach works well for mostly static desktops. Whole-frame video needs bounded delivery and ownership transfer to avoid queuing obsolete frames. Connection negotiation previously blocked the actor from processing configuration changes until its timeout.

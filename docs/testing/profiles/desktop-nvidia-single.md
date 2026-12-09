# Hardware Profile: Desktop — Single-GPU NVIDIA + Single High-Refresh VRR Ultrawide

This hardware profile pairs with [../core.md](../core.md) to form a complete 51-case validation pass for a single-GPU NVIDIA desktop workstation driving a single high-refresh VRR ultrawide display.

---

## 1. Hardware & Software Manifest

| Component | Reference Hardware |
| :--- | :--- |
| **Platform** | x86_64 Desktop Workstation |
| **OS / Kernel** | Ubuntu 26.04.1 LTS, Linux `7.0.0-44-generic` |
| **CPU / RAM** | AMD Ryzen 9 3900X (12C / 24T), 60 GiB RAM |
| **GPU / Driver** | NVIDIA GeForce RTX 4070 Ti (`AD104`), proprietary driver `595.112.07` |
| **Connected Display** | `HDMI-A-1`: LG ULTRAGEAR+ (21:9 ultrawide, 1040×440 mm), native `2560x1080 @ 119.95 Hz`, VRR range `48–255 Hz` |
| **Disconnected Outputs** | `DP-1`, `DP-2`, `DP-3` |
| **Keyboard** | Leopold FC900R (USB HID + Consumer/System Control media keys) |
| **Mouse** | Logitech G502 X (pointer, scroll wheel, side buttons, secondary HID keyboard) |
| **Session Stack** | GDM (`gdm-wayland-session`) → `leaf`, `Xwayland :0` (rootless), `pipewire` + `wireplumber`, `xdg-desktop-portal` + `xdg-desktop-portal-gtk` |

### Scope Boundary for This Profile
- **Covered here + [../core.md](../core.md)**: Single-GPU NVIDIA DRM/KMS, explicit sync (`wp_linux_drm_syncobj_manager_v1`), 120 Hz pacing, VRR (`48–255 Hz`), hardware cursor & fallback, opt-in overlay plane scanout, tearing-control safe fallback, single-output fractional scaling/modes/transforms, DPMS, gamma LUT, and all 42 core compositor cases.
- **Deferred to the Laptop + Multi-Monitor Profile**: Multi-monitor topology (`FocusMonitor`, `MoveWorkspaceToOutput`, monitor-to-workspace swap-on-conflict, hotplug/unplug & `last_workspace_by_output`, cross-monitor `warp-cursor`, mixed-DPI/mixed-refresh), output mirroring (`output mirror`), multi-GPU/PRIME/DisplayLink docks, touchpad & multi-finger gestures (`zwp_pointer_gestures_v1`), trackpoint, lid switch, touchscreen (`wl_touch`), and graphics tablet (`zwp_tablet_manager_v2`).

---

## 2. Suite B — NVIDIA, DRM/KMS, Scaling & Single-Output Display (`DRM`)

- **`DRM-01` — Explicit Sync (`wp_linux_drm_syncobj_manager_v1`), DMABUF v4 & NVIDIA VRAM Profile**
  - **Steps**: Verify `wp_linux_drm_syncobj_manager_v1` and `zwp_linux_dmabuf_v1` are advertised (`wayland-info` or `$XDG_RUNTIME_DIR/leaf.log`) and `/etc/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json` is installed. Open hardware-accelerated Wayland clients (`firefox`, `google-chrome`, `mpv --gpu-context=wayland`, `alacritty`) simultaneously and rapidly scroll/resize/open/close them while watching `leaf` VRAM in `nvtop` or `nvidia-smi`.
  - **Pass Criteria**: Zero out-of-order frames, zero flickering/jittering textures, zero black/corrupt tiles on NVIDIA `595.x`; `leaf` VRAM stays bounded (~100–200 MiB) instead of ballooning to 1 GiB+.
- **`DRM-02` — 120 Hz Frame Pacing & High-Priority EGL Context (`wp_presentation`, `wp_fifo_manager_v1`, `wp_commit_timing_manager_v1`)**
  - **Steps**: Play 60 fps / 120 fps video in `mpv` and run a smooth scroll/animation test in `firefox` (e.g., `testufo.com` or heavy 3D WebGL / GPU compute load) at `2560x1080@120Hz` while moving the cursor and switching focus.
  - **Pass Criteria**: Smooth 120 Hz cadence with no dropped-frame stutters; compositor and cursor remain responsive under heavy GPU load (`ContextPriority::High`); continuous pointer motion does not starve client frame callbacks.
- **`DRM-03` — VRR / Adaptive Sync (`48–255 Hz` on `HDMI-A-1`)**
  - **Steps**:
    1. Configure `output-port "HDMI-A-1" { vrr "on" }` → `leafctl reload`. Check monitor OSD refresh-rate counter while idle vs running `mpv` / `vkcube`.
    2. Switch to `vrr "on-demand"` → `leafctl reload`. Verify VRR stays off on desktop/terminals and engages when fullscreening a video/game client (`mpv --fs`, `vkcube` fullscreen, or a client setting `wp_content_type_manager_v1`).
    3. Optionally enable `general { skip-cursor-only-updates-during-vrr #true }` → `leafctl reload` and move the cursor over a steady VRR scene to verify reduced cursor-induced refresh spikes/flicker (then revert).
    4. Toggle `adaptive_sync` via `wlr-randr --output HDMI-A-1 --adaptive-sync enabled|disabled`.
  - **Pass Criteria**: Monitor VRR engages and disengages cleanly without blanking lockups or flicker; `leaf.log` reports no DRM atomic commit failures.
- **`DRM-04` — Hardware Cursor Plane & Software Fallback**
  - **Steps**: Move the Logitech G502 X rapidly across `HDMI-A-1` over idle and busy windows; trigger cursor shape changes (text I-beam, resize arrows, pointer hand, custom app cursor in `firefox`).
  - **Pass Criteria**: Low-latency, tear-free cursor movement on the hardware cursor plane; no clipping, trails, or invisible cursor under fractional scaling or output transforms; custom cursors using `wl_surface.offset` keep accurate click hotspots.
- **`DRM-05` — Opt-In Hardware Overlay Plane Scanout**
  - **Steps**: Enable `output-port "HDMI-A-1" { allow-overlay-scanout #true }` → `leafctl reload`. Play hardware-decoded video in both **windowed** and **fullscreen** `mpv` / `firefox`. Repeatedly trigger and dismiss an overlay (`fuzzel` or `mako` notification) over the video. Optionally verify `LEAF_NO_OVERLAY_SCANOUT=1` kill-switch behavior on restart.
  - **Pass Criteria**: Windowed and fullscreen video play cleanly with no color corruption, black frames, or stutter; overlays trigger smooth fallback to GL composition without flicker; `$XDG_RUNTIME_DIR/leaf.log` shows no spurious overlay-scanout disable latch caused by primary-plane fallback.
- **`DRM-06` — Tearing Control Safe Fallback (`wp_tearing_control_manager_v1`)**
  - **Steps**: Set `output-port "HDMI-A-1" { allow-tearing #true }` → `leafctl reload`. Launch a fullscreen Vulkan/GL client requesting async presentation (`vkcube` or a game).
  - **Pass Criteria**: Protocol negotiates without client crash; compositor safely falls back to VSync/VRR (pending upstream Smithay `PAGE_FLIP_ASYNC` support), with no DRM commit errors in `leaf.log`.
- **`DRM-07` — Fractional Scaling, Modes & Transforms (`HDMI-A-1`)**
  - **Steps**:
    1. Test `output-port "HDMI-A-1" { scale 1.25 }` and `scale 1.5` via `config.kdl` + `leafctl reload` (and via `wlr-randr`). Tile 4 terminals side-by-side and inspect borders/edges.
    2. Test `mode "1920x1080@60"` and restore `mode "2560x1080@120"`.
    3. Test `transform "90"` / `"180"` and restore `"normal"`.
  - **Pass Criteria**: Zero 1px gaps/seams between adjacent tiled windows at `1.25`/`1.5`; uniform integer-snapped border widths; pointer coordinates align accurately under rotation; `waybar` workarea recalculates cleanly.
- **`DRM-08` — DPMS Output Power & Occluded 1 Hz Fallback Timer**
  - **Steps**: Trigger DPMS off via `wlopm --off HDMI-A-1` (or `swayidle` timeout) both while a terminal/video is running and on an empty workspace with only `waybar` or `swaylock` active; wait 5 seconds, then wake via input or `wlopm --on HDMI-A-1`. Also switch away from a workspace running `mpv` or `firefox` and verify it does not stall/disconnect while occluded.
  - **Pass Criteria**: Monitor enters standby and wakes cleanly without modeset hang; hidden/DPMS-off clients (including lock and layer surfaces when zero windows are mapped) continue receiving 1 Hz fallback frame/commit callbacks without freezing or protocol timeout.
- **`DRM-09` — Atomic Gamma LUT Control (`zwlr_gamma_control_manager_v1`)**
  - **Steps**: Run `wlsunset -T 4500 -t 4500` (or `gammastep -O 4500`). Verify warm color shift. Launch a second instance simultaneously (should be rejected as single-controller-per-output). Kill the first instance (`Ctrl+C`), and verify fresh `leaf` startup also resets any stale gamma LUT from a prior session.
  - **Pass Criteria**: Smooth color temperature shift on `HDMI-A-1` (preferring atomic `GAMMA_LUT` property blobs with legacy fallback); second client cleanly denied; killing the controller or starting a fresh session restores the linear identity gamma ramp immediately.

---

## 3. Execution Sign-Off (`core.md` + `desktop-nvidia-single.md`)

| Suite | Source | Total Cases | Pass | Fail | Blocked / Skipped | Notes |
| :--- | :--- | :---: | :---: | :---: | :---: | :--- |
| **A. Baseline & Session (`BASE`)** | `core.md` | 4 | | | | |
| **B. NVIDIA / DRM / Display (`DRM`)** | *This profile* | 9 | | | | |
| **C. Tiling & Workspaces (`TILE`)** | `core.md` | 11 | | | | |
| **D. Interaction & Input (`INPUT`)** | `core.md` | 10 | | | | |
| **E. Desktop Shell & Capture (`SHELL`)** | `core.md` | 9 | | | | |
| **F. XWayland (`XWL`)** | `core.md` | 5 | | | | |
| **G. Config & IPC (`CFG`)** | `core.md` | 3 | | | | |
| **Total** | | **51** | | | | |

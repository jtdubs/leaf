# NVIDIA, HiDPI & Multi-GPU

`leaf` is primarily tested on the maintainer’s two machines—an **NVIDIA RTX 4070 Ti 4K desktop** and a **HiDPI fractional-scale laptop**. Other GPU, dock, and multi-GPU configurations are supported on a best-effort basis.

---

## NVIDIA Explicit Sync Setup

`leaf` supports NVIDIA GPUs via DRM/GBM and `wp_linux_drm_syncobj_manager_v1` (Wayland explicit sync).

### Kernel & Driver Requirements

1. **Driver:** NVIDIA **555+** open or proprietary kernel modules (required for Wayland explicit sync).
2. **Kernel parameters:** Ensure DRM KMS modesetting is enabled:
   ```text
   nvidia-drm.modeset=1 nvidia-drm.fbdev=1
   ```
   Verify after reboot:
   ```bash
   cat /sys/module/nvidia_drm/parameters/modeset   # should print Y
   ```
3. **Explicit sync:** Enabled automatically when the driver exposes DRM syncobj support.
4. **Hardware cursor fallback:** If a cursor buffer format/modifier is rejected by the NVIDIA DRM cursor plane, `leaf` automatically falls back to software cursor rendering (or set `LEAF_NO_HW_CURSOR=1` to force software cursors globally).

### Common NVIDIA Notes

- **Black screen on TTY launch:** Check `/sys/module/nvidia_drm/parameters/modeset` and inspect `$XDG_RUNTIME_DIR/leaf.log` for DRM permission/device errors. Ensure your user has an active `logind`/`seatd` session.
- **Flickering or out-of-order frames in Chromium/Electron/Alacritty:** Verify you are on NVIDIA driver 555+ and that `wp_linux_drm_syncobj_manager_v1` is active in `$XDG_RUNTIME_DIR/leaf.log`.
- **Electron/Chromium apps launching under XWayland:** Pass `--ozone-platform=wayland` (or set `ELECTRON_OZONE_PLATFORM_HINT=auto`) for native Wayland + crisp fractional scaling.

### High VRAM Usage (`GLVidHeapReuseRatio = 0`)

NVIDIA's EGL driver retains freed compositor buffers in an internal heap pool by default, which can cause `leaf` to hold 500 MiB–1 GiB+ of VRAM on 4K displays (visible in `nvidia-smi` or `nvtop`) instead of ~100 MiB.

`leaf` ships an NVIDIA application profile (`contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json`) that sets `GLVidHeapReuseRatio = 0` for the `leaf` process. Distribution packages (`.deb`, AUR, Fedora RPM) and `just install` install it automatically to:

```text
/etc/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json
```

If you run `leaf` directly from a source build without `just install`, install the profile manually and restart `leaf`:

```bash
sudo install -Dm644 contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json \
    /etc/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json
```

---

## HiDPI, Fractional Scaling & XWayland

Configure per-output resolution, position, scale, VRR, and tearing in `config.kdl`:

```kdl
output-device "desk-4k" {
    match make="DEL" model="DELL U2723QE"
    mode "3840x2160@60"
    position x=0 y=0
    scale 2.0
    vrr "on-demand"         // "off", "on", or "on-demand"
    allow-tearing #false    // Opt-in tearing for unoccluded fullscreen async clients
}

output-port "eDP-1" {
    mode "2256x1504@59.999"
    position x=1920 y=0
    scale 1.5
    allow-overlay-scanout #true  // Opt-in hardware overlay plane scanout (falls back to GL on rejection)
}
```

- **Zero 1px seams:** `leaf` computes edge-rounded physical coordinates for fractional scales (`1.5x`, `1.25x`, etc.) so adjacent tiled windows and borders meet cleanly with zero subpixel gaps.
- **Hardware overlay planes:** Set `allow-overlay-scanout #true` on an output to allow DRM overlay plane scanout (e.g., windowed video playback on Intel/AMD laptops). If the driver rejects overlay scanout, `leaf` automatically falls back to GL compositing (or set `LEAF_NO_OVERLAY_SCANOUT=1` to disable globally).
- **Crisp HiDPI XWayland (or pure-Wayland mode):** Integrated `xwayland_shell_v1` supports configurable scaling (`"auto"`, `"integer"`, `"none"`, or a custom factor) along with `XSettings` (`Xft/DPI`, `Gdk/WindowScalingFactor`) and `RESOURCE_MANAGER` sync, or can be disabled entirely for pure-Wayland sessions:
  ```kdl
  xwayland {
      enabled #true   // Set #false to run without launching Xwayland
      scale "auto"
  }
  ```

---

## Multi-GPU, USB-C Docks & Output Mirroring

- **Hybrid / Multi-GPU:** `leaf` uses Smithay’s `MultiRenderer` for cross-GPU dmabuf import/copy, per-surface `render_node.dev_id()` dmabuf feedback tranches, render-less secondary DRM / USB-C dock outputs (`GbmFramebufferExporter`), and GPU hotplug with primary re-election.
- **Output Mirroring / Cloning:** Mirror a presentation display or projector in `config.kdl` or live via `leafctl`:
  ```kdl
  output-port "HDMI-A-1" {
      mode "1920x1080@60"
      mirror "eDP-1"
  }
  ```
  ```bash
  leafctl output mirror HDMI-A-1 eDP-1
  leafctl output mirror HDMI-A-1 off
  ```

---

## Laptop Lid Switch & Multi-Layout Keyboards

Bind hardware switches directly in `config.kdl`:

```kdl
switches {
    lid-close { output-disable "eDP-1" }
    lid-open  { output-enable  "eDP-1" }
}
```

Configure multiple XKB layouts and switch on the fly:

```kdl
input {
    keyboard {
        xkb-layout "us,de"
        xkb-options "caps:escape"
    }
}

binds {
    Mod4+Alt+Space { switch-xkb-layout "next" }
}
```

```bash
leafctl query inputs --json
leafctl input switch-layout next
leafctl input switch-layout 0
```

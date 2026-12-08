# Troubleshooting & Bug Reports

## Reading Logs

`leaf` writes structured logs and panic traces to `$XDG_RUNTIME_DIR/leaf.log` (and `stderr` when launched interactively).

For verbose diagnostics when reproducing an issue:

```bash
RUST_LOG=leaf=debug leaf --backend drm
```

---

## Common Issues

### Config Reload Failed

Config reloads are atomic—if `config.kdl` or any `include`d file has a syntax or semantic error, your live session is left untouched. Run offline validation to see the full `miette` diagnostic with file and line spans:

```bash
leafctl validate
# or for a specific file:
leafctl validate --config ~/.config/leaf/config.kdl
```

### Nested Session Doesn’t Capture `Mod4`

Your host compositor intercepts <kbd>Mod4</kbd> before it reaches the nested `winit` window. Pass `--nested-mod alt` (or run `just run-nested`) so <kbd>Alt</kbd> acts as the quasi-modifier inside the nested window.

### Screen Sharing Fails in Browsers

1. Ensure `xdg-desktop-portal`, `xdg-desktop-portal-wlr`, and `xdg-desktop-portal-gtk` are installed.
2. Verify `/usr/share/xdg-desktop-portal/leaf-portals.conf` is present.
3. Check `systemctl --user status pipewire wireplumber xdg-desktop-portal xdg-desktop-portal-wlr`.

### Reporting a Bug

When opening a [GitHub issue](https://github.com/jtdubs/leaf/issues/new/choose), please attach:
- `leaf --version` and `leafctl --version`
- GPU & driver version (`lspci -k | grep -A3 -E 'VGA|3D'`, `nvidia-smi` if NVIDIA)
- Output & input state: `leafctl query monitors --json` and `leafctl query inputs --json`
- Config validation output: `leafctl validate`
- Relevant excerpt from `$XDG_RUNTIME_DIR/leaf.log`

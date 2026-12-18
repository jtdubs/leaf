# First Session & Quick Setup

## Safe First Boot

When `--config <path>` is omitted, `leaf` looks for configuration in this order:

1. `$XDG_CONFIG_HOME/leaf/config.kdl` (defaults to `~/.config/leaf/config.kdl`)
2. `/etc/leaf/config.kdl` (installed by packages and `just install`)
3. A **built-in safe fallback config**

Because of the built-in fallback, booting `leaf` from a display manager without pre-writing a config will never trap you on a blank screen—you always have working bindings to spawn a terminal (<kbd>Mod4</kbd>+<kbd>Return</kbd>, automatically probing `$TERMINAL`, `alacritty`, `foot`, `kitty`, `wezterm`, `ghostty`, `gnome-terminal`, `xterm`), navigate (<kbd>Mod4</kbd>+<kbd>h/j/k/l</kbd>), close windows (<kbd>Mod4</kbd>+<kbd>x</kbd>), switch workspaces (<kbd>Mod4</kbd>+<kbd>1..0</kbd>), reload config (<kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>c</kbd>), and exit (<kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>q</kbd>).

---

## Copy & Customize Your Config

```bash
mkdir -p ~/.config/leaf
cp /etc/leaf/config.kdl ~/.config/leaf/config.kdl   # or contrib/config.kdl from the repo
leafctl validate                                    # offline syntax & semantic check
```

If `leaf` started using `/etc/leaf/config.kdl` or the built-in fallback, creating `~/.config/leaf/config.kdl` and reloading (<kbd>Mod4</kbd>+<kbd>Shift</kbd>+<kbd>c</kbd> or `leafctl reload`) picks up your new user config immediately.

### Splitting Config with `include`

You can split outputs, themes, rules, or host-specific overrides into separate files:

```kdl
include "theme.kdl"
include "outputs.kdl"
include "local.kdl" optional=#true
```

- Paths resolve relative to the including file’s directory (and support `~/`).
- `optional=#true` silently skips missing files.
- Reloads are **atomic**: if any file has a syntax, cycle, or semantic error, your running session is left untouched and `miette` diagnostics point to the exact file and line.

---

## Launching a Native Session

- **Display Manager (GDM, SDDM, greetd):** Select **leaf** from the session menu (`/usr/share/wayland-sessions/leaf.desktop`).
- **TTY:** Run `leaf --backend drm` (or simply `leaf` when neither `WAYLAND_DISPLAY` nor `DISPLAY` is set).

On startup, `leaf` exports `WAYLAND_DISPLAY`, `XDG_CURRENT_DESKTOP=leaf`, `XDG_SESSION_TYPE=wayland`, `XDG_SESSION_ID` (when set), `DISPLAY` (when XWayland is active), `XCURSOR_THEME`, and `XCURSOR_SIZE` to `dbus-update-activation-environment` and `systemctl --user import-environment`.

---

## Shell Completions

Packages and `just install` install `leafctl` completions automatically. To generate them manually:

```bash
leafctl completions bash > ~/.local/share/bash-completion/completions/leafctl
leafctl completions zsh  > ~/.zfunc/_leafctl
leafctl completions fish > ~/.config/fish/completions/leafctl.fish
```

Now you’re ready to dive into the [Interaction Model Tutorial](../tutorial/01-quasi-mode.md)!

Name:           leaf
Version:        0.8.0
Release:        1%{?dist}
Summary:        A Wayland tiling compositor inspired by bspwm and Vim

License:        MIT-0
URL:            https://github.com/jtdubs/leaf
Source0:        %{url}/archive/refs/tags/v%{version}/%{name}-%{version}.tar.gz

ExclusiveArch:  x86_64 aarch64

BuildRequires:  cargo >= 1.99
BuildRequires:  rust >= 1.99
BuildRequires:  systemd-rpm-macros
BuildRequires:  pkgconfig(egl)
BuildRequires:  pkgconfig(gbm)
BuildRequires:  pkgconfig(glesv2)
BuildRequires:  pkgconfig(libdrm)
BuildRequires:  pkgconfig(libinput)
BuildRequires:  pkgconfig(libseat)
BuildRequires:  pkgconfig(libudev)
BuildRequires:  pkgconfig(wayland-client)
BuildRequires:  pkgconfig(wayland-server)
BuildRequires:  pkgconfig(xkbcommon)

Requires:       mesa-libEGL
Requires:       mesa-libGLES
Recommends:     xorg-x11-server-Xwayland
Recommends:     xdg-desktop-portal-wlr
Recommends:     xdg-desktop-portal-gtk

%description
leaf is a Wayland tiling compositor built in Rust on top of Smithay,
combining bspwm-style tiling (receptacles,
monocle mode) with a declarative KDL configuration, a global workspace pool,
and the leafctl IPC CLI.

%prep
%autosetup -n %{name}-%{version}

%build
export CARGO_TARGET_DIR=target
cargo build --release --locked --bin leaf --bin leafctl

mkdir -p target/release/completions target/release/man
target/release/leafctl completions bash > target/release/completions/leafctl.bash
target/release/leafctl completions zsh > target/release/completions/_leafctl
target/release/leafctl completions fish > target/release/completions/leafctl.fish
target/release/leaf --generate-man target/release/man
target/release/leafctl man target/release/man

%install
install -Dm755 target/release/leaf %{buildroot}%{_bindir}/leaf
install -Dm755 target/release/leafctl %{buildroot}%{_bindir}/leafctl

install -Dm644 contrib/leaf.desktop %{buildroot}%{_datadir}/wayland-sessions/leaf.desktop
install -Dm644 assets/leaf.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/leaf.svg
install -Dm644 contrib/leaf-portals.conf %{buildroot}%{_datadir}/xdg-desktop-portal/leaf-portals.conf
install -Dm644 contrib/systemd/leaf-session.target %{buildroot}%{_userunitdir}/leaf-session.target
install -Dm644 contrib/config.kdl %{buildroot}%{_sysconfdir}/leaf/config.kdl
install -Dm644 contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json %{buildroot}%{_sysconfdir}/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json

install -Dm644 target/release/completions/leafctl.bash %{buildroot}%{_datadir}/bash-completion/completions/leafctl
install -Dm644 target/release/completions/_leafctl %{buildroot}%{_datadir}/zsh/site-functions/_leafctl
install -Dm644 target/release/completions/leafctl.fish %{buildroot}%{_datadir}/fish/vendor_completions.d/leafctl.fish

install -Dm644 target/release/man/leaf.1 %{buildroot}%{_mandir}/man1/leaf.1
install -Dm644 target/release/man/leafctl.1 %{buildroot}%{_mandir}/man1/leafctl.1
install -Dm644 docs/man/leaf-config.5 %{buildroot}%{_mandir}/man5/leaf-config.5

%files
%license LICENSE
%doc README.md CHANGELOG.md
%config(noreplace) %{_sysconfdir}/leaf/config.kdl
%config(noreplace) %{_sysconfdir}/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json
%{_bindir}/leaf
%{_bindir}/leafctl
%{_datadir}/wayland-sessions/leaf.desktop
%{_datadir}/icons/hicolor/scalable/apps/leaf.svg
%{_datadir}/xdg-desktop-portal/leaf-portals.conf
%{_userunitdir}/leaf-session.target
%{_datadir}/bash-completion/completions/leafctl
%{_datadir}/zsh/site-functions/_leafctl
%{_datadir}/fish/vendor_completions.d/leafctl.fish
%{_mandir}/man1/leaf.1*
%{_mandir}/man1/leafctl.1*
%{_mandir}/man5/leaf-config.5*

%changelog
* Sun Dec 27 2026 jtdubs <jtdubs@gmail.com> - 0.8.0-1
- Release leaf 0.8.0 (first-class focusable receptacles with tree-order auto-consumption, output-toggle action & leafctl output enable/disable/toggle, DRM modeset keyboard focus suspension, and interaction mode overlay border-width fix)

* Sat Dec 19 2026 jtdubs <jtdubs@gmail.com> - 0.7.1-1
- Release leaf 0.7.1 (support X11 _GTK_FRAME_EXTENTS for XWayland CSD windows)

* Sat Dec 19 2026 jtdubs <jtdubs@gmail.com> - 0.7.0-1
- Release leaf 0.7.0 (zero-alloc frame telemetry & leafctl query perf, per-CRTC late-latching scheduler & max-render-time config, render/VRR latency optimizations, default multi-monitor bindings, per-monitor ext-workspace-v1 groups, and XWayland OR menu focus fixes)

* Thu Dec 17 2026 jtdubs <jtdubs@gmail.com> - 0.6.0-1
- Release leaf 0.6.0 (leafctl waybar subcommand, NixOS module, LEAF_SOCKET & XDG_SESSION_ID session export/cleanup, and touchpad dwt default fix)

* Wed Dec 16 2026 jtdubs <jtdubs@gmail.com> - 0.5.3-1
- Release leaf 0.5.3 (third-party license compliance bundling, cargo-deny enforcement, and test race hardening)

* Tue Dec 15 2026 jtdubs <jtdubs@gmail.com> - 0.5.2-1
- Release leaf 0.5.2 (Wayland/input/XWayland compatibility and DRM/S3 resume recovery fixes)

* Mon Dec 14 2026 jtdubs <jtdubs@gmail.com> - 0.5.1-1
- Release leaf 0.5.1 (XWayland floating sizing, opacity, focus, and cursor fixes)

* Sat Dec 12 2026 jtdubs <jtdubs@gmail.com> - 0.5.0-1
- Release 0.5.0: configurable monocle directional focus cycling (general.monocle-cycle-axis), flicker-free monocle window switching, and docs/packaging/CI cleanup.

* Wed Dec 09 2026 jtdubs <jtdubs@gmail.com> - 0.4.0-1
- Release 0.4.0: output-port/output-device config split, virtual outputs & --backend headless, wp_drm_lease_v1 VR leasing, D-Bus integration (systemd1/locale1/ScreenSaver/login1), xdg_toplevel_tag_v1, KDE server decorations, input polish, and DRM/NVIDIA hardening.

* Wed Dec 09 2026 jtdubs <jtdubs@gmail.com> - 0.3.0-1
- Release 0.3.0: HUD orthogonal window collection, global Ring overlay (replacing scratchpad), first-class receptacles (removing preselection), canonical icon, libinput query inputs, and session/floating fixes.

* Tue Dec 08 2026 jtdubs <jtdubs@gmail.com> - 0.2.0-1
- Release 0.2.0: Phases 8-10 protocol/DRM/WM parity, IPC version & keybinds queries, XWayland fixes, and post-audit hardening.

* Mon Dec 07 2026 jtdubs <jtdubs@gmail.com> - 0.1.0-1
- Initial Fedora Copr RPM packaging for leaf and leafctl with session files, completions, and man pages.

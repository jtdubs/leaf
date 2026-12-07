# Security Policy

## Supported Versions

Security fixes are applied to the latest release on the `main` branch.

| Version | Supported |
| :--- | :--- |
| Latest release / `main` | Yes |
| Older releases | No |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, please report them privately using [GitHub Private Vulnerability Reporting](https://github.com/jtdubs/leaf/security/advisories/new).

When reporting an issue, please include:
- A clear description of the vulnerability and its potential impact
- Steps to reproduce or a minimal proof of concept
- Affected `leaf` version or commit hash, plus relevant environment details (backend, distro, GPU/driver if applicable)

### Areas of Particular Security Interest

`leaf` is a Wayland compositor with several security-sensitive boundaries:
- **Session locking (`ext-session-lock-v1`)**: Bypassing lock-screen input isolation, rendering unlocked client content/cursors while locked, or exposing locked desktop contents via screencopy/capture protocols.
- **Sandbox isolation (`wp_security_context_v1`)**: Privileged Wayland globals leaking to sandboxed (e.g., Flatpak) clients.
- **IPC socket (`$LEAF_SOCKET`)**: Privilege escalation or cross-user access bypassing `0o600` permissions and `SO_PEERCRED` verification.
- **Config parsing & reload**: Denial-of-service or unintended filesystem access via `config.kdl` / `include` handling.
- **Privileged hardware/session handling**: `libseat`/DRM/VT-switch teardown or privilege leaks.

## Disclosure Process

We aim to acknowledge security reports within 72 hours and will work with you to validate, fix, and coordinate disclosure once a patch is available.

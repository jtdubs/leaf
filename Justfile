set shell := ["bash", "-euo", "pipefail", "-c"]

default: presubmit

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    env -u WAYLAND_DISPLAY -u DISPLAY -u LEAF_SOCKET -u XDG_ACTIVATION_TOKEN cargo test --workspace

# Check dependency licenses against the permissive allowlist (uses cargo-deny if installed,
# otherwise validates linked crate SPDX tokens offline via scripts/generate-third-party-licenses.py).
license-check:
    #!/usr/bin/env bash
    set -euo pipefail
    HOST_TARGET="$(rustc -vV | sed -n 's/^host: //p')"
    if command -v cargo-deny >/dev/null 2>&1; then
        cargo deny check licenses
    fi
    python3 scripts/generate-third-party-licenses.py --offline --check --target "$HOST_TARGET"

# Generate THIRD_PARTY_LICENSES.txt for the host target into `target/release/` (or a custom path).
licenses out_file="target/release/THIRD_PARTY_LICENSES.txt":
    #!/usr/bin/env bash
    set -euo pipefail
    HOST_TARGET="$(rustc -vV | sed -n 's/^host: //p')"
    python3 scripts/generate-third-party-licenses.py --target "$HOST_TARGET" -o "{{out_file}}"

presubmit: fmt-check clippy license-check test

run-nested config="contrib/config.kdl":
    cargo run --bin leaf -- --config {{config}} --nested-mod alt 2>&1 | tee leaf.log

# Record hermetic, privacy-safe interaction-model demo clips into `target/demos/`.
# Pass optional scenario names/filters or flags (e.g., `just record-demos --list`, `just record-demos visual`).
record-demos *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ ! -x target/release/leaf && ! -x target/debug/leaf ]]; then
        cargo build --bin leaf --bin leafctl
    elif [[ ! -x target/release/leafctl && ! -x target/debug/leafctl ]]; then
        cargo build --bin leafctl
    fi
    python3 scripts/demos/run.py {{args}}

# Copy any locally recorded demo slide decks into `book/src/assets/demos/` and build the mdBook site.
docs-build:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p book/src/assets/demos
    if [[ -d target/demos ]]; then
        cp -a target/demos/. book/src/assets/demos/
    fi
    mdbook build book

# Serve the mdBook documentation locally with live reload (populating any local demo slide decks).
docs-serve:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p book/src/assets/demos
    if [[ -d target/demos ]]; then
        cp -a target/demos/. book/src/assets/demos/
    fi
    mdbook serve book --open

# Pack recorded demo slide decks from `target/demos/` and upload to the rolling `docs-media` GitHub Release.
publish-demos:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ ! -d target/demos ]] || [[ -z "$(ls -A target/demos)" ]]; then
        echo "error: no demo slide decks found in target/demos/ (run 'just record-demos' first)" >&2
        exit 1
    fi
    ARCHIVE="target/demos-media.tar.gz"
    REPO="${GH_REPO:-jtdubs/leaf}"
    tar -czf "$ARCHIVE" -C target/demos .
    if ! gh release view docs-media -R "$REPO" >/dev/null 2>&1; then
        gh release create docs-media "$ARCHIVE" -R "$REPO" \
            --title "Documentation Media Assets" \
            --notes "Rolling interactive slide-deck asset bundle for the leaf mdBook documentation site." \
            --prerelease
    else
        gh release upload docs-media "$ARCHIVE" -R "$REPO" --clobber
    fi

run:
    RUST_LOG=info cargo run --bin leaf -- --backend drm 2>&1 | tee leaf.log

PREFIX := env("PREFIX", "/usr/local")
DESTDIR := env("DESTDIR", "")

# Build release binaries and install `leaf`, `leafctl`, session integration files,
# default config, shell completions, and man pages. Respects `PREFIX` (default: `/usr/local`)
# and `DESTDIR` (default: empty).
install:
    #!/usr/bin/env bash
    set -euo pipefail
    PREFIX="{{PREFIX}}"
    DESTDIR="{{DESTDIR}}"
    cargo build --release --bin leaf --bin leafctl

    SUDO=""
    if [[ -z "$DESTDIR" && "$(id -u)" -ne 0 ]]; then
        SUDO="sudo"
    fi

    $SUDO install -Dm755 target/release/leaf "${DESTDIR}${PREFIX}/bin/leaf"
    $SUDO install -Dm755 target/release/leafctl "${DESTDIR}${PREFIX}/bin/leafctl"
    $SUDO install -Dm644 contrib/leaf.desktop "${DESTDIR}/usr/share/wayland-sessions/leaf.desktop"
    $SUDO install -Dm644 assets/leaf.svg "${DESTDIR}/usr/share/icons/hicolor/scalable/apps/leaf.svg"
    $SUDO install -Dm644 contrib/leaf-portals.conf "${DESTDIR}/usr/share/xdg-desktop-portal/leaf-portals.conf"
    $SUDO install -Dm644 contrib/systemd/leaf-session.target "${DESTDIR}/usr/lib/systemd/user/leaf-session.target"
    $SUDO install -Dm644 contrib/config.kdl "${DESTDIR}/etc/leaf/config.kdl"
    $SUDO install -Dm644 contrib/nvidia/50-limit-free-buffer-pool-in-leaf.json "${DESTDIR}/etc/nvidia/nvidia-application-profiles-rc.d/50-limit-free-buffer-pool-in-leaf.json"

    STAGE_DIR="$(mktemp -d)"
    trap 'rm -rf "$STAGE_DIR"' EXIT
    target/release/leafctl completions bash > "${STAGE_DIR}/leafctl.bash"
    target/release/leafctl completions zsh > "${STAGE_DIR}/_leafctl"
    target/release/leafctl completions fish > "${STAGE_DIR}/leafctl.fish"
    $SUDO install -Dm644 "${STAGE_DIR}/leafctl.bash" "${DESTDIR}${PREFIX}/share/bash-completion/completions/leafctl"
    $SUDO install -Dm644 "${STAGE_DIR}/_leafctl" "${DESTDIR}${PREFIX}/share/zsh/site-functions/_leafctl"
    $SUDO install -Dm644 "${STAGE_DIR}/leafctl.fish" "${DESTDIR}${PREFIX}/share/fish/vendor_completions.d/leafctl.fish"

    target/release/leaf --generate-man "${STAGE_DIR}/man"
    target/release/leafctl man "${STAGE_DIR}/man"
    $SUDO install -Dm644 "${STAGE_DIR}/man/leaf.1" "${DESTDIR}${PREFIX}/share/man/man1/leaf.1"
    $SUDO install -Dm644 "${STAGE_DIR}/man/leafctl.1" "${DESTDIR}${PREFIX}/share/man/man1/leafctl.1"
    $SUDO install -Dm644 docs/man/leaf-config.5 "${DESTDIR}${PREFIX}/share/man/man5/leaf-config.5"

# Generate shell completions for `leafctl` into `target/release/completions/` (or a custom directory).
completions out_dir="target/release/completions":
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ ! -x target/release/leafctl ]]; then
        cargo build --release --bin leafctl
    fi
    mkdir -p "{{out_dir}}"
    target/release/leafctl completions bash > "{{out_dir}}/leafctl.bash"
    target/release/leafctl completions zsh > "{{out_dir}}/_leafctl"
    target/release/leafctl completions fish > "{{out_dir}}/leafctl.fish"

# Generate `leaf(1)`, `leafctl(1)`, and copy `leaf-config(5)` man pages into `target/release/man/` (or a custom directory).
manpages out_dir="target/release/man":
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ ! -x target/release/leaf || ! -x target/release/leafctl ]]; then
        cargo build --release --bin leaf --bin leafctl
    fi
    mkdir -p "{{out_dir}}"
    target/release/leaf --generate-man "{{out_dir}}"
    target/release/leafctl man "{{out_dir}}"
    cp docs/man/leaf-config.5 "{{out_dir}}/leaf-config.5"

# Build release binaries, generate shell completions, man pages, & third-party licenses, and package a `.deb` via `cargo-deb`.
package-deb:
    cargo build --release --bin leaf --bin leafctl
    just completions
    just manpages
    just licenses
    cargo deb -p leaf --no-build

# Save current layout+apps, exit running leaf, rebuild binaries, relaunch leaf, and restore.
dev-reload *args:
    #!/usr/bin/env bash
    set -euo pipefail
    LAYOUT_FILE="$(mktemp /tmp/leaf-dev-reload-XXXXXX.json)"
    trap 'rm -f "$LAYOUT_FILE"' EXIT

    LEAFCTL="target/debug/leafctl"
    if [[ ! -x "$LEAFCTL" ]]; then
        cargo build --bin leafctl
    fi

    # Locate the currently running leaf IPC socket if LEAF_SOCKET isn't explicitly set.
    OLD_SOCK="${LEAF_SOCKET:-}"
    if [[ -z "$OLD_SOCK" && -n "${XDG_RUNTIME_DIR:-}" && -n "${WAYLAND_DISPLAY:-}" ]]; then
        CANDIDATE="${XDG_RUNTIME_DIR}/leaf-${WAYLAND_DISPLAY}.sock"
        if [[ -S "$CANDIDATE" ]]; then
            OLD_SOCK="$CANDIDATE"
        fi
    fi
    if [[ -z "$OLD_SOCK" && -n "${XDG_RUNTIME_DIR:-}" ]]; then
        OLD_SOCK="$(ls -t "${XDG_RUNTIME_DIR}"/leaf-*.sock 2>/dev/null | head -n1 || true)"
    fi
    if [[ -z "$OLD_SOCK" ]]; then
        echo "error: could not locate running leaf IPC socket (set LEAF_SOCKET)" >&2
        exit 1
    fi

    echo "Saving layout from $OLD_SOCK -> $LAYOUT_FILE"
    "$LEAFCTL" --socket "$OLD_SOCK" layout save --all --with-apps > "$LAYOUT_FILE"

    echo "Exiting running leaf instance..."
    "$LEAFCTL" --socket "$OLD_SOCK" exit
    for _ in $(seq 1 50); do
        [[ ! -S "$OLD_SOCK" ]] && break
        sleep 0.1
    done

    echo "Building leaf and leafctl..."
    cargo build --bin leaf --bin leafctl

    RUNTIME_DIR="${XDG_RUNTIME_DIR:-$(dirname "$OLD_SOCK")}"
    BEFORE_SOCKS="$(ls "${RUNTIME_DIR}"/leaf-*.sock 2>/dev/null || true)"
    echo "Relaunching leaf {{args}}..."
    nohup target/debug/leaf {{args}} >/tmp/leaf-dev-reload.log 2>&1 &
    LEAF_PID=$!

    NEW_SOCK=""
    for _ in $(seq 1 100); do
        if ! kill -0 "$LEAF_PID" 2>/dev/null; then
            echo "error: leaf exited prematurely; check /tmp/leaf-dev-reload.log" >&2
            exit 1
        fi
        for sock in "${RUNTIME_DIR}"/leaf-*.sock; do
            [[ -S "$sock" ]] || continue
            if ! grep -Fxq "$sock" <<< "$BEFORE_SOCKS"; then
                NEW_SOCK="$sock"
                break 2
            fi
        done
        sleep 0.1
    done

    if [[ -z "$NEW_SOCK" ]]; then
        echo "error: timed out waiting for new leaf IPC socket" >&2
        exit 1
    fi

    echo "Restoring layout onto $NEW_SOCK..."
    target/debug/leafctl --socket "$NEW_SOCK" layout restore --file "$LAYOUT_FILE" --spawn --replace
    echo "dev-reload complete (pid=$LEAF_PID, socket=$NEW_SOCK)"
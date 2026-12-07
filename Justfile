set shell := ["bash", "-euo", "pipefail", "-c"]

default: presubmit

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

test:
    cargo test --workspace

presubmit: fmt-check clippy test

run-nested config="contrib/config.kdl":
    cargo run --bin leaf -- --config {{config}} --nested-mod alt 2>&1 | tee leaf.log

run:
    RUST_LOG=info cargo run --bin leaf -- --backend drm 2>&1 | tee leaf.log

PREFIX := env("PREFIX", "/usr/local")
DESTDIR := env("DESTDIR", "")

# Build release binaries and install `leaf`, `leafctl`, session integration files,
# default config, and shell completions. Respects `PREFIX` (default: `/usr/local`)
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
    $SUDO install -Dm644 contrib/leaf-portals.conf "${DESTDIR}/usr/share/xdg-desktop-portal/leaf-portals.conf"
    $SUDO install -Dm644 contrib/systemd/leaf-session.target "${DESTDIR}/usr/lib/systemd/user/leaf-session.target"
    $SUDO install -Dm644 contrib/config.kdl "${DESTDIR}/etc/leaf/config.kdl"

    COMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$COMP_DIR"' EXIT
    target/release/leafctl completions bash > "${COMP_DIR}/leafctl.bash"
    target/release/leafctl completions zsh > "${COMP_DIR}/_leafctl"
    target/release/leafctl completions fish > "${COMP_DIR}/leafctl.fish"
    $SUDO install -Dm644 "${COMP_DIR}/leafctl.bash" "${DESTDIR}${PREFIX}/share/bash-completion/completions/leafctl"
    $SUDO install -Dm644 "${COMP_DIR}/_leafctl" "${DESTDIR}${PREFIX}/share/zsh/site-functions/_leafctl"
    $SUDO install -Dm644 "${COMP_DIR}/leafctl.fish" "${DESTDIR}${PREFIX}/share/fish/vendor_completions.d/leafctl.fish"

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

# Build release binaries, generate shell completions, and package a Debian/Ubuntu `.deb` via `cargo-deb`.
package-deb:
    cargo build --release --bin leaf --bin leafctl
    just completions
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
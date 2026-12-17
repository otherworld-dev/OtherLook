#!/usr/bin/env bash
# Builds and tests OtherLook for Linux in Docker (scripts/linux/Dockerfile), with this repo
# mounted at /work. Works from Linux, macOS, or Git Bash on Windows (Docker Desktop).
#
#   scripts/linux/build.sh [build]   .deb and AppImage -> target/linux-bundles/
#   scripts/linux/build.sh test      cargo test --workspace, against a real Secret Service
#   scripts/linux/build.sh greenmail the GreenMail suite, against GreenMail on the host
#                                    (extra arguments go to the test binary, e.g. a name)
#   scripts/linux/build.sh shot      run the built app under Xvfb and screenshot it
#                                    -> .superpowers/shots/linux-first-run.png
#   scripts/linux/build.sh shell     a shell in the build container
#
# Cargo builds into target/linux (CARGO_TARGET_DIR), which is a Docker volume, as are
# node_modules and the cargo registry: the Windows build's target/ and node_modules/ are
# never touched, and the build doesn't crawl through a Windows bind mount.
set -euo pipefail

IMAGE=${OTHERLOOK_LINUX_IMAGE:-otherlook-linux}
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
cmd=${1:-build}
[ $# -gt 0 ] && shift

# ---------------------------------------------------------------- inside the container

in_keyring() {
    # A session bus with an unlocked gnome-keyring, so the keyring crate's Secret Service
    # backend (and so the real keychain path) works as on a desktop.
    dbus-run-session -- bash -c '
        printf "linux-test" | gnome-keyring-daemon --unlock --components=secrets >/dev/null
        "$@"' keyring "$@"
}

inside() {
    export CARGO_TARGET_DIR=/work/target/linux
    local what=$1
    shift
    case "$what" in
    build)
        npm ci --no-audit --no-fund
        npx tauri build --bundles deb,appimage
        out=/work/target/linux-bundles
        rm -rf "$out" && mkdir -p "$out"
        cp "$CARGO_TARGET_DIR"/release/bundle/deb/*.deb "$CARGO_TARGET_DIR"/release/bundle/appimage/*.AppImage "$out"/
        ls -l "$out"
        ;;
    test)
        [ -d dist ] || { npm ci --no-audit --no-fund && npm run build; }
        OTHERLOOK_TEST_KEYRING=1 in_keyring cargo test --workspace
        ;;
    greenmail)
        OTHERLOOK_TEST_IMAP=1 OTHERLOOK_TEST_HOST=${OTHERLOOK_TEST_HOST:-host.docker.internal} \
            cargo test -p otherlook-engine --test greenmail -- --include-ignored --test-threads=1 "$@"
        ;;
    shot)
        app=$CARGO_TARGET_DIR/release/otherlook
        [ -x "$app" ] || { echo "no $app: run build first" >&2; exit 1; }
        shots=/work/.superpowers/shots
        mkdir -p "$shots"
        rm -f /tmp/ol.db*
        Xvfb :99 -screen 0 1600x1000x24 -nolisten tcp &
        sleep 1
        export DISPLAY=:99 OTHERLOOK_DB=/tmp/ol.db
        # No GPU in the container: WebKitGTK falls back to software rendering.
        export WEBKIT_DISABLE_DMABUF_RENDERER=1 LIBGL_ALWAYS_SOFTWARE=1
        in_keyring bash -c "
            '$app' > /tmp/otherlook.out 2>&1 &
            sleep \${OTHERLOOK_SHOT_WAIT:-12}
            import -window root '$shots/linux-first-run.png'
            kill %1 || true"
        echo "--- app output"; cat /tmp/otherlook.out || true
        ls -l "$shots"/linux-*.png
        ;;
    shell)
        bash
        ;;
    *)
        echo "unknown command: $what" >&2
        exit 2
        ;;
    esac
}

if [ "${OTHERLOOK_IN_CONTAINER:-}" = 1 ]; then
    cd /work
    inside "$cmd" "$@"
    exit
fi

# ---------------------------------------------------------------- on the host

mount=$ROOT
if command -v cygpath >/dev/null 2>&1; then
    # Git Bash: hand Docker a Windows path and stop MSYS rewriting /work and friends.
    mount=$(cygpath -m "$ROOT")
    export MSYS_NO_PATHCONV=1
fi

docker build -t "$IMAGE" "$mount/scripts/linux"

tty=()
[ -t 0 ] && [ -t 1 ] && tty=(-it)
docker run --rm "${tty[@]}" \
    --add-host=host.docker.internal:host-gateway \
    -e OTHERLOOK_IN_CONTAINER=1 \
    -e OTHERLOOK_TEST_HOST -e OTHERLOOK_TEST_LOG -e OTHERLOOK_SHOT_WAIT \
    -v "$mount:/work" \
    -v otherlook-linux-target:/work/target/linux \
    -v otherlook-linux-node-modules:/work/node_modules \
    -v otherlook-linux-cargo-registry:/usr/local/cargo/registry \
    -w /work \
    "$IMAGE" bash scripts/linux/build.sh "$cmd" "$@"

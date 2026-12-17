# Linux build and test image for OtherLook: Tauri's Linux prerequisites, Rust stable and
# Node 22, plus what the tests and a headless run need (a Secret Service, Xvfb, fonts).
#
# Ubuntu 22.04 rather than something newer so the binaries need nothing past glibc 2.35:
# a .deb or AppImage built here runs on Ubuntu 22.04+, Debian 12+ and Fedora 36+.
#
#   docker build -t otherlook-linux scripts/linux
#
# scripts/linux/build.sh builds this image and runs everything in it.

ARG BASE=ubuntu:22.04
ARG RUST_IMAGE=rust:1
ARG NODE_IMAGE=node:22

FROM ${RUST_IMAGE} AS rust
FROM ${NODE_IMAGE} AS node

FROM ${BASE}

ENV DEBIAN_FRONTEND=noninteractive \
    LANG=C.UTF-8 \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/local/sbin:/usr/sbin:/sbin

# Tauri's Linux prerequisites; AppImage bundling (linuxdeploy) and xdg-open for the opener
# plugin; then a Secret Service for the keychain tests and a display, screenshot tool and
# fonts for a headless run.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential curl wget file patchelf pkg-config ca-certificates git \
        libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev \
        libxdo-dev libssl-dev libdbus-1-dev \
        desktop-file-utils squashfs-tools xdg-utils \
        dbus dbus-x11 gnome-keyring libsecret-tools xvfb x11-apps imagemagick \
        fonts-noto-core fonts-noto-color-emoji fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*

COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && rustup component add clippy \
    && rustc -V && cargo -V && node -v && npm -v

# linuxdeploy (the AppImage bundler) is itself an AppImage, and containers have no FUSE.
ENV APPIMAGE_EXTRACT_AND_RUN=1

WORKDIR /work

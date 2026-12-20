# Building and testing OtherLook

[Back to the README](../README.md)

## Layout

| Path | What |
| --- | --- |
| `crates/engine` | Rust library: SQLite store with FTS5 search, MIME parsing and sanitising, IMAP sync (IDLE, action replay), SMTP send, keychain secrets |
| `crates/mcp` | `otherlook-mcp`, a stdio MCP server over the same database (see its README) |
| `src-tauri` | The Tauri 2 app (desktop, and Android from `gen/android`): commands, composer windows, link handling |
| `ui` | Svelte 5 + TypeScript front end, with a phone layout under 700px; runs against a mock backend in a plain browser |

## Building

You need Rust (stable) and Node 20+; on Linux see [Building on Linux](#building-on-linux).

```
npm install
npm run tauri dev        # run the app
npm run tauri build      # release exe + installer (also builds and bundles otherlook-mcp)
npm run dev              # UI only, in a browser, against the mock backend
```

The release build lands in `target/release/otherlook.exe`, and the installer in
`target/release/bundle/nsis/`.

## Building on Linux

Linux builds are `.deb` and AppImage bundles (`src-tauri/tauri.linux.conf.json`). The
binaries need glibc 2.35 or later (Ubuntu 22.04+, Debian 12+, Fedora 36+) when built on
Ubuntu 22.04, as the Docker image does.

### Natively

On Debian or Ubuntu (22.04 or later), install Tauri's prerequisites, then Rust stable and
Node 22:

```
sudo apt install build-essential curl wget file patchelf pkg-config \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev \
  libxdo-dev libssl-dev libdbus-1-dev desktop-file-utils squashfs-tools xdg-utils
npm install
npm run tauri build      # target/release/bundle/deb/*.deb and appimage/*.AppImage
```

Passwords go to the Secret Service (gnome-keyring or KWallet), so the app needs one running,
as every desktop session has. The two tests that use the real keychain only run with
`OTHERLOOK_TEST_KEYRING=1`; on a box without a desktop session, start one first:

```
sudo apt install dbus-x11 gnome-keyring
dbus-run-session -- bash -c 'printf pw | gnome-keyring-daemon --unlock --components=secrets
  OTHERLOOK_TEST_KEYRING=1 cargo test --workspace'
```

### In Docker (from Windows, macOS or Linux)

`scripts/linux/Dockerfile` is an Ubuntu 22.04 image with everything above, plus Xvfb and
fonts for a headless run. `scripts/linux/build.sh` builds the image and runs the work in it
with the repo mounted (from Windows, run it in Git Bash with Docker Desktop):

```
scripts/linux/build.sh            # .deb and AppImage -> target/linux-bundles/
scripts/linux/build.sh test       # cargo test --workspace, keychain tests against gnome-keyring
scripts/linux/build.sh greenmail  # GreenMail suite against GreenMail on the host (see Tests)
scripts/linux/build.sh shot       # run the built app under Xvfb -> .superpowers/shots/linux-first-run.png
scripts/linux/build.sh shell      # a shell in the container
```

Cargo builds into `target/linux` there (a Docker volume, as are the container's
`node_modules` and cargo registry), so it never clashes with a Windows build in `target/`.
The integration tests take `OTHERLOOK_TEST_HOST` (default `localhost`); the container sets
it to `host.docker.internal`. `.github/workflows/linux.yml` does the same build and tests on
GitHub's Ubuntu 22.04 runners.

## Tests

```
cargo test --workspace
npm run check
```

The IMAP/SMTP integration tests run against GreenMail in Docker:

```
docker run -d --name otherlook-greenmail -p 3025:3025 -p 3143:3143 -p 3465:3465 -p 3993:3993 \
  -e GREENMAIL_OPTS="-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.auth.disabled" \
  greenmail/standalone:2.1.15
OTHERLOOK_TEST_IMAP=1 cargo test -p otherlook-engine --test greenmail -- --include-ignored --test-threads=1
```

The OAuth2 tests (`crates/engine/tests/oauth.rs`) use a mock provider and always run. With
`OTHERLOOK_TEST_DOVECOT=1` they also sign in to a Dovecot container whose oauth2 passdb checks
the mock's tokens, then sync and send through it; the header of that file has the
`docker run` line for `otherlook-dovecot-oauth`.

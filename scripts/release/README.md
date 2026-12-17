# Releasing OtherLook

These scripts build a signed Windows installer and the files the in-app updater reads. The
updater is tauri-plugin-updater: OtherLook asks the Otherworld Web Services update feed whether a
newer version exists, downloads the installer, checks its signature against the public key built into the
app and then, by default, installs it by itself (see "How updates install" below).

| File | What it does |
| --- | --- |
| `build.mjs` | Runs `tauri build` with the updater signing key, writes `latest.json` and, with `--publish`, uploads and publishes the release |
| `publish.mjs` | The Otherworld Web Services admin API calls `--publish` makes (upload, then publish) |
| `sign.mjs` | Windows code signing hook (`bundle.windows.signCommand`), a no-op until it is configured |
| `third-party-notices.mjs` | Regenerates `THIRD-PARTY-NOTICES.txt`, which ships in the installer |
| `about.toml`, `about.hbs` | cargo-about config and template used by the notices script |

## The updater key

The private key lives outside the repo at `%USERPROFILE%\.tauri\otherlook-updater.key`, with
its password in `otherlook-updater.key.password.txt` next to it. Both files are readable only
by your Windows account. The public key is in `src-tauri/tauri.conf.json`
(`plugins.updater.pubkey`).

Back both files up somewhere safe, such as a password manager. If the private key is lost,
installed copies can no longer be updated, as they only accept installers signed with it, and
everyone would have to reinstall by hand. Never commit either file or paste them anywhere.

For CI, set `TAURI_SIGNING_PRIVATE_KEY` (the contents of the key file) and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` as secrets. `build.mjs` uses those when they are set.

## Making a release

1. Bump the version in `src-tauri/tauri.conf.json` (`version`, which is the one the updater
   compares), `Cargo.toml` (`workspace.package.version`) and `package.json`.
2. If dependencies changed, run `node scripts/release/third-party-notices.mjs` and commit the
   new `THIRD-PARTY-NOTICES.txt`.
3. Set the code signing variables if you have a certificate (see the
   private code signing notes, and `sign.mjs`).
4. Build:

   ```
   node scripts/release/build.mjs --notes "Short summary of what changed"
   ```

   This writes `target/release/updates/latest.json` and
   `target/release/updates/<version>/OtherLook_<version>_x64-setup.exe`. Use `--notes-file`
   for longer notes and `--base-url` if the installers are hosted somewhere other than
   `https://api.otherworld.dev/downloads/otherlook`. Anything after `--` is passed to
   `tauri build`.

   The updater signature is only made here: `build.mjs` turns on
   `bundle.createUpdaterArtifacts` with `--config`. `tauri.conf.json` leaves it off, so an
   ordinary `npm run tauri build` still makes an installer without the private key.
5. Publish. Add `--publish` to the build to upload the installer to Otherworld Web Services and
   then publish the release:

   ```
   set OTHERWORLD_ADMIN_TOKEN=...
   node scripts/release/build.mjs --notes "Short summary" --publish --channel beta --rollout 25
   ```

   `--channel` is `stable` (the default) or `beta`; `--rollout` is the percentage of
   installs offered the release (1 to 100, default 100), which the feed decides from each
   copy's install id. The installer is uploaded first and the release is only published once
   every upload has succeeded, so no client is ever pointed at a file that is not there yet;
   a failed upload stops the script with nothing published.

   The admin token is read from `OTHERWORLD_ADMIN_TOKEN`, only ever sent in the
   `Authorization` header and never printed (it is masked in error messages). `--publish`
   refuses to start without it, and checks `--channel`, `--rollout` and `--base-url` before
   the build, so a typo can't fail it at the end. `OTHERWORLD_API_BASE` points it at another
   Otherworld Web Services instance (a test one, say); the downloads base follows it.

   After publishing, widen a staged rollout or pull a bad release from the "Desktop updates"
   section of the Otherworld Web Services admin page, or with its CLI
   (`npm run keys -- rollout|yank|unyank --app otherlook --version <v>`). A published version
   can't be published again; bump the version instead.

   `latest.json` is still written, for reference and for testing an update locally (below).
   Nothing needs uploading anywhere else: the old static feed on otherworld.dev is retired.

## How updates install

The `updates.mode` setting (File, Office Account, "Updates") decides what happens once an update
has been downloaded and its signature checked:

| Mode | What happens |
| --- | --- |
| `auto`, "Install automatically (recommended)", the default | On Windows the installer runs quietly (`/S`: no window, and no UAC prompt as the install is per user). It installs when the user closes OtherLook, without starting it again, or when OtherLook has been left idle, and then starts it again where the user was. File, Office Account shows a status line and "Restart now". Elsewhere it behaves as `ask`. |
| `ask`, "Download and ask me" | The infobar offers "Restart to update". |
| `off`, "Don't check" | No checks unless the user chooses Check for updates. |

Settings from before `updates.mode` only have `updates.auto`: `false` reads as `off`, anything
else as `auto`. The UI still writes `updates.auto` alongside the mode so an older build keeps
"Don't check".

An idle install needs all of these, checked every five minutes: no input to OtherLook, nor to the
Windows session (`GetLastInputInfo`), for 20 minutes; no composer, appointment, contact or task
editor, dialog, menu, File page or native file dialog open; nothing sending from the Outbox and no
Send Later message due in the next five minutes; and no install tried in the last day. The exact
rules are `idle_install`, `quit_install` and `manual_install` in `src-tauri/src/updates.rs`,
with a test for each condition.

People who never close OtherLook rarely leave it idle for 20 minutes either: they lock the PC
or let it sleep, and there is input the moment they come back. So on Windows a locked session
also counts as away. A hidden window of OtherLook's own, on its own thread (`session_win` in
`updates.rs`), registers for session changes (`WTSRegisterSessionNotification`,
`WM_WTSSESSION_CHANGE`) and gets the power broadcasts (`WM_POWERBROADCAST`, also registered
with `RegisterSuspendResumeNotification` for modern standby):

- Once the session has been locked for two minutes, the update installs, with every other
  check above still applying (in place of the 20 minutes without input, the session must have
  had no input for those two minutes). The idle watch keeps trying while the session stays
  locked, and OtherLook comes back just as after an idle install.
- An unlock cancels a lock install that hasn't started.
- Sleep and resume make any waiting lock timer stale, and an install of either kind waits until
  the session has been locked (or idle) for the full time since the last unlock or resume, so a
  timer that ran on through the sleep can't fire as the user starts typing. Windows normally
  locks on resume, so a resume that's still locked starts a fresh two-minute wait.
- After an unlock or a resume, if the last update check was more than four hours ago (a long
  sleep), the main window is asked to run one (`update-check-due`), 30 seconds later so the
  network is back.

The lock state itself is in the same pure decision (`InstallFacts::session_locked_for` and
`since_wake_secs`, with the event handling in `Session`), and tested there. Debug builds have
a command to simulate the events without locking the session; from the main window's devtools:

```js
__TAURI_INTERNALS__.invoke("debug_session_event", { event: "lock" })  // or "unlock", "suspend", "resume"
```

As a fallback, an update that has been waiting three days without installing (since
`updates.pendingSince`, kept per running version so a newer release doesn't restart the wait)
brings one infobar in automatic mode: "An OtherLook update is ready. Restart now to finish
installing it.", with "Restart now" (the same rules as File, Office Account, "Restart now") and
"Later". It comes back no sooner than three days after it was last shown, put off with "Later"
or closed (`updates.nudgedAt`; the rule is `nudge_due`).

To come back after an idle install (or "Restart now"), OtherLook saves where the user was (the
module, folder and calendar view, and whether the window was minimised) in the database, sets
`OTHERLOOK_UPDATE_RELAUNCH=1` in its environment and starts the installer, which inherits it.
`src-tauri/windows/hooks.nsh` (`NSIS_HOOK_POSTINSTALL`) then starts OtherLook with
`--restored-after-update`. The plugin's own restart (`/R`) is turned off: its installer arguments
are fixed when the update is checked, so it couldn't tell an install on quit from one that should
come back. A person running the installer by hand doesn't have the variable, so nothing extra
starts.

Each install OtherLook starts is recorded first (`updates.attempt`, with the release notes). On
the next start the new version shows a one-off "OtherLook was updated to ..." infobar with the
notes; if it is still the old version, the failure is logged once. Automatic installs wait a day
after any attempt. The download is held in memory and checked again before it is installed, so
a crash or kill part way through a download leaves nothing that could be installed.

## Hosting

Installers are served from
`https://api.otherworld.dev/downloads/otherlook/<version>/<file>`, and the update check is

```
GET https://api.otherworld.dev/v1/updates/otherlook/{{target}}/{{arch}}/{{current_version}}[?channel=beta]
X-Install-Id: <uuid>
```

which answers 200 with a Tauri dynamic manifest (`{version, notes, pub_date, url, signature}`)
or 204 when there is nothing newer. OtherLook fills in the placeholders, for example
`.../otherlook/windows/x86_64/0.1.0`.

The endpoint is set at run time in `src-tauri/src/updates.rs` (`FEED_URL`), so the channel
can be added; `plugins.updater.endpoints` in `src-tauri/tauri.conf.json` lists the same one and
a test keeps them in step. The old static feed on otherworld.dev, which 0.1.x listed second as
a fallback, is retired: it no longer answers, and 0.1.x copies reach the feed first anyway.

### Update channel and install id

The channel is the `updates.channel` setting (File, Office Account, "Update channel"):
`stable` adds nothing to the URL, `beta` adds `?channel=beta`.

Every check sends `X-Install-Id`, a random version 4 UUID made the first time a database checks
for updates and stored in its settings as `updates.installId`. It is kept per database rather
than per machine, like the keychain scope: the settings already live there, a throwaway
database picked with `OTHERLOOK_DB` gets its own id instead of reporting as the real copy, and
deleting the database resets it. It is never tied to an account or address, and the UI can't
change it.

## Testing an update locally

Debug builds read `OTHERLOOK_UPDATE_ENDPOINT`, which replaces both endpoints and may be plain
`http` (the beta channel still adds `channel=beta` to it). Release builds ignore it. To try the whole flow without touching the
installed copy, build both versions under a different name and identifier, so the test app has
its own window state, WebView data and single-instance lock, and point it at a temporary
database:

```
# test-config.json: {"productName": "OtherLook UpdateTest",
#                    "identifier": "dev.otherworld.otherlook.updatetest"}
# The "newer" release (version 0.1.99 in a second config file), with latest.json:
node scripts/release/build.mjs --base-url http://127.0.0.1:8765/releases --out <dir> -- --config newer-config.json
# The test client, a debug build of the current version:
npx tauri build --debug --no-bundle --config test-config.json
# Serve <dir> on 127.0.0.1:8765 with every /otherlook/updates/ path answering latest.json, then:
set OTHERLOOK_DB=%TEMP%\otherlook-updatetest\otherlook.db
set OTHERLOOK_UPDATE_ENDPOINT=http://127.0.0.1:8765/otherlook/updates/{{target}}/{{arch}}/{{current_version}}
target\debug\otherlook.exe
```

About 20 seconds after it starts, the log next to the test database
(`otherlook.log`) shows the update being found, downloaded and its signature verified, and the
infobar offers "Restart to update" (in `ask` mode; in `auto` mode File, Office Account says it
will install). Do not install it on a machine where OtherLook is installed: the installer closes
any running `otherlook.exe`, including the real one, and installs over the real copy. Set the
test database to `ask` or `off` (File, Office Account, "Updates") before you close the test
client, or closing it installs the update.

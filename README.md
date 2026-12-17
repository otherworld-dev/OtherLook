# OtherLook

Mail, calendar, contacts and tasks for the desktop, in the style of classic Outlook, with a
built-in MCP server so Claude can search, sort and draft your mail. It never sends; that stays
with you. From Otherworld Dev Ltd.

Milestone 1 is mail: IMAP and SMTP accounts, a full offline copy with instant search, the
classic Outlook layout, signatures, templates, rules for unwanted senders, and the MCP server.
Calendar, People and Tasks show their layout already and will sync with Nextcloud in later
milestones.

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
  greenmail/standalone
OTHERLOOK_TEST_IMAP=1 cargo test -p otherlook-engine --test greenmail -- --include-ignored --test-threads=1
```

The OAuth2 tests (`crates/engine/tests/oauth.rs`) use a mock provider and always run. With
`OTHERLOOK_TEST_DOVECOT=1` they also sign in to a Dovecot container whose oauth2 passdb checks
the mock's tokens, then sync and send through it; the header of that file has the
`docker run` line for `otherlook-dovecot-oauth`.

## Data

The mail database is kept at `%APPDATA%\OtherLook\otherlook.db` on Windows and
`~/.local/share/OtherLook/otherlook.db` on Linux. Set `OTHERLOOK_DB` to use a different one.
Messages over 200 KB are stored without their attachments at first (headers, text and small
inline pictures only); an attachment is downloaded, and the whole message kept, when it's
opened, saved or forwarded. Options → General → "Download full messages for offline use"
changes that. Gmail's All Mail (any folder marked `\All` or `\Flagged`) isn't downloaded
unless you right-click it and choose Download this folder, as it repeats your other folders.
Passwords are kept in the system keychain (Windows Credential Manager, or the Secret Service
on Linux), never in the database. Each database has its own keychain entries, so a test
database picked with `OTHERLOOK_DB` never touches the real one's passwords.

Update checks (Windows and Linux) go to `api.otherworld.dev` with the running version and an
`X-Install-Id` header: a random UUID made once per database and kept in its settings, never
tied to an account or address, used only to count installs and stage rollouts. File → Office
Account turns automatic checks off and picks the Stable or Beta channel.

## OtherLook Plus

OtherLook is free. OtherLook Plus (£2.50 a month or £24 a year, bought from File > OtherLook
Plus) adds settings sync, the Claude integration (`otherlook-mcp`) and more than three mail
accounts; advanced mail rules will follow. You paste the licence key once; it is kept in the keychain and
the same key covers settings sync.

The app checks the key with `api.otherworld.dev` (`GET /v1/otherlook/plus`) when it starts and
once a day, sending only the key. The answer is cached on this machine (the machine-local
`plus.state` setting, never synced), so OtherLook works offline: if the server can't be reached
the last answer stands, and an active key keeps working for 14 days past its last confirmed date.
If Plus lapses, nothing is removed: accounts you already have stay, and only adding another one
beyond three, the Claude tools and sync changes stop until it is renewed.

## Settings sync

Settings sync keeps your mail accounts and preferences the same on every machine you use, so a
new install needs one sign-in instead of every account being typed in again. It is off until
you turn it on in File > Office Account > Settings sync, and it is part of OtherLook Plus, run
by Otherworld Web Services: your Plus key covers it (an older sync-only licence key also works).

What syncs is the mail and Nextcloud accounts you tick (each account has its own "sync this
account" box, so no account is uploaded unless you tick it), including their passwords, plus
your signatures, templates, rules and settings. Mail, contacts, calendars and tasks are not
synced, as they already come from your mail servers and Nextcloud. Settings that only make sense
on one machine, such as window layout, folder pane widths and the last folder you had open,
stay on that machine. Gmail and Microsoft accounts sync their setup but not their sign-in
tokens, so those accounts ask for one sign-in on the new machine. When two machines change the
same thing, the newer change wins.

Everything is encrypted on your machine before it is sent, with a key made from your sync
passphrase, and the server cannot read what you sync. You also get a recovery key when
the space is created. Keep it somewhere safe, as it is the only way back in if you forget the
passphrase (recovering sets a new passphrase and signs your other machines out). Otherworld
Dev cannot reset either of them.

The server does know which licence key backs your space, and the licence carries the email
address of whoever bought it, so a space can be linked to that email. It also sees how many
items are stored, their sizes, when they were written, the names you gave your devices and the
IP addresses in its request logs. It never sees the contents, the names of settings or any
password.

If the licence lapses, you can still read and download your data for a while but changes are no
longer accepted, and OtherLook shows a warning with the date. The space and everything in it is
deleted 60 days after the lapse, and warning emails go to the licence email 30 and 7 days
before. Encrypted nightly backups can keep deleted data for up to 60 days more. You can delete
your space yourself at any time from the same place. Mail never depends on sync, so a lapse or an
unreachable server only pauses it.

## Microsoft 365 / Gmail accounts

Microsoft has turned off password sign-in for IMAP and SMTP on Exchange Online, which covers
Microsoft 365 work and university accounts as well as Outlook.com, and Gmail only allows it
with app passwords. For these accounts OtherLook signs in through the provider in your browser
(OAuth2, the authorization code flow with PKCE) and then uses the token it is given with
XOAUTH2 for both IMAP and SMTP. Your password never reaches OtherLook. The refresh token is
kept in the system keychain next to the other passwords, and the short-lived access tokens are
only held in memory and renewed a few minutes before they expire.

When you add an account whose address belongs to one of these providers (worked out from the
domain, its MX records, or an `autodiscover` record pointing at Exchange Online), the Add
Account dialog offers "Sign in with Microsoft" or "Sign in with Google" in place of the
password box. The browser opens on the provider's sign-in page and, once you have signed in,
lands on a page saying you can close the tab and return to OtherLook. If the provider later
withdraws the sign-in (a password change, or an administrator revoking it), the account stops
syncing with a message saying so, and Sign in again in Options > Accounts brings it back.

### Registering the sign-in apps

Every sign-in goes through an app registration of your own, as OtherLook does not ship one.
Each is free and only has to be done once. Paste the details into Options > Accounts >
Sign-in apps (the settings `oauth.microsoft.clientId`, `oauth.microsoft.tenant`,
`oauth.google.clientId` and `oauth.google.clientSecret`).

**Microsoft (Entra ID)**

1. Sign in to the Microsoft Entra admin center (entra.microsoft.com) and open App
   registrations, then New registration. A personal Microsoft account or a free developer
   tenant works for this; many universities do not let students register apps in their own
   directory.
2. For Supported account types choose "Accounts in any organizational directory and personal
   Microsoft accounts", so the app can be used with a university or work account that lives in
   another tenant.
3. Under Redirect URI choose the "Public client/native (mobile & desktop)" platform and enter
   `http://localhost`. OtherLook listens on a random port on 127.0.0.1 for the duration of the
   sign-in, and Microsoft accepts any port for a localhost redirect.
4. In API permissions, add the delegated permissions `IMAP.AccessAsUser.All` and `SMTP.Send`
   from Office 365 Exchange Online, and `offline_access` from Microsoft Graph.
5. Copy the Application (client) ID into the Microsoft client ID box. Leave the tenant empty
   (it then uses `common`) unless the app is registered for a single organisation.

Before relying on this for a university account it is worth checking two things with the
university. First, whether users may consent to a third-party app themselves; if not, the
sign-in page asks for an administrator's approval and IT have to approve the app once.
Second, whether IMAP and authenticated SMTP are enabled for student mailboxes, as some
organisations turn them off. In both cases the sign-in itself works but the mail servers
refuse the token, and OtherLook says so.

**Google**

1. In the Google Cloud console create a project, open APIs & Services and set up the OAuth
   consent screen with the scope `https://mail.google.com/`, adding yourself as a test user
   while the app is unverified.
2. Under Credentials, create an OAuth client ID with the application type "Desktop app".
3. Copy the client ID and client secret into the Google boxes. Google treats the secret of a
   desktop app as not confidential, so it is kept in the settings with the client ID.

## Android

OtherLook builds for Android from the same code: the Rust engine runs on the phone, and below
700px wide the UI switches to a phone layout (one pane at a time, a bottom tab bar for Mail,
Calendar, People and Tasks, Agenda and Day calendar views, and the composer full screen). The
desktop layout is unchanged above that width. The Android Studio project is generated by
`tauri android init` and kept in `src-tauri/gen/android`.

### Building

You need the Android SDK with an NDK, a JDK 17 or later, and the Rust Android targets:

```
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
```

Point the build at the SDK, NDK and JDK for the shell you build in, for example in Git Bash:

```
export ANDROID_HOME="$LOCALAPPDATA/Android/Sdk"
export NDK_HOME="$ANDROID_HOME/ndk/<version>"
export JAVA_HOME="C:/Program Files/Eclipse Adoptium/jdk-17..."   # or Android Studio's jbr
```

Then:

```
npm run android:build                         # debug APK for arm64 phones and x86_64 emulators
npm run android:build -- --target x86_64      # emulator only (quicker)
npm run android:build -- --release            # release APK, signed with the upload key if set up
npm run android:build -- --release --aab      # release App Bundle for Google Play
npx tauri android dev                         # run on a connected device or a running emulator
```

`android:build` (`scripts/android-build.mjs`) runs `tauri android build --apk`. On Windows
without Developer Mode the Tauri CLI can't symlink the Rust library into `jniLibs`, so the
script copies it there and runs Gradle itself. Debug builds leave out Rust debug info unless
you pass `--symbols` (with it the library is about 300 MB per ABI). The APK lands in
`src-tauri/gen/android/app/build/outputs/apk/<abi or universal>/debug/`.

To try it on the emulator against GreenMail (see Tests), add an account with the incoming
and outgoing server `10.0.2.2` (the emulator's name for your computer), IMAP port 3143, SMTP
port 3025 and security None.

### What's different on Android

- **Passwords.** Android has no keychain. Each password is encrypted with AES-256-GCM under a
  key generated in the Android Keystore (it can't be read out of the Keystore), and the
  encrypted copy is kept in `secrets.json` in the app's private storage. The account's entry
  name is bound in as associated data, so an encrypted password can't be moved onto another
  account. Nothing is stored in plain text. (`src-tauri/src/android_keystore.rs`,
  `FileSecrets` in `crates/engine/src/secrets.rs`.)
- **TLS.** There's no OpenSSL to link on Android, so IMAP, SMTP and Nextcloud connections use
  rustls. IMAP, Nextcloud and the Microsoft / Google sign-in are checked by Android's own
  certificate verifier (rustls-platform-verifier), which trusts the system certificate
  authorities and any the user installed on the phone, for a company or home server with its
  own CA. SMTP goes through lettre, which can't hand the check to Android, so it gets the same
  list of trusted CAs read from Android's `AndroidCAStore`. "Accept invalid certificates" is
  still there for a server nothing vouches for. Desktop builds still use the OS TLS stack.
- **Attachments.** Attach File, Save As and opening an attachment use Android's own document
  pickers: attaching reads the chosen document through the content resolver when the message
  is built (only documents picked in this session can be attached), Save As writes through the
  "create document" picker, and opening hands another app a read-only FileProvider link to a
  copy in the app's cache. Types that could run code (APKs among them) are never opened
  directly, as on desktop.
- **Notifications.** On first run Android 13 and later asks for permission to show
  notifications, after OtherLook says what they are for. New mail and reminders are left out
  while the app is on screen, and tapping one opens the message, or the appointment.
- **Checking for mail in the background.** While OtherLook is open it keeps an IDLE connection,
  so new mail shows straight away, and it syncs again when it comes back to the front (Android
  cuts a background app's connections). When it's closed, Android's WorkManager runs a check
  about every 15 minutes, the shortest period it allows, and only with a network: the Rust
  engine is opened without the rest of the app, each account's Inbox is synced on a connection
  of its own, new mail and due reminders become notifications, and the engine is closed again.
  Android decides the exact timing and stretches it in Doze and battery saver, so mail can be
  up to 15 minutes late, or more on an idle phone. Each check wakes the phone for a few seconds
  and uses a little data; Options > General > "Check for new mail in the background" turns it
  off (it's on by default). A server that refuses the password is left out of background checks
  until the app is next opened, so a wrong password isn't retried every 15 minutes.
- **Reminders** appear on time while OtherLook is on screen. Android freezes an app in the
  background, so OtherLook also books a one-off WorkManager job for the time of the next
  reminder; it runs the same check and posts the reminder then, or a little later if Android
  is holding jobs back (Doze). Reminders come whether or not the background mail check is on.
- **Data.** The database and `secrets.json` live in the app's private data folder.
- **One window.** The composer opens full screen over the main view instead of in its own
  window, and Android's Back button steps back through the panes (and asks to save a message
  you're writing).
- **Desktop only:** the single-instance lock, remembered window size and position, the
  WebView2 tweaks, and the bundled MCP server.

### Release builds

`npm run android:build -- --release --aab` makes the Play Store bundle and `--release` alone a
release APK, both signed with the upload key when one is set up (the key, Play Console and
the data safety answers are in the private release notes, kept outside the repo). Release builds are shrunk with R8.

### Status

Tried on the emulator (Android 16, x86_64) against GreenMail and the test Nextcloud: first-run
account setup, the password sealed through the Keystore and read back after a restart, IMAP
sync, reading, sending over SMTP, Back through the panes, the phone layout and the full-screen
composer; attaching two documents and sending them, opening the received picture in Photos and
saving it with Save As (the saved copy matched byte for byte), the notification permission
prompt, the background check posting a new-mail notification while the app was closed and
tapping it to open the message, a reminder notification opening its appointment, Android's
verifier refusing a self-signed certificate until "Accept invalid certificates" was ticked,
the Microsoft / Google MX lookup, and the signed release APK: account setup, sync, opening
an attachment, and the background check's notification opening its message.

Not done yet: a certificate authority installed by the user hasn't been tried end to end
(Android's verifier reads them from `AndroidCAStore`, which has them), push (IMAP NOTIFY or a
push service) instead of the 15-minute check, and an iOS build.

## Using it with Claude

The installer puts `otherlook-mcp.exe` next to `OtherLook.exe`. To register it with Claude Code:

```
claude mcp add otherlook --scope user -- "C:\Users\<you>\AppData\Local\OtherLook\otherlook-mcp.exe"
```

For Claude Desktop, and for the full list of tools, see `crates/mcp/README.md`. Claude's
changes go to OtherLook's local copy straight away, and the app syncs them to the server. If
the app is closed, they wait until it next opens.

## Licence

OtherLook is free software, released under the GNU Affero General Public License, version 3 or
(at your option) any later version. The full text is in `LICENSE`, and the licences of the
libraries it uses are in `THIRD-PARTY-NOTICES.txt`.

The OtherLook Plus key check and settings sync run on Otherworld Web Services, which is a
separate service and not part of this repository. The app only talks to it over the API
described above, and it keeps working as a mail, calendar, contacts and tasks client without it.

## Contributing

Issues and suggestions are welcome on GitHub. If you would like to send a pull request, please
open an issue first so the change can be discussed. Otherworld Dev Ltd also distributes its own
builds of OtherLook, so before a pull request is merged you will be asked to agree that your
change can be included in those builds as well as under the AGPL.

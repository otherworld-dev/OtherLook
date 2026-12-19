# Where OtherLook keeps its data

[Back to the README](../README.md)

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

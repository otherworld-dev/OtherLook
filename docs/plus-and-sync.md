# OtherLook Plus and settings sync

[Back to the README](../README.md)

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

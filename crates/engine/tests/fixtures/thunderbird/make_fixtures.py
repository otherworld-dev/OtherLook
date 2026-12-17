"""Write the fictional Thunderbird profiles used by the engine's import tests.

Run from the repository root (needs Python 3 and the `cryptography` package):

    python crates/engine/tests/fixtures/thunderbird/make_fixtures.py

It (re)writes four profile folders next to this script, each with key4.db, logins.json and
prefs.js:

- aes-nopw   PBES2 (PBKDF2-HMAC-SHA256 + AES-256-CBC) key store, no primary password, a
             32-byte master key and AES-256-CBC logins (the current Thunderbird layout).
- aes-pw     PBES2 key store protected by the primary password "fixture-primary", a 24-byte
             3DES master key and 3DES-CBC logins (the layout Thunderbird used for years).
- 3des-nopw  The older pbeWithSha1AndTripleDES-CBC key store, no primary password, a 24-byte
             master key and 3DES-CBC logins.
- greenmail  Like aes-nopw, but Alex's servers are localhost (IMAP 3143, SMTP 3025, no
             encryption) and his login is tbimport-alex@example.com, so the GreenMail
             end-to-end test can import it and reach the test server.

Every person, address, server and password here is fictional (Alex Example, Sam Sample,
example.com / example.org / example.test, fixture-pass-N). Salts, IVs, keys, GUIDs and
timestamps are fixed rather than random so the output only changes when this script does;
real key stores use random values.

The key store format is written from the NSS layout as documented by firepwd and
firefox_decrypt, independently of the Rust decryptor it tests.
"""

import base64
import hashlib
import hmac
import json
import os
import sqlite3

from cryptography.hazmat.decrepit.ciphers.algorithms import TripleDES
from cryptography.hazmat.primitives import padding
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

HERE = os.path.dirname(os.path.abspath(__file__))

OID_PBES2 = "1.2.840.113549.1.5.13"
OID_PBKDF2 = "1.2.840.113549.1.5.12"
OID_HMAC_SHA256 = "1.2.840.113549.2.9"
OID_AES256_CBC = "2.16.840.1.101.3.4.1.42"
OID_PBE_SHA1_3DES = "1.2.840.113549.1.12.5.1.3"
OID_DES_EDE3_CBC = "1.2.840.113549.3.7"

# The CKA_ID NSS gives the logins key; logins.json entries name it as their key id.
KEY_ID = bytes.fromhex("f8000000000000000000000000000001")
# Another key in the store that the logins do not use; the decryptor must not pick it.
DECOY_KEY_ID = bytes.fromhex("f8000000000000000000000000000002")


# --- DER ---------------------------------------------------------------------------------

def der(tag, body):
    n = len(body)
    if n < 0x80:
        length = bytes([n])
    else:
        raw = n.to_bytes((n.bit_length() + 7) // 8, "big")
        length = bytes([0x80 | len(raw)]) + raw
    return bytes([tag]) + length + body


def seq(*items):
    return der(0x30, b"".join(items))


def octets(data):
    return der(0x04, data)


def integer(n):
    raw = n.to_bytes(max(1, (n.bit_length() + 8) // 8), "big")
    return der(0x02, raw)


def oid(dotted):
    parts = [int(p) for p in dotted.split(".")]
    out = bytearray([parts[0] * 40 + parts[1]])
    for p in parts[2:]:
        chunk = [p & 0x7F]
        p >>= 7
        while p:
            chunk.append(0x80 | (p & 0x7F))
            p >>= 7
        out += bytes(reversed(chunk))
    return der(0x06, bytes(out))


# --- ciphers -----------------------------------------------------------------------------

def pad(data, block_bits):
    p = padding.PKCS7(block_bits).padder()
    return p.update(data) + p.finalize()


def aes_cbc(key, iv, plain):
    e = Cipher(algorithms.AES(key), modes.CBC(iv)).encryptor()
    return e.update(pad(plain, 128)) + e.finalize()


def des3_cbc(key, iv, plain):
    e = Cipher(TripleDES(key), modes.CBC(iv)).encryptor()
    return e.update(pad(plain, 64)) + e.finalize()


# --- NSS password-based encryption -------------------------------------------------------

def pbes2(global_salt, password, salt, iterations, iv14, plain):
    """PBKDF2-HMAC-SHA256 over SHA1(global salt + password), then AES-256-CBC. NSS stores a
    14-byte IV; the real IV is those bytes after 04 0e (an OCTET STRING header)."""
    k = hashlib.sha1(global_salt + password).digest()
    key = hashlib.pbkdf2_hmac("sha256", k, salt, iterations, dklen=32)
    ct = aes_cbc(key, b"\x04\x0e" + iv14, plain)
    params = seq(
        seq(oid(OID_PBKDF2),
            seq(octets(salt), integer(iterations), integer(32), seq(oid(OID_HMAC_SHA256)))),
        seq(oid(OID_AES256_CBC), octets(iv14)),
    )
    return seq(seq(oid(OID_PBES2), params), octets(ct))


def pbe_sha1_3des(global_salt, password, entry_salt, plain):
    """NSS's pbeWithSha1AndTripleDES-CBC key derivation (as in firepwd's decryptMoz3DES)."""
    hp = hashlib.sha1(global_salt + password).digest()
    pes = entry_salt + b"\x00" * (20 - len(entry_salt))
    chp = hashlib.sha1(hp + entry_salt).digest()
    k1 = hmac.new(chp, pes + entry_salt, hashlib.sha1).digest()
    tk = hmac.new(chp, pes, hashlib.sha1).digest()
    k2 = hmac.new(chp, tk + entry_salt, hashlib.sha1).digest()
    k = k1 + k2
    ct = des3_cbc(k[:24], k[32:40], plain)
    return seq(seq(oid(OID_PBE_SHA1_3DES), seq(octets(entry_salt), integer(1))), octets(ct))


def encrypt_login_field(master_key, cipher, iv, value):
    if cipher == "aes":
        ct = aes_cbc(master_key[:32], iv, value.encode())
        alg = OID_AES256_CBC
    else:
        ct = des3_cbc(master_key[:24], iv, value.encode())
        alg = OID_DES_EDE3_CBC
    blob = seq(octets(KEY_ID), seq(oid(alg), octets(iv)), octets(ct))
    return base64.b64encode(blob).decode()


# --- profiles ----------------------------------------------------------------------------

# (origin, username, password). Alex's second login comes first so a lookup that just takes
# the first entry for an origin gets the wrong one. The relay entry has no username, as
# Thunderbird saves for some outgoing servers.
LOGINS = [
    ("imap://imap.example.com", "alex.other@example.com", "fixture-pass-4"),
    ("imap://imap.example.com", "alex@example.com", "fixture-pass-1"),
    ("smtp://smtp.example.com", "alex@example.com", "fixture-pass-1"),
    ("imap://mail.example.org", "sam@example.org", "fixture-pass-2"),
    ("smtp://mail.example.org", "sam.smtp@example.org", "fixture-pass-3"),
    ("smtp://relay.example.test", "", "fixture-pass-5"),
    # An outgoing relay with its own fixed user name (an API key as the password, say). No
    # account uses it in prefs.js; tests point Sam's outgoing server at it.
    ("smtp://smtp.example.net", "relay", "fixture-pass-6"),
]

PREFS = """// Mozilla User Preferences
// Fictional Thunderbird profile for OtherLook's import tests (see make_fixtures.py).

user_pref("mail.account.account1.identities", "id1");
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account2.identities", "id2");
user_pref("mail.account.account2.server", "server2");
user_pref("mail.account.account3.server", "server3");
user_pref("mail.accountmanager.accounts", "account1,account2,account3");
user_pref("mail.accountmanager.defaultaccount", "account1");
user_pref("mail.accountmanager.localfoldersserver", "server3");
user_pref("mail.identity.id1.fullName", "Alex Example");
user_pref("mail.identity.id1.htmlSigFormat", true);
user_pref("mail.identity.id1.htmlSigText", "<p>Alex Example<br>Example Ltd (fictional)</p>");
user_pref("mail.identity.id1.smtpServer", "smtp1");
user_pref("mail.identity.id1.useremail", "alex@example.com");
user_pref("mail.identity.id2.fullName", "Sam Sample");
user_pref("mail.identity.id2.smtpServer", "smtp2");
user_pref("mail.identity.id2.useremail", "sam@example.org");
user_pref("mail.server.server1.authMethod", 3);
user_pref("mail.server.server1.hostname", "imap.example.com");
user_pref("mail.server.server1.name", "alex@example.com");
user_pref("mail.server.server1.port", 993);
user_pref("mail.server.server1.socketType", 3);
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server1.userName", "alex@example.com");
user_pref("mail.server.server2.authMethod", 3);
user_pref("mail.server.server2.hostname", "mail.example.org");
user_pref("mail.server.server2.name", "sam@example.org");
user_pref("mail.server.server2.port", 143);
user_pref("mail.server.server2.socketType", 2);
user_pref("mail.server.server2.type", "imap");
user_pref("mail.server.server2.userName", "sam@example.org");
user_pref("mail.server.server3.hostname", "Local Folders");
user_pref("mail.server.server3.name", "Local Folders");
user_pref("mail.server.server3.type", "none");
user_pref("mail.server.server3.userName", "nobody");
user_pref("mail.smtp.defaultserver", "smtp1");
user_pref("mail.smtpserver.smtp1.authMethod", 3);
user_pref("mail.smtpserver.smtp1.hostname", "smtp.example.com");
user_pref("mail.smtpserver.smtp1.port", 465);
user_pref("mail.smtpserver.smtp1.try_ssl", 3);
user_pref("mail.smtpserver.smtp1.username", "alex@example.com");
user_pref("mail.smtpserver.smtp2.authMethod", 3);
user_pref("mail.smtpserver.smtp2.hostname", "mail.example.org");
user_pref("mail.smtpserver.smtp2.port", 587);
user_pref("mail.smtpserver.smtp2.try_ssl", 2);
user_pref("mail.smtpserver.smtp2.username", "sam.smtp@example.org");
user_pref("mail.smtpservers", "smtp1,smtp2");
"""


# The greenmail profile: Alex's logins and servers pointed at the local test server.
GREENMAIL_LOGINS = [
    ("imap://localhost", "tbimport-alex@example.com", "fixture-pass-1"),
    ("smtp://localhost", "tbimport-alex@example.com", "fixture-pass-1"),
]

GREENMAIL_PREFS = (
    PREFS
    .replace('server1.hostname", "imap.example.com"', 'server1.hostname", "localhost"')
    .replace('server1.port", 993', 'server1.port", 3143')
    .replace('server1.socketType", 3', 'server1.socketType", 0')
    .replace('server1.userName", "alex@example.com"', 'server1.userName", "tbimport-alex@example.com"')
    .replace('smtp1.hostname", "smtp.example.com"', 'smtp1.hostname", "localhost"')
    .replace('smtp1.port", 465', 'smtp1.port", 3025')
    .replace('smtp1.try_ssl", 3', 'smtp1.try_ssl", 0')
    .replace('smtp1.username", "alex@example.com"', 'smtp1.username", "tbimport-alex@example.com"')
)


def write_key4(path, global_salt, password, store, master_key, decoy_key, salts):
    """store: "pbes2" or "3des". salts: per-blob salt/IV material (fixed for the fixtures)."""
    for suffix in ("", "-wal", "-shm", "-journal"):
        if os.path.exists(path + suffix):
            os.remove(path + suffix)

    def protect(plain, n):
        if store == "pbes2":
            return pbes2(global_salt, password, salts[n][:32], 10000, salts[n][32:46], plain)
        return pbe_sha1_3des(global_salt, password, salts[n][:20], plain)

    db = sqlite3.connect(path)
    db.execute("CREATE TABLE metaData (id PRIMARY KEY UNIQUE ON CONFLICT REPLACE, item1, item2)")
    db.execute("CREATE TABLE nssPrivate (id PRIMARY KEY UNIQUE ON CONFLICT ABORT, "
               "a0, a3, a11, a102)")
    db.execute("CREATE TABLE nssPublic (id PRIMARY KEY UNIQUE ON CONFLICT ABORT, "
               "a0, a3, a11, a102)")
    db.execute("INSERT INTO metaData VALUES ('Version', 1, NULL)")
    db.execute("INSERT INTO metaData VALUES ('password', ?, ?)",
               (global_salt, protect(b"password-check", 0)))
    # CKA_CLASS 4 = CKO_SECRET_KEY. The decoy row comes first.
    db.execute("INSERT INTO nssPrivate VALUES (1, ?, 'decoy', ?, ?)",
               ((4).to_bytes(4, "big"), protect(decoy_key, 1), DECOY_KEY_ID))
    db.execute("INSERT INTO nssPrivate VALUES (2, ?, 'logins', ?, ?)",
               ((4).to_bytes(4, "big"), protect(master_key, 2), KEY_ID))
    db.commit()
    db.close()


def write_profile(name, password, store, key_len, login_cipher, seed, logins=LOGINS, prefs=PREFS):
    folder = os.path.join(HERE, name)
    os.makedirs(folder, exist_ok=True)

    def fixed(label, n):
        """Deterministic bytes standing in for random ones."""
        out = b""
        i = 0
        while len(out) < n:
            out += hashlib.sha256(f"{seed}:{label}:{i}".encode()).digest()
            i += 1
        return out[:n]

    global_salt = fixed("global-salt", 20)
    master_key = fixed("master-key", key_len)
    decoy_key = fixed("decoy-key", key_len)
    salts = [fixed(f"salt-{n}", 46) for n in range(3)]
    write_key4(os.path.join(folder, "key4.db"), global_salt, password.encode(), store,
               master_key, decoy_key, salts)

    iv_len = 16 if login_cipher == "aes" else 8
    entries = []
    for i, (origin, user, secret) in enumerate(logins, start=1):
        entries.append({
            "id": i,
            "hostname": origin,
            "httpRealm": origin,
            "formSubmitURL": None,
            "usernameField": "",
            "passwordField": "",
            "encryptedUsername": encrypt_login_field(
                master_key, login_cipher, fixed(f"user-iv-{i}", iv_len), user),
            "encryptedPassword": encrypt_login_field(
                master_key, login_cipher, fixed(f"pass-iv-{i}", iv_len), secret),
            "guid": "{%s}" % fixed(f"guid-{i}", 16).hex(),
            "encType": 1,
            "timeCreated": 1767225600000 + i,
            "timeLastUsed": 1767225600000 + i,
            "timePasswordChanged": 1767225600000 + i,
            "timesUsed": 1,
        })
    store_json = {
        "nextId": len(entries) + 1,
        "logins": entries,
        "potentiallyVulnerablePasswords": [],
        "dismissedBreachAlertsByLoginGUID": {},
        "version": 3,
    }
    with open(os.path.join(folder, "logins.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(store_json, f, indent=2)
        f.write("\n")
    with open(os.path.join(folder, "prefs.js"), "w", encoding="utf-8", newline="\n") as f:
        f.write(prefs)
    print(f"wrote {folder}")


def main():
    write_profile("aes-nopw", "", "pbes2", 32, "aes", "aes-nopw")
    write_profile("aes-pw", "fixture-primary", "pbes2", 24, "3des", "aes-pw")
    write_profile("3des-nopw", "", "3des", 24, "3des", "3des-nopw")
    write_profile("greenmail", "", "pbes2", 32, "aes", "greenmail", GREENMAIL_LOGINS, GREENMAIL_PREFS)


if __name__ == "__main__":
    main()
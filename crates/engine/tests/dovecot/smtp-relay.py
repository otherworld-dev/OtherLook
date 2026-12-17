"""Minimal SMTP relay for the otherlook-smtp test container (see tests/dovecot.rs).

Dovecot's submission service (port 31587) relays every accepted message here; this hands it
back to Dovecot over LMTP, so mail sent through submission lands in the recipient's INBOX.
Standard library only (smtpd is gone from Python 3.12+). Not for anything but tests: no
auth, no queue, every recipient is delivered to Dovecot.
"""

import asyncio
import os
import smtplib

LISTEN_PORT = int(os.environ.get("RELAY_PORT", "2525"))
LMTP_HOST = os.environ.get("LMTP_HOST", "otherlook-dovecot")
LMTP_PORT = int(os.environ.get("LMTP_PORT", "31025"))


def deliver(sender, rcpts, data):
    with smtplib.LMTP(LMTP_HOST, LMTP_PORT) as lmtp:
        refused = lmtp.sendmail(sender, rcpts, data)
    if refused:
        raise RuntimeError(f"LMTP refused {refused}")


async def session(reader, writer):
    async def reply(line):
        writer.write(line.encode() + b"\r\n")
        await writer.drain()

    sender, rcpts = None, []
    await reply("220 otherlook-smtp ESMTP test relay")
    while True:
        raw = await reader.readline()
        if not raw:
            break
        line = raw.decode("utf-8", "replace").rstrip("\r\n")
        verb = line.split(" ", 1)[0].upper()
        if verb in ("EHLO", "HELO"):
            await reply("250-otherlook-smtp\r\n250-8BITMIME\r\n250 SIZE 52428800" if verb == "EHLO" else "250 otherlook-smtp")
        elif verb == "MAIL":
            sender, rcpts = line.split(":", 1)[1].strip().split(" ")[0].strip("<>"), []
            await reply("250 OK")
        elif verb == "RCPT":
            rcpts.append(line.split(":", 1)[1].strip().split(" ")[0].strip("<>"))
            await reply("250 OK")
        elif verb == "DATA":
            await reply("354 End data with <CR><LF>.<CR><LF>")
            chunks = []
            while True:
                l = await reader.readline()
                if not l or l in (b".\r\n", b".\n"):
                    break
                chunks.append(l[1:] if l.startswith(b"..") else l)
            try:
                await asyncio.get_running_loop().run_in_executor(None, deliver, sender or "", rcpts, b"".join(chunks))
                await reply("250 OK delivered")
            except Exception as e:  # noqa: BLE001 - report anything to the client
                print("delivery failed:", e, flush=True)
                await reply(f"451 delivery failed: {e}")
            sender, rcpts = None, []
        elif verb == "RSET":
            sender, rcpts = None, []
            await reply("250 OK")
        elif verb == "NOOP":
            await reply("250 OK")
        elif verb == "QUIT":
            await reply("221 Bye")
            break
        else:
            await reply("502 Command not implemented")
    writer.close()


async def main():
    server = await asyncio.start_server(session, "0.0.0.0", LISTEN_PORT)
    print(f"relaying :{LISTEN_PORT} -> lmtp {LMTP_HOST}:{LMTP_PORT}", flush=True)
    async with server:
        await server.serve_forever()


asyncio.run(main())

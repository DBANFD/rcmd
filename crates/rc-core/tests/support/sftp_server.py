"""A throwaway SFTP server for the rc-core integration tests.

Usage: sftp_server.py PORT WORK_DIR

Serves WORK_DIR/root to the user "tester". Accepts the password
"secret-pass", or the client key it writes to WORK_DIR/client/id_rsa
(OpenSSH format) and WORK_DIR/client/id_rsa_pem (PEM format).
Also writes WORK_DIR/other_host_key.pub, a key the server does NOT use,
for the "host key changed" test. Prints READY when it is listening.
"""
import asyncio
import os
import sys

import asyncssh

PORT = int(sys.argv[1])
WORK = sys.argv[2]
ROOT = os.path.join(WORK, "root")
PASSWORD = "secret-pass"


class Server(asyncssh.SSHServer):
    def begin_auth(self, username):
        return True

    def password_auth_supported(self):
        return True

    def validate_password(self, username, password):
        return username == "tester" and password == PASSWORD

    def public_key_auth_supported(self):
        return True

    def validate_public_key(self, username, key):
        return username == "tester" and key.export_public_key() == CLIENT_PUBLIC


async def main():
    global CLIENT_PUBLIC
    os.makedirs(ROOT, exist_ok=True)
    os.makedirs(os.path.join(WORK, "client"), exist_ok=True)
    host_key = asyncssh.generate_private_key("ssh-rsa", key_size=3072)
    other = asyncssh.generate_private_key("ssh-rsa", key_size=3072)
    client = asyncssh.generate_private_key("ssh-rsa", key_size=3072)
    CLIENT_PUBLIC = client.export_public_key()
    with open(os.path.join(WORK, "client", "id_rsa"), "wb") as f:
        f.write(client.export_private_key("openssh"))
    # The same key in the older PEM form, which every SSH library reads.
    with open(os.path.join(WORK, "client", "id_rsa_pem"), "wb") as f:
        f.write(client.export_private_key("pkcs1-pem"))
    with open(os.path.join(WORK, "other_host_key.pub"), "wb") as f:
        f.write(other.export_public_key())
    await asyncssh.listen(
        "127.0.0.1",
        PORT,
        server_host_keys=[host_key],
        server_factory=Server,
        sftp_factory=lambda chan: asyncssh.SFTPServer(chan, chroot=ROOT),
    )
    print("READY", flush=True)
    await asyncio.Event().wait()


asyncio.run(main())

"""A throwaway FTP and FTPS server for the rc-core integration tests.

Usage: ftp_server.py PORT WORK_DIR

Serves WORK_DIR/ftproot to the user "tester" with password "secret-pass":
plain FTP on PORT, and FTP that insists on TLS on PORT+1. The TLS
certificate is for "localhost" and signed by a test authority whose
certificate is written to WORK_DIR/ca.pem. Prints READY when listening.
"""
import datetime
import os
import sys

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID
from pyftpdlib.authorizers import DummyAuthorizer
from pyftpdlib.handlers import FTPHandler, TLS_FTPHandler
from pyftpdlib.servers import FTPServer

PORT = int(sys.argv[1])
WORK = sys.argv[2]
ROOT = os.path.join(WORK, "ftproot")
os.makedirs(ROOT, exist_ok=True)


def make_certificates():
    now = datetime.datetime.now(datetime.timezone.utc)
    ca_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    ca_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "rcmd test authority")])
    ca = (
        x509.CertificateBuilder()
        .subject_name(ca_name)
        .issuer_name(ca_name)
        .public_key(ca_key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=30))
        .add_extension(x509.BasicConstraints(ca=True, path_length=None), critical=True)
        .add_extension(
            x509.KeyUsage(True, False, False, False, False, True, True, False, False), critical=True
        )
        .sign(ca_key, hashes.SHA256())
    )
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    cert = (
        x509.CertificateBuilder()
        .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "localhost")]))
        .issuer_name(ca_name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - datetime.timedelta(days=1))
        .not_valid_after(now + datetime.timedelta(days=30))
        .add_extension(
            # Only the name, so a visit by address shows up as a mismatch.
            x509.SubjectAlternativeName([x509.DNSName("localhost")]),
            critical=False,
        )
        .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
        .add_extension(x509.ExtendedKeyUsage([x509.oid.ExtendedKeyUsageOID.SERVER_AUTH]), critical=False)
        .sign(ca_key, hashes.SHA256())
    )
    pem = serialization.Encoding.PEM
    with open(os.path.join(WORK, "ca.pem"), "wb") as f:
        f.write(ca.public_bytes(pem))
    server_pem = os.path.join(WORK, "server.pem")
    with open(server_pem, "wb") as f:
        f.write(cert.public_bytes(pem))
        f.write(
            key.private_bytes(pem, serialization.PrivateFormat.TraditionalOpenSSL, serialization.NoEncryption())
        )
    return server_pem


def authorizer():
    users = DummyAuthorizer()
    users.add_user("tester", "secret-pass", ROOT, perm="elradfmwMT")
    return users


class Plain(FTPHandler):
    pass


class Secure(TLS_FTPHandler):
    pass


Plain.authorizer = authorizer()
Secure.authorizer = authorizer()
Secure.certfile = make_certificates()
Secure.tls_control_required = True
Secure.tls_data_required = True

plain = FTPServer(("127.0.0.1", PORT), Plain)
secure = FTPServer(("127.0.0.1", PORT + 1), Secure)
print("READY", flush=True)
# Both servers live in the same event loop, so one call serves both.
plain.serve_forever()

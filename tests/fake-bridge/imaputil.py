"""Shared helpers for seed.py / inspect.py: STARTTLS connect (cert not verified: self-signed),
IMAP modified UTF-7 encode/decode, LIST parsing. Run with python3 -I."""
import imaplib
import os
import re
import ssl
import base64


def connect():
    host = os.environ.get("FAKE_BRIDGE_HOST", "127.0.0.1")
    port = int(os.environ.get("FAKE_BRIDGE_PORT", "11143"))
    user = os.environ.get("FAKE_BRIDGE_USER", "sorter-test@example.com")
    pw = os.environ.get("FAKE_BRIDGE_PASSWORD", "fake-bridge-password-123")
    ctx = ssl.create_default_context()
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    m = imaplib.IMAP4(host, port, timeout=30)
    m.starttls(ssl_context=ctx)
    m.login(user, pw)
    return m


def mutf7_encode(s):
    out, buf = [], []

    def flush():
        if buf:
            b = "".join(buf).encode("utf-16-be")
            out.append("&" + base64.b64encode(b).decode().rstrip("=").replace("/", ",") + "-")
            buf.clear()

    for ch in s:
        if 0x20 <= ord(ch) <= 0x7E:
            flush()
            out.append("&-" if ch == "&" else ch)
        else:
            buf.append(ch)
    flush()
    return "".join(out)


def mutf7_decode(s):
    def rep(mo):
        t = mo.group(1)
        if t == "":
            return "&"
        t = t.replace(",", "/")
        t += "=" * (-len(t) % 4)
        return base64.b64decode(t).decode("utf-16-be")

    return re.sub(r"&([^-]*)-", rep, s)


def quote(name):
    return '"' + name.replace("\\", "\\\\").replace('"', '\\"') + '"'


_LIST_RE = re.compile(r'^\((?P<attrs>[^)]*)\) (?:"(?P<sep>[^"]*)"|NIL) (?P<name>.+)$')


def list_mailboxes(m):
    """Return [(raw_name, friendly_name, attrs_set)] from LIST "" "*"."""
    typ, data = m.list('""', '"*"')
    res = []
    for d in data:
        if d is None:
            continue
        if isinstance(d, tuple):  # literal name
            d = d[0].decode() + d[1].decode()
        line = d.decode() if isinstance(d, bytes) else d
        mo = _LIST_RE.match(line)
        if not mo:
            continue
        name = mo.group("name")
        if name.startswith('"') and name.endswith('"'):
            name = name[1:-1].replace('\\"', '"').replace("\\\\", "\\")
        attrs = set(mo.group("attrs").split())
        res.append((name, mutf7_decode(name), attrs))
    return res

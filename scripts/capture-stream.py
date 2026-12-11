#!/usr/bin/env python3
"""Capture the terminal streams in testdata/ from a live Rex server (stdlib only).

For each fixture: create a throwaway session, set a plain `$ ` prompt and
clear the screen (so no user or host name is recorded), run the setup
commands, then open the block's data stream, run the follow-up commands, and
save the raw bytes: the snapshot the stream starts with, then live output.
The session is destroyed afterwards.

Usage: capture-stream.py <unix-socket> <out-dir>
(forward the server's socket first, as scripts/gui-smoke/run.sh does)
"""
import base64, json, os, socket, struct, sys, time

SOCK, OUT = sys.argv[1], sys.argv[2]


class WS:
    def __init__(self, path, subprotocol):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.connect(SOCK)
        key = base64.b64encode(os.urandom(16)).decode()
        req = (f"GET {path} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\n"
               f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
               f"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {subprotocol}\r\n\r\n")
        self.s.sendall(req.encode())
        self.buf = b""
        while b"\r\n\r\n" not in self.buf:
            self.buf += self.s.recv(4096)
        head, self.buf = self.buf.split(b"\r\n\r\n", 1)
        print("HANDSHAKE:", head.decode().splitlines()[0], file=sys.stderr)
        if b" 101 " not in head.split(b"\r\n")[0]:
            raise SystemExit(head.decode())

    def _read(self, n):
        while len(self.buf) < n:
            c = self.s.recv(65536)
            if not c:
                raise EOFError
            self.buf += c
        d, self.buf = self.buf[:n], self.buf[n:]
        return d

    def send(self, data, opcode):
        if isinstance(data, str):
            data = data.encode()
        hdr = bytes([0x80 | opcode])
        n = len(data)
        if n < 126:
            hdr += bytes([0x80 | n])
        elif n < 65536:
            hdr += bytes([0x80 | 126]) + struct.pack(">H", n)
        else:
            hdr += bytes([0x80 | 127]) + struct.pack(">Q", n)
        mask = os.urandom(4)
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def recv(self, timeout=None):
        """Return (opcode, payload) of one complete message, or None on timeout."""
        self.s.settimeout(timeout)
        msg, op0 = b"", None
        try:
            while True:
                b0, b1 = self._read(2)
                op, n = b0 & 0x0F, b1 & 0x7F
                if n == 126:
                    n = struct.unpack(">H", self._read(2))[0]
                elif n == 127:
                    n = struct.unpack(">Q", self._read(8))[0]
                payload = self._read(n)
                if op == 0x9:
                    self.send(payload, 0xA)
                    continue
                if op == 0x8:
                    return (8, payload)
                if op != 0:
                    op0 = op
                msg += payload
                if b0 & 0x80:
                    return (op0, msg)
        except socket.timeout:
            return None
        finally:
            self.s.settimeout(None)


ctl = WS("/api/control", "rex.control.v1")
ctl.send(json.dumps({"type": "hello", "api_revision": 31,
                     "client": {"kind": "other", "platform": "linux", "name": "rexc-capture", "version": "0.0.0"}}), 1)
welcome = json.loads(ctl.recv(5)[1])
welcome.get("client", {}).pop("reconnect_token", None)
print("WELCOME:", json.dumps(welcome), file=sys.stderr)

events = []
nid = 0


def call(method, payload=None):
    global nid
    nid += 1
    rid = str(nid)
    m = {"type": "request", "id": rid, "method": method}
    if payload is not None:
        m["payload"] = payload
    ctl.send(json.dumps(m), 1)
    while True:
        op, data = ctl.recv(15)
        msg = json.loads(data)
        if msg.get("type") == "response" and msg.get("id") == rid:
            return msg
        events.append(msg)


PLAIN = "PS1='$ '; PROMPT='$ '; clear\n"

FIXTURES = {
    # A fresh shell: a prompt and nothing else.
    "stream-empty.bin": ([PLAIN], []),
    # Scrollback, styles and wide text in the snapshot, then live output.
    "stream-scrollback.bin": (
        [PLAIN, "seq 1 300; printf '\\033[32mgreen\\033[0m \u65e5\u672c\u8a9e \U0001F600 wide\\n'\n"],
        ["printf 'hello-\\033[31mred\\033[0m\\n'\n"],
    ),
}


def write(sid, bid, text):
    call("com.superlogical.terminal.write", {"session_id": sid, "block_id": bid, "args": {"data": text}})


def capture(setup, follow):
    r = call("session.create", {"label": "rexc-capture", "initial_windows": [
        {"layout": {"block": {"flavor": "com.superlogical.terminal.shell"}}}]})
    sid = r["payload"]["session_id"]
    bid = r["payload"]["initial_windows"][0]["block_ids"][0]
    try:
        call("session.attach", {"session_id": sid})
        time.sleep(1.5)  # let the shell start before typing
        for text in setup:
            write(sid, bid, text)
            time.sleep(1.0)
        r = call("data.connect", {"session_id": sid, "block_id": bid,
                                  "data_ref_id": "terminal", "subprotocol": "rex.data.terminal.v1"})
        ticket = r["payload"]["ticket"]
        data = WS("/api/data", "rex.data.terminal.v1")
        data.send(b"\x01" + base64.urlsafe_b64decode(ticket + "=" * (-len(ticket) % 4)), 2)
        data.recv(5)  # welcome
        stream = bytearray()

        def drain(sec):
            end = time.time() + sec
            while time.time() < end:
                m = data.recv(max(0.05, end - time.time()))
                if m is None or m[0] == 8:
                    break
                stream.extend(m[1])

        drain(1.5)
        for text in follow:
            write(sid, bid, text)
            drain(1.5)
        data.send(struct.pack(">H", 1000), 8)
        return bytes(stream)
    finally:
        call("session.destroy", {"session_id": sid})


try:
    for name, (setup, follow) in FIXTURES.items():
        stream = capture(setup, follow)
        open(os.path.join(OUT, name), "wb").write(stream)
        print(f"{name}: {len(stream)} bytes", file=sys.stderr)
finally:
    ctl.send(struct.pack(">H", 1000), 8)

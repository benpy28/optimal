#!/usr/bin/env python3
"""Sets up Optimal's anti-rollback NV indexes on a swtpm, for the boot tests.

A second, independent encoder of the TPM commands (the loader's are in
core/src/tpmnv.rs): it talks raw TPM 2.0 commands to a swtpm started with
`--server type=unixio,path=<sock> --flags not-need-init,startup-clear`.
Owner authorisation is the empty password a fresh swtpm has.

  tpm-nv.py <sock> <op>...
    raise <n>        define a scratch orderly counter, increment it n times
                     and undefine it: the TPM keeps the highest value any
                     counter had, so the next counter starts above n (the
                     "pre-incremented to 10^6" machine)
    counter [attrs]  define the anti-rollback counter and increment it once
    base <k> [nolock] [attrs]
                     define the base, write counter - k (k may be negative,
                     giving a counter below its base) and lock it
    srk              create a storage primary key, persist it at 0x81000001
                     and print its name in hex
    shutdown         TPM2_Shutdown(CLEAR), so swtpm saves its state
Prints `counter <value>` and `base <value>` as it goes.
"""
import socket
import struct
import sys

COUNTER = 0x01B00B00
BASE = 0x01B00B01
SCRATCH = 0x01B00BFF
SRK = 0x81000001
OWNER = 0x40000001
RS_PW = 0x40000009
SHA256 = 0x000B

# TPMA_NV
OWNERWRITE, OWNERREAD, AUTHREAD, NO_DA = 1 << 1, 1 << 17, 1 << 18, 1 << 25
NT_COUNTER, ORDERLY = 1 << 4, 1 << 26
WRITEALL, WRITEDEFINE = 1 << 12, 1 << 13
COUNTER_ATTRS = NT_COUNTER | OWNERWRITE | OWNERREAD | AUTHREAD | NO_DA
BASE_ATTRS = WRITEDEFINE | WRITEALL | OWNERWRITE | OWNERREAD | AUTHREAD | NO_DA

sock = socket.socket(socket.AF_UNIX)
sock.connect(sys.argv[1])


def tpm(cc, handles=(), params=b"", auth=True, tag=None):
    body = b"".join(struct.pack(">I", h) for h in handles)
    if auth:
        # One password session with an empty password.
        area = struct.pack(">IHBH", RS_PW, 0, 0, 0)
        body += struct.pack(">I", len(area)) + area
    body += params
    tag = tag or (0x8002 if auth else 0x8001)
    sock.sendall(struct.pack(">HII", tag, 10 + len(body), cc) + body)
    rsp = b""
    while len(rsp) < 10 or len(rsp) < struct.unpack(">I", rsp[2:6])[0]:
        chunk = sock.recv(4096)
        if not chunk:
            sys.exit("tpm-nv: swtpm closed the connection")
        rsp += chunk
    rc = struct.unpack(">I", rsp[6:10])[0]
    if rc:
        sys.exit("tpm-nv: command %#x failed with %#x" % (cc, rc))
    return rsp[10:]


def b2(data):
    return struct.pack(">H", len(data)) + data


def define(handle, attrs, size=8):
    public = struct.pack(">IHI", handle, SHA256, attrs) + b2(b"") + struct.pack(">H", size)
    tpm(0x12A, [OWNER], b2(b"") + b2(public))


def increment(handle):
    tpm(0x134, [OWNER, handle])


def read(handle):
    out = tpm(0x14E, [OWNER, handle], struct.pack(">HH", 8, 0))
    # parameterSize, TPM2B data
    (n,) = struct.unpack(">H", out[4:6])
    assert n == 8
    return struct.unpack(">Q", out[6:14])[0]


def main():
    ops = sys.argv[2:]
    i = 0

    def attrs_arg(default):
        nonlocal i
        if i < len(ops) and ops[i].startswith("0x"):
            i += 1
            return int(ops[i - 1], 16)
        return default

    while i < len(ops):
        op = ops[i]
        i += 1
        if op == "raise":
            n = int(ops[i])
            i += 1
            define(SCRATCH, COUNTER_ATTRS | ORDERLY)
            # Pipeline the increments: an orderly counter lives in RAM, so
            # this is fast enough for 10^6.
            cmd_area = struct.pack(">IHBH", RS_PW, 0, 0, 0)
            body = struct.pack(">II", OWNER, SCRATCH) + struct.pack(">I", len(cmd_area)) + cmd_area
            cmd = struct.pack(">HII", 0x8002, 10 + len(body), 0x134) + body
            for _ in range(n):
                sock.sendall(cmd)
                rsp = sock.recv(4096)
                assert struct.unpack(">I", rsp[6:10])[0] == 0, rsp.hex()
            print("raised", read(SCRATCH))
            tpm(0x122, [OWNER, SCRATCH])
        elif op == "counter":
            define(COUNTER, attrs_arg(COUNTER_ATTRS))
            increment(COUNTER)
            print("counter", read(COUNTER))
        elif op == "base":
            k = int(ops[i])
            i += 1
            lock = True
            if i < len(ops) and ops[i] == "nolock":
                lock = False
                i += 1
            define(BASE, attrs_arg(BASE_ATTRS))
            value = read(COUNTER) - k
            tpm(0x137, [OWNER, BASE], b2(struct.pack(">Q", value)) + struct.pack(">H", 0))
            if lock:
                tpm(0x138, [OWNER, BASE])
            print("base", read(BASE))
        elif op == "srk":
            # ECC P-256 storage key: fixedTPM, fixedParent,
            # sensitiveDataOrigin, userWithAuth, noDA, restricted, decrypt.
            public = (
                struct.pack(">HHI", 0x0023, SHA256, 0x00030472)
                + b2(b"")
                + struct.pack(">HHH", 0x0006, 128, 0x0043)  # AES-128-CFB
                + struct.pack(">HHH", 0x0010, 0x0003, 0x0010)  # no scheme, P-256, no KDF
                + b2(b"")
                + b2(b"")
            )
            sensitive = b2(b2(b"") + b2(b""))
            out = tpm(0x131, [OWNER], sensitive + b2(public) + b2(b"") + struct.pack(">I", 0))
            (obj,) = struct.unpack(">I", out[:4])
            tpm(0x120, [OWNER, obj], struct.pack(">I", SRK))
            tpm(0x165, [obj], auth=False)  # FlushContext
            out = tpm(0x173, [SRK], auth=False)
            (n,) = struct.unpack(">H", out[:2])
            o = 2 + n
            (m,) = struct.unpack(">H", out[o:o + 2])
            print("srk", out[o + 2:o + 2 + m].hex())
        elif op == "shutdown":
            tpm(0x145, params=struct.pack(">H", 0), auth=False)
        else:
            sys.exit(__doc__)


main()

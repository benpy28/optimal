#!/usr/bin/env python3
"""Writes a dbx update that revokes signed UEFI programs by their hash:
dbx-entry.py <owner GUID> <out> <program.efi>...

The hash is the Authenticode one the firmware checks (SHA-256 of the PE file
without its checksum, its pointer to the signature and the signature itself),
in an EFI_SIGNATURE_LIST of type EFI_CERT_SHA256_GUID (UEFI 2.10, 32.4.1).
The list goes behind an EFI_VARIABLE_AUTHENTICATION_2 header with an empty
signature, which is the form virt-fw-vars --set-dbx reads; it writes the
variable store directly, so nothing checks that signature.
"""
import hashlib
import struct
import sys
import uuid
from pathlib import Path

EFI_CERT_SHA256 = uuid.UUID("c1c41626-504c-4092-aca9-41f936934328")
EFI_CERT_TYPE_PKCS7 = uuid.UUID("4aafd29d-68df-49ee-8aa9-347d375665a7")


def authenticode(pe):
    header = struct.unpack_from("<I", pe, 0x3C)[0]
    if pe[:2] != b"MZ" or pe[header:header + 4] != b"PE\0\0":
        sys.exit("ERROR: not a PE file")
    optional = header + 24
    checksum = optional + 64
    # The certificate table is data directory 4; the directories start at
    # another offset in PE32 than in PE32+.
    table = optional + {0x10B: 96, 0x20B: 112}[struct.unpack_from("<H", pe, optional)[0]] + 4 * 8
    start, size = struct.unpack_from("<II", pe, table)
    if not size or start + size != len(pe):
        sys.exit("ERROR: not signed, or the signature is not last in the file")
    return hashlib.sha256(pe[:checksum] + pe[checksum + 4:table] + pe[table + 8:start]).digest()


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    owner = uuid.UUID(sys.argv[1]).bytes_le
    entries = b"".join(owner + authenticode(Path(p).read_bytes()) for p in sys.argv[3:])
    siglist = EFI_CERT_SHA256.bytes_le + struct.pack("<III", 28 + len(entries), 0, 48) + entries
    time = struct.pack("<HBBBBBBIhBB", 2026, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0)
    certificate = struct.pack("<IHH", 24, 0x0200, 0x0EF1) + EFI_CERT_TYPE_PKCS7.bytes_le
    Path(sys.argv[2]).write_bytes(time + certificate + siglist)


if __name__ == "__main__":
    main()

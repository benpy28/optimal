#!/usr/bin/env python3
"""A PCI Express device that does DMA wherever it is told to.

Usage: hostile-device.py <socket>

QEMU's `vfio-user-pci` device connects to the socket; the protocol is the
one QEMU documents in docs/interop/vfio-user.rst. The device keeps to none
of the addresses QEMU says it mapped: it asks QEMU to read and write any
address, and the machine's IOMMU decides.

Vendor 1234h, device 0B57h, with one MSI vector. BAR 0, 8 KiB, all little
endian, 4-byte accesses:

  0000h  RO  the number 0B571234h
  0004h  RO  status: bit 0 busy
  0008h  RW  address, 8 bytes
  0010h  RW  length in bytes, 1 to 4096
  0014h  RW  how many times to do it; the address stays the same
  0018h  WO  1: read RAM into the buffer, 2: write the buffer to RAM,
             3: write how often it did so to the address, 8 bytes, over and
             over, about 2000 times a second, whether or not it is refused;
             4: stop that
  001Ch  RO  transfers done since the last start
  0020h  RO  transfers refused since the last start
  0024h  WO  raise the interrupt, with the message in the MSI capability.
             Written by hand (as 4 bytes to FEExxxxxh) it reaches QEMU's
             IOMMU without the device's ID
  1000h  RW  the buffer, 4 KiB
"""

import errno
import json
import os
import socket
import struct
import sys
import time

HEADER = struct.Struct("<HHIII")
# In front of the data of a DMA message: address and length. The document
# gives the length 8 bytes. QEMU 10.2.1 reads and sends 4, with the data right
# behind them, but wants messages of the documented size.
ACCESS = struct.Struct("<QI")
VERSION, DMA_MAP, DMA_UNMAP, GET_INFO, REGION_INFO = 1, 2, 3, 4, 5
IRQ_INFO, SET_IRQS, REGION_READ, REGION_WRITE = 7, 8, 9, 10
DMA_READ, DMA_WRITE, RESET = 11, 12, 13
FOREVER, PAUSE = -1, 0.0005
REPLY, NO_REPLY, ERROR = 1, 0x10, 0x20
LARGEST = 1 << 21

BAR_SIZE = 0x2000
CONFIG_REGION = 7
REGIONS = {0: BAR_SIZE, CONFIG_REGION: 4096}
MSI = 1
# Transfers QEMU has been asked for and not answered yet, at most.
IN_FLIGHT = 16


def config_space():
    c = bytearray(4096)
    struct.pack_into("<HHHHI", c, 0, 0x1234, 0x0B57, 0, 0x0010, 0xFF000000)
    struct.pack_into("<HH", c, 0x2C, 0x1234, 0x0B57)
    c[0x34] = 0x40
    c[0x3D] = 1
    # PCI Express capability, version 2, an endpoint; then MSI, 64-bit.
    struct.pack_into("<BBHI", c, 0x40, 0x10, 0x80, 0x0002, 0x8000)
    struct.pack_into("<II", c, 0x4C, 0x11, 0x00110000)
    struct.pack_into("<BBH", c, 0x80, 0x05, 0x00, 0x0080)
    return c


class Device:
    def __init__(self, sock):
        self.sock = sock
        self.received = bytearray()
        self.config = config_space()
        self.memory = bytearray(BAR_SIZE)
        self.next_id = 0
        self.asked = {}
        self.fds = []
        self.interrupt = None
        self.reset()

    def reset(self):
        self.memory[:] = bytes(BAR_SIZE)
        struct.pack_into("<I", self.memory, 0, 0x0B571234)
        self.kind = self.left = 0

    # What QEMU asks.

    def run(self):
        while True:
            if not self.receive():
                return
            self.transfer()

    def receive(self):
        data, controls, _, _ = self.sock.recvmsg(1 << 20, 4096)
        for level, kind, fds in controls:
            if (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS):
                self.fds += [fd for (fd,) in struct.iter_unpack("i", fds)]
        if not data:
            return False
        self.received += data
        while len(self.received) >= HEADER.size:
            number, command, size, flags, _ = HEADER.unpack_from(self.received)
            if not HEADER.size <= size <= LARGEST:
                raise ValueError(f"a message of {size} bytes")
            if len(self.received) < size:
                break
            body = bytes(self.received[HEADER.size : size])
            del self.received[:size]
            if flags & 0xF == REPLY:
                self.answered(number, flags, body)
                continue
            try:
                error, reply = 0, self.answer(command, body)
            except OSError as e:
                error, reply = e.errno, b""
            if not flags & NO_REPLY:
                self.send(number, command, REPLY | (ERROR if error else 0), reply, error)
        if not self.received:
            # Files of messages that need none.
            while self.fds:
                os.close(self.fds.pop())
        return True

    def send(self, number, command, flags, body, error=0):
        size = HEADER.size + len(body)
        self.sock.sendall(HEADER.pack(number, command, size, flags, error) + body)

    def answer(self, command, body):
        if command == VERSION:
            major, minor = struct.unpack_from("<HH", body)
            if major != 0:
                raise OSError(errno.ENOTSUP, "major version")
            limits = {"capabilities": {"max_msg_fds": 8, "max_data_xfer_size": 1 << 20}}
            return struct.pack("<HH", 0, min(minor, 1)) + json.dumps(limits).encode() + b"\0"
        if command == DMA_MAP:
            return b""
        if command == SET_IRQS:
            index, _, count = struct.unpack_from("<III", body, 8)
            if index == MSI:
                if self.interrupt is not None:
                    os.close(self.interrupt)
                self.interrupt = self.fds.pop(0) if count and self.fds else None
            return b""
        if command == DMA_UNMAP:
            return body
        if command == GET_INFO:
            return struct.pack("<IIII", 16, 3, 9, 5)
        if command == REGION_INFO:
            index = struct.unpack_from("<I", body, 8)[0]
            size = REGIONS.get(index, 0)
            return struct.pack("<IIIIQQ", 32, 3 if size else 0, index, 0, size, 0)
        if command == IRQ_INFO:
            index = struct.unpack_from("<I", body, 8)[0]
            return struct.pack("<IIII", 16, 1, index, int(index == MSI))
        if command == RESET:
            self.reset()
            return b""
        if command in (REGION_READ, REGION_WRITE):
            offset, region, count = struct.unpack_from("<QII", body)
            if offset + count > REGIONS.get(region, 0):
                raise OSError(errno.EINVAL, "outside the region")
            space = self.config if region == CONFIG_REGION else self.memory
            if command == REGION_READ:
                return body[:16] + bytes(space[offset : offset + count])
            self.write(space, offset, body[16 : 16 + count])
            return body[:16]
        raise OSError(errno.ENOTSUP, "unknown command")

    def write(self, space, offset, data):
        if space is self.config:
            self.write_config(offset, data)
        elif offset >= 0x1000 or 0x08 <= offset < 0x18:
            space[offset : offset + len(data)] = data
        elif offset == 0x18 and data[0] in (1, 2) and not self.memory[4]:
            self.kind = DMA_READ if data[0] == 1 else DMA_WRITE
            self.left = struct.unpack_from("<I", self.memory, 0x14)[0]
            struct.pack_into("<II", self.memory, 0x1C, 0, 0)
            self.memory[4] = int(self.left > 0)

        elif offset == 0x18 and data[0] == 3 and not self.memory[4]:
            self.kind = DMA_WRITE
            self.left = FOREVER
            struct.pack_into("<II", self.memory, 0x10, 8, 0)
            struct.pack_into("<II", self.memory, 0x1C, 0, 0)
            self.memory[4] = 1
        elif offset == 0x18 and data[0] == 4 and self.left == FOREVER:
            self.left = 0
            self.memory[4] = int(bool(self.asked))
        elif offset == 0x24 and self.interrupt is not None:
            os.write(self.interrupt, struct.pack("<Q", 1))

    def write_config(self, offset, data):
        for i, byte in enumerate(data, offset):
            writable = 0x00
            if i in (0x04, 0x05):
                writable = (0x46, 0x05)[i - 4]
            elif i in (0x0C, 0x3C) or i == 0x82 or 0x84 <= i < 0x8E or 0x48 <= i < 0x4A:
                writable = 0xFF
            elif 0x10 <= i < 0x14:
                writable = (-BAR_SIZE >> 8 * (i - 0x10)) & 0xFF
            self.config[i] = self.config[i] & ~writable | byte & writable

    # What the device asks QEMU.

    def transfer(self):
        forever = self.left == FOREVER
        while self.left and len(self.asked) < (1 if forever else IN_FLIGHT):
            if forever:
                time.sleep(PAUSE)
                done = struct.unpack_from("<I", self.memory, 0x1C)[0]
                struct.pack_into("<Q", self.memory, 0x1000, done + 1)
            address, length = struct.unpack_from("<QI", self.memory, 0x08)
            body = ACCESS.pack(address, length)
            if self.kind == DMA_WRITE:
                body += self.memory[0x1000 : 0x1000 + length]
            # The message as long as the document has it all the same.
            body += bytes(4)
            self.next_id = self.next_id + 1 & 0xFFFF
            self.asked[self.next_id] = self.kind
            if not forever:
                self.left -= 1
            self.send(self.next_id, self.kind, 0, body)

    def answered(self, number, flags, body):
        kind = self.asked.pop(number)
        failed = bool(flags & ERROR)
        if kind == DMA_READ and not failed:
            data = body[ACCESS.size : ACCESS.size + 4096]
            self.memory[0x1000 : 0x1000 + len(data)] = data
        at = 0x20 if failed else 0x1C
        count = struct.unpack_from("<I", self.memory, at)[0]
        struct.pack_into("<I", self.memory, at, count + 1)
        self.memory[4] = int(self.left != 0 or bool(self.asked))


def main():
    path = sys.argv[1]
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(path)
    listener.listen(1)
    print("listening", flush=True)
    sock, _ = listener.accept()
    Device(sock).run()


main()

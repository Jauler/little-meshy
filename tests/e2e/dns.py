"""A DNS server that knows every name, as the tests can't depend on the internet.

dns.py <address to listen on> <address to answer>. It writes each name that it's asked for to
stdout. "big.test" has as many addresses as fit in 1900 bytes, and "huge.test" too many."""

import socket
import sys

MANY = {"big.test": 115, "huge.test": 190}


def answer(query, ip):
    end = query.index(0, 12)
    labels, at = [], 12
    while at < end:
        labels.append(query[at + 1:at + 1 + query[at]].decode("ascii", "replace"))
        at += 1 + query[at]
    name = ".".join(labels)
    kind = int.from_bytes(query[end + 1:end + 3], "big")
    count = MANY.get(name, 1) if kind == 1 else 0
    last = bytes(map(int, ip.split(".")))
    addresses = [last] + [bytes([10, 0, n >> 8, n & 255]) for n in range(1, count)]
    header = query[:2] + b"\x81\x80\0\1" + count.to_bytes(2, "big") + b"\0\0\0\0"
    record = b"\xc0\x0c\0\1\0\1\0\0\0\1\0\4"
    records = b"".join(record + a for a in addresses[:count])
    return f"{name} {kind}", header + query[12:end + 5] + records


if __name__ == "__main__":
    listen, ip = sys.argv[1:]
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind((listen, 53))
    while True:
        query, client = server.recvfrom(4096)
        asked, response = answer(query, ip)
        print(asked, flush=True)
        server.sendto(response, client)

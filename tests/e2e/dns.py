"""A DNS server that knows every name, as the tests can't depend on the internet.

dns.py <address to listen on> <address to answer>. It writes each name that it's asked for to
stdout. "91.many.test" has 91 addresses. Like any server, it gives long answers only over TCP.
"hub.test" is the hub."""

import socket
import sys
from threading import Thread

# For those who don't say that they take more
LONGEST = 512
HUB = "10.77.0.2"


def answer(query, ip):
    end = query.index(0, 12)
    labels, at = [], 12
    while at < end:
        labels.append(query[at + 1:at + 1 + query[at]].decode("ascii", "replace"))
        at += 1 + query[at]
    name = ".".join(labels)
    kind = int.from_bytes(query[end + 1:end + 3], "big")
    count = int(labels[0]) if labels[1:] == ["many", "test"] else 1
    count = count if kind == 1 else 0
    last = bytes(map(int, (HUB if name == "hub.test" else ip).split(".")))
    addresses = [last] + [bytes([10, 0, n >> 8, n & 255]) for n in range(1, count)]
    header = query[:2] + b"\x81\x80\0\1" + count.to_bytes(2, "big") + b"\0\0\0\0"
    record = b"\xc0\x0c\0\1\0\1\0\0\0\1\0\4"
    records = b"".join(record + a for a in addresses[:count])
    return f"{name} {kind}", header + query[12:end + 5] + records


def serve_tcp(listen, ip):
    server = socket.create_server((listen, 53))
    while True:
        client, _ = server.accept()
        with client, client.makefile("rb") as sent:
            query = sent.read(int.from_bytes(sent.read(2), "big"))
            if query:
                asked, response = answer(query, ip)
                print(asked, "over TCP", flush=True)
                client.sendall(len(response).to_bytes(2, "big") + response)


if __name__ == "__main__":
    listen, ip = sys.argv[1:]
    Thread(target=serve_tcp, args=(listen, ip), daemon=True).start()
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind((listen, 53))
    while True:
        query, client = server.recvfrom(4096)
        asked, response = answer(query, ip)
        print(asked, flush=True)
        if len(response) > LONGEST:
            # Only the question, and that it was cut off
            end = query.index(0, 12) + 5
            response = query[:2] + b"\x83\x80\0\1" + bytes(6) + query[12:end]
        server.sendto(response, client)

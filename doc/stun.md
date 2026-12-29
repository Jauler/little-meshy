# STUN

How a node behind NAT learns its public addresses, and what our server has to do for it.
Status: the libtelio side is done. The server is planned as part of `meshy-hub`; so far
there was only a prototype for the lab.

## Two sockets, two requests

libtelio uses one UDP socket for WireGuard traffic and another one to ping peers, which
tests a path before it's used. NAT gives each its own public port, and a request only shows
the port of the socket it was sent from. So both sockets have to ask:

| Socket | Request goes through | Server port |
|---|---|---|
| WireGuard | The real interface. libtelio adds the server as a peer while it needs it | `stun_port` |
| Pings | A WireGuard tunnel in software, made for one request | `stun_ping_port` |

Inside both tunnels the request goes to `100.64.0.4`, port `stun_plaintext_port`.

- **Decision: nothing unencrypted.** Upstream sends the second request in plain text, so its
  server has to answer anyone. With our patch it only answers members. Without
  `stun_ping_port`, libtelio still behaves like upstream.
- **Rejected: encrypting it like libtelio's pings.** That is a smaller change in libtelio,
  but the server would have to decrypt it itself. This way it only needs kernel WireGuard.
- **`derper` can't answer either.** It has plain STUN, but only for Tailscale's own clients
  (tested with 1.90.9).

## What the server has to do

- **One WireGuard interface per port**, with the same key and peers. Both tunnels of a node
  use its key, and one interface would take them for a single peer that keeps moving.
- **Bind each STUN socket to its interface** (`SO_BINDTODEVICE`). Both have the same address
  and the same routes.
- **STUN needs another port than WireGuard.** The kernel occupies WireGuard's port on every
  address, so the same number inside the tunnel is taken.
- **Answer with the peer's endpoint** from the kernel. The source address of the request is
  only the mesh address.
- **Forget a session that isn't confirmed within about 12 s**, by removing the peer and
  adding it again. libtelio often removes the server from its interface before WireGuard
  has confirmed the answer. The server's kernel then sends handshakes every 5 s from 15 s
  on, for 90 s according to the protocol, which keeps a phone's modem on. The software
  tunnel confirms the answer itself.

## Tested

In containers, with the prototype and each node behind its own NAT (Linux masquerading that
drops unknown packets):

- Direct after 6-13 s, with every combination of kernel WireGuard and neptun except two
  neptun nodes. With STUN not working, the nodes stay on the relay.
- With the settings from [battery.md](battery.md): no loss once direct. Each
  node exchanges about 10 packets with the server within 20 ms, and then nothing.
- With libtelio's default keepalives and no traffic before the switch, pings got no answer
  for up to 3 s.

Not tested: real NATs, packet loss, and a server behind Docker's port forwarding.

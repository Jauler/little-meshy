# STUN

How a node behind NAT learns its public addresses, and what our server has to do for it.
Status: done, in libtelio and in `meshy-hub` (`stun.rs`, on with `stun_ports`).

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

It gets its own key, `stun-key`, apart from the one that invites contain. Nodes learn it
with the relay (`Relay::stun`).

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

## No way in through the tunnels

Members can send anything into them, not only STUN:

- **To other networks of the server:** Docker turns forwarding on in containers. A routing
  rule drops all packets from these interfaces that aren't for the hub itself. Rejected:
  turning forwarding off, because that depends on how the container is started, and its
  `/proc/sys` can't be written.
- **To the web page**, past nginx and its password. The hub refuses mesh addresses there.
  WireGuard makes sure that a member can't use another one.
- The devices' API is public anyway.

The hub runs without root, with only `CAP_NET_ADMIN`, in the network of its container.

## Tested

E2E in containers, with each node behind its own NAT (`test_nat.py`, Linux masquerading that
drops unknown packets):

- Direct within 14 s for every combination of kernel WireGuard and neptun. With STUN not
  working, the nodes stay on the relay.
- With the settings from [battery.md](battery.md): no loss once direct. Each
  node exchanges about 10 packets with the server within 20 ms, and then nothing.
- With libtelio's default keepalives and no traffic before the switch, pings got no answer
  for up to 3 s.

On a real server, Docker's port forwarding keeps the sender's address and port.

Real NATs, by hand on 2026-12-30: a Raspberry Pi behind a mobile carrier's NAT (4G modem) and
three devices behind a home router. The Pi got direct paths to the laptop, a phone and a tablet
at home, and to a server whose firewall only lets answers in, about 55 ms, no loss in 80 pings.
Another phone and a Linux machine in the same home stayed on the relay during 6 s of pings, not
looked into.

Not tested: a phone on mobile data, and packet loss.

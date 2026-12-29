# The hub

`meshy-hub` keeps the list of members and hands it out, and relays packets between members
that have no direct path. It runs on a public server, behind nginx.

Status: the API, the relay and the command line are implemented. **Nodes don't use it yet**, they
still read `network.toml`. Missing: `meshy join` and joining in the app, the QR code,
answering STUN ([stun.md](stun.md)), the web page, and a setup for the server.

## Trying it

`hub.toml` needs two settings, the rest has defaults (`files.rs`):

```toml
url = "https://mesh.example.com"
public_ip = "192.0.2.1"
```

Then `meshy-hub run`, and next to it `meshy-hub invite phone`, `list` and `remove phone`.

## Two interfaces

| For | Socket | Reachable |
|---|---|---|
| Devices | TCP 8080 | Public, nginx passes `/v1/` and `/derp` to it |
| The admin | `/run/meshy-hub.sock` | Only for the user that runs the hub |

**Why separate sockets:** a mistake in the nginx config can't open the admin interface.

What is said is in `meshy_core::hub`, for devices and hub alike, so both use the same code.

## Joining

1. The admin creates an invite. It reserves a name and an address, works once, and expires
   after a day.
2. The device gets it as a token: the hub's URL and public key, and a secret.
3. The device sends the secret, its own public key, and a proof that it has the private one.

- **The proof is an HMAC.** WireGuard keys can't sign, but each side's private key and the
  other's public key give the same value. The proof covers the secret, both keys and the URL,
  so it's useless for another invite or hub.
- **A wrong proof doesn't use up the invite.** Otherwise anyone who learned the secret could
  spoil it without having a key.
- **If the answer gets lost**, sending the request again gives `409`, and the device can go
  on as a member.
- The hub only stores a hash of the secret.

## Requests by members

- `Authorization: Bearer <public key>.<token>`. The token comes from the same shared value,
  so nothing has to be handed out or stored, but it can't be replaced without a new key.
- **A key that isn't a member gets the same answer as a wrong token**, `401`, so nobody can
  find out who is a member.
- **Members are addressed by key, not by name.** A name can be given to another device, and
  a repeated request must not hit that one.
- The `ETag` is made from the content. It changes with the relays too, and survives restarts.

## Storage

- One JSON file, replaced as a whole with each change. Rejected: a database, for about ten
  devices and a change every few weeks.
- **Back up the key together with the members.** Devices only trust the key from their
  invite, so the hub refuses to start with members but without its key.
- **Addresses are never given out twice**, even after an invite expired. Until all devices
  have the new list, they would send the old member's traffic to the new one.
- When a member was last seen isn't saved, so it's empty after a restart.

## The relay

It speaks DERP, the protocol of Tailscale's `derper`, because libtelio does. Our part of it
is in `relay.rs`. Packets are encrypted for the receiver, so the hub can't read them.

**Decision: our own instead of `derper`.** It's about 300 lines, and in return:

- **A removed member is cut off at once.** `derper` only asks who may connect when a
  connection starts, and never closes one later (tested).
- **Devices choose how often the relay wakes them**, with `derp_keepalive` in libtelio's
  config, from 15 s to 30 minutes. `derper` ignores that and sends something every minute.
- One program and one set of settings on the server.
- The price: restarting the hub also interrupts relayed traffic. In the lab it was back
  0.1 s after the start.

How it works:

- **The relay's key is new for every connection.** libtelio accepts any key, so this makes
  the handshake a challenge: a recorded one can't be used again.
- **The newest connection of a member wins.** After a change of networks, the old one is
  dead but looks alive.
- **Packets for a slow member are dropped** once 128 are waiting, so it can't hold up
  others, and TCP inside the tunnel slows down as on any slow link.
- **Not told to the sender:** that a receiver isn't connected. DERP has a message for it, but
  libtelio ignores it, and it would wake a phone for nothing.
- libtelio's requests for the state of other peers (`enable_polling`) aren't answered.

### nginx

```nginx
location /v1/ { proxy_pass http://127.0.0.1:8080; }
location = /derp {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header Keep-Alive $http_keep_alive;
    proxy_read_timeout 1h;
    proxy_send_timeout 1h;
}
```

- **nginx drops `Keep-Alive` unless told otherwise** (tested). Then the relay doesn't learn
  what the device wants and sends something every minute.
- The timeouts must be longer than the 30 minutes a device can ask for.
- Don't set `so_keepalive` to something short, as that would wake phones. It's off by default.

## Tested

By hand, with nginx and `meshyd` in containers. Not an automatic test yet: the E2E tests
still use `derper` until nodes can join a hub. The joining was done by a separate
implementation in Python, which confirms the description above.

- Two nodes that can't reach each other directly: no pings lost, about 1 ms added, and 144
  to 203 Mbit/s with debug builds. `derper` reached 89 in the same setup, but other tests
  ran at the same time, so this only shows that ours isn't slower.
- Strangers can't use the relay, and a removed member is off it within a second.
- **An idle node with the settings from [battery.md](battery.md) got no packet at all in 62 s**
  when it asked for 600 s. One that asked for 20 s got one every 20 s.
- The hub used 4 to 6 MB of memory.

Not tested: TLS in nginx, real networks, a real phone.

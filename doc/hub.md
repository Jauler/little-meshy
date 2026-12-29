# The hub

`meshy-hub` keeps the list of members and hands it out. It runs on a public server, next
to `derper`, behind nginx.

Status: the API and the command line are implemented. **Nodes don't use it yet**, they
still read `network.toml`. Missing: `meshy join` and joining in the app, the QR code,
answering STUN ([stun.md](stun.md)), the web page, and a setup for the server.

## Trying it

`hub.toml` needs a URL and a relay, the rest has defaults (`files.rs`):

```toml
url = "https://mesh.example.com"
[[relay]]
host = "mesh.example.com"
ip = "192.0.2.1"
port = 443
tls = true
```

Then `meshy-hub run`, and next to it `meshy-hub invite phone`, `list` and `remove phone`.

## Three interfaces

| For | Socket | Reachable |
|---|---|---|
| Devices | TCP 8080 | Public, nginx passes `/v1/` to it |
| `derper`, asking who may connect | TCP 8081 | Only on the server |
| The admin | `/run/meshy-hub.sock` | Only for the user that runs the hub |

**Why separate sockets:** a mistake in the nginx config can't open the admin interface, and
nobody outside can ask whether a key belongs to a member.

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

- `derper` needs `-verify-client-url http://127.0.0.1:8081/` and
  `-verify-client-url-fail-open=false`. Without the second, it lets everyone in when the hub
  is down.
- It works behind nginx if the location `/derp` passes on `Upgrade` and `Connection`, and has
  a long `proxy_read_timeout`. Not tested: how nginx affects an idle phone.
- **A removed member stays connected to the relay until it reconnects** (tested), because
  `derper` only asks once. It gets no further: the others drop it when they get the new list.

## Tested

With nginx, `derper` 1.90.9 and `meshyd` in containers: members connect to the relay,
strangers and removed members don't. The joining was done by a separate implementation in
Python, which confirms the description above. This isn't an automatic test yet.

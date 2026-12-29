# LAN routing

How a node reaches LANs behind other nodes, what we changed in libtelio for it,
and what our own code (not written yet) must do for it to work.

Base: libtelio v8.1.3. Our changes are on the submodule's `meshy` branch.

## Terms

In the examples node `a` wants to reach `192.168.71.0/24`, which is behind node `b`.

- **Client**: the node that wants to reach the LAN (`a`).
- **Router**: the node attached to the LAN (`b`).
- **Allowed IPs**: WireGuard's per-peer network list. For outgoing packets it
  selects the peer; for incoming ones it restricts the source addresses that peer
  may use. A network can belong to only one peer.

## The problem

Upstream libtelio gives each mesh peer only its own mesh IPs as allowed IPs. The
only way to route anything else to a peer is to make it the exit node, and there
is one exit node at a time. In our lab this meant:

- Routing a LAN through `c` cut off the LAN behind `b`.
- Routing only a LAN through `b` made `b`'s own mesh IP unreachable, because its
  allowed IPs were replaced rather than extended.

## What we changed in libtelio

Commit `0594d9f1`:

| Where | Change |
|---|---|
| `telio-model/src/config.rs`, `Peer` | New `routed_subnets: Vec<IpNet>`, empty by default |
| `src/libtelio.udl`, `Peer` | Same field for the generated bindings (Kotlin) |
| `wg_controller.rs`, `build_requested_meshnet_peers_list` | Appends the subnets to the peer's allowed IPs |
| `wg_controller.rs`, `deduplicate_routed_subnets` | New; resolves collisions, see below |
| `wg_controller.rs`, `build_requested_peers_list` | Promoting a mesh peer to exit node keeps the networks the exit's list doesn't cover |
| `wg_controller.rs`, `compare_peers` | Ignores the order of allowed IPs |

(`wg_controller.rs` is `crates/telio-core/src/device/wg_controller.rs`.)

Commit `295245c1` is unrelated to LANs: it stops sending an empty DERP mesh key,
which current versions of Tailscale's `derper` reject.

### Config

Set the field on the **client**, on the entry for the router:

```json
{
  "peers": [
    {
      "identifier": "b",
      "public_key": "...",
      "hostname": "b.mesh",
      "ip_addresses": ["100.64.1.2"],
      "is_local": true,
      "routed_subnets": ["192.168.71.0/24", "10.50.0.0/16"]
    }
  ]
}
```

The router's libtelio config needs nothing. The router accepts the packets because
their source is the client's mesh IP, which is already in the client's allowed IPs.

Nord's API has no such field, so core has to merge the subnets into the peer map. Nodes
announce them to each other, see [membership.md](membership.md).

### Rules

- Host bits are dropped: `192.168.71.1/24` becomes `192.168.71.0/24`. WireGuard
  does the same, and without it the peer would always look changed.
- If two peers list the same subnet, the first in config order gets it. The other
  one is ignored with a warning.
- A mesh IP always wins over an equal routed subnet, so a peer can't take over
  another peer's address by routing its `/32`.
- Overlapping but different subnets are allowed. The most specific one wins.
- IPv6 subnets are ignored unless the `ipv6` feature is on.
- An exit node with `0.0.0.0/0` still ends up with just that, as upstream.

### Why the order of allowed IPs is ignored

libtelio periodically compares the peers it wants with the peers the adapter
reports, and rewrites those that differ. NepTUN reports allowed IPs sorted, while
ours are in config order. A peer with several subnets was therefore rewritten every
5 seconds, forever. It still worked, so only the `Peer updated` log line showed it.

## What our code must do

Core decides which subnets are routed and who may reach them. The OS layer applies it,
see [architecture.md](architecture.md).

libtelio only configures WireGuard. It does not add routes, enable forwarding, or
restrict access.

### Client: keep libtelio's own traffic out of the tunnel

**This is the easiest thing to get wrong.** Putting the LAN route in the main
routing table breaks the connection to the router:

1. `b` advertises all its local addresses as endpoint candidates, including its
   LAN address `192.168.71.2`.
2. `a` probes that address. The LAN route sends the probe into the tunnel, and it
   reaches `b` that way.
3. The probe succeeds, so `a` switches to an endpoint that exists only inside the
   tunnel. The connection dies, falls back to the relay, and repeats.

In the log this looks like a peer endpoint inside `100.64.0.0/10`.

libtelio marks its own sockets on Linux with `LIBTELIO_FWMARK` (11673110, in
`telio-utils`) once `set_fwmark` is called on the device. Put our routes in a
separate table which marked packets skip:

```sh
ip addr add 100.64.1.1/32 dev tun7        # /32, so no mesh route lands in main
ip route add 100.64.0.0/10 dev tun7 table 1000
ip route add 192.168.71.0/24 dev tun7 table 1000
ip rule add not fwmark 11673110 lookup 1000 priority 100
```

`nordvpnlite` does the same in `clis/nordvpnlite/src/interface.rs`, and also picks
a free table and rule priority, which we should do too.

Other platforms need their own way to do this. On Android it should be the
`protect` callback passed to libtelio (`VpnService.protect`). Not tested.

### Router: forward and translate

- Enable `net.ipv4.ip_forward`.
- Masquerade traffic from `100.64.0.0/10` leaving through the LAN interface.
  Otherwise LAN hosts reply to a mesh IP they have no route to.

### Router: restrict access

**Nothing does this yet.** A client can put any subnet in its own config, and the
router will forward it. The router has to decide who may reach what.

Decision: use nftables on the router, matching source mesh IP and destination
subnet, and dropping the rest. The source IP can be trusted, because WireGuard
drops packets whose source isn't in the sending peer's allowed IPs.

Don't rely on `allow_peer_local_network_access` and the other `allow_*` peer flags.
They are enforced by `libfirewall`, a closed library loaded at runtime that we
decided not to use. Without it they are accepted and do nothing. Even with it, the
LAN flag covers all private ranges and can't be limited to a subnet.

### Client: already on that LAN

The rule above has a higher priority than the main table, so a laptop at home would
send traffic for its own LAN through the mesh. Our code has to notice this and
skip the route. Not designed yet.

## Known limits

- **Exit node collisions are fatal.** If the exit node's allowed IPs contain exactly
  a subnet routed through a different peer, `check_allowed_ips_correctness` returns
  `BadAllowedIps`. The new state is stored before that check, so from reading the
  code, peers won't be updated until the conflict is removed. Validate first. See
  [libtelio.md](libtelio.md#what-this-means-for-our-code) for why it works this way.
- libtelio's internal peers use addresses from `100.64.0.1` to `100.64.0.5`. Don't
  route these as `/32`; the collision check doesn't know about them.
- An invalid entry in `routed_subnets` makes libtelio skip the **whole peer**, with
  only a warning in the log. Validate in our code.
- Don't use `0.0.0.0/0` as a routed subnet. The peer would be reported as an exit
  node. Use the exit node API.

## Rejected alternatives

- **One exit node with several subnets**: works only if all LANs are behind the same
  node.
- **Asking for allowed IPs in a specific order** instead of changing
  `compare_peers`: the order differs between adapters, so it would be fragile.
- **Making libtelio ignore endpoints inside the tunnel**: not needed when its
  traffic bypasses our routes, and it would make the fork bigger.
- **Access control in libtelio**: depends on the closed `libfirewall`.

## How it was tested

- Unit tests in `wg_controller.rs`: `subnets_are_routed_through_multiple_peers_at_once`,
  `colliding_routed_subnets_are_ignored`, `exit_node_keeps_routes_it_does_not_cover`,
  `order_of_allowed_ips_does_not_matter_when_comparing_peers`.
- A Docker lab, not in this repo yet: `a` on one network, `b` and `c` on another, a
  current `derper` on both, and a separate LAN with one host behind each of `b` and
  `c`. Run with the `neptun` and `linux-native` adapters. From `a`, both mesh IPs and
  both LAN hosts had to answer, also with `b` as a partial exit node, and no
  `Peer updated` could be logged while idle.

Not tested: real NATs, Nord's relays, IPv6, Android, Windows.

Run the relay tests together with another crate. `cargo test -p telio-relay` alone
does not compile in v8.1.3, because of a missing dependency feature:

```sh
BYPASS_LLT_SECRETS=1 cargo test -p telio-core -p telio-model -p telio-relay --lib
```

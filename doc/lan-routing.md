# LAN routing

How a node reaches LANs behind other nodes: what we changed in libtelio for it, the
routing table on the hub, and what clients and gateways do.

Base: libtelio v8.1.3. Our changes are on the submodule's `meshy` branch.

## Terms

In the examples node `a` wants to reach `192.168.71.0/24`, which is behind node `b`.

- **Client**: the node that wants to reach the LAN (`a`).
- **Router** or **gateway**: the node that passes packets on to the LAN (`b`).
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

Our hub sends them with each peer.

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

## The routing table

The hub has one table for the whole mesh, on the page "Routes". An entry is a private network or
a single address, its gateway, and the devices it applies to: all, or chosen ones.

- **For a device, entries that don't apply to it don't exist.** It isn't told about them, and the
  gateway drops its traffic. Everyone else gets `networks` per peer, the gateway gets
  `gateway_to` with the addresses of those who may (`config.rs` in core).
- **The most specific entry wins, even while its gateway is off** (decided by the project owner).
  The table is the truth, so there is no going back to a less specific one.
- **The same network can be there several times, but not twice for one device.** So two homes can
  both use `192.168.1.0/24`. The hub refuses a change that breaks this (`store/routes.rs`). An
  entry for all is therefore the only one for its network.
- **An entry whose last chosen device was removed applies to none, not to all.**
- Only networks inside `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`. The hub checks it, and
  every device again: one bad entry makes libtelio skip the whole peer, and a hub taken over by
  someone can't turn a gateway into a way to the internet.
- **Whoever gets into the hub or its web page can open the private networks of every Linux
  device**, like they can turn on services ([hub.md](hub.md#services)).
- Devices say whether they can be gateways (`Networks::gateway` in the report). The hub saves that,
  as it matters while they are off too. Android can't.

Rejected: **nodes announcing their own subnets**, because the admin would have to allow each one
anyway. **Proxying single ports** instead of SNAT, because then ping, UDP and whole networks don't
work; it's in `ideas.txt` for phones as gateways. **Routing without SNAT**, because then the router
of each LAN needs a route back.

## On the client

### Keep libtelio's own traffic out of the tunnel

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
`telio-utils`) once `set_fwmark` is called on the device. Our routes are in tables of their own
which marked packets skip. On Android, `VpnService.protect` does the same.

**The connection to the hub is kept outside in the same way** (`Outside` in `meshy-client`). A route
can lead to the hub's address too, and while its gateway is off, a device wouldn't hear that the
route was changed. The hub has to be reachable without the mesh anyway, for joining.

The E2E tests check it with a route to the network that the hub and the nodes' own addresses are
in: on the phone, and on Linux behind a NAT, as elsewhere the node's own route wins.

### On Linux, what the machine reaches by itself wins

Otherwise a laptop at home would reach its own LAN through the mesh, and answers to others in the
LAN would go into the tunnel, so nobody there could reach the laptop. It also counts for a table
entry that is more specific than the local network. With an entry for `192.168.71.0/24`:

```
100: not fwmark 11673110 lookup 1000                                 the mesh addresses
101: to 192.168.71.0/24 lookup main suppress_prefixlength 0          own routes, without the default one
102: not fwmark 11673110 lookup 1001                                 the LANs behind nodes
```

- The kernel does it, so it's right at once when a laptop moves to another network.
- **101 is only for the networks in the table.** For everything, it would change the order for
  other programs that use routing rules on this machine, such as other VPNs.
- Which entries a machine doesn't use because of that is in `meshy status` and on the page.

### On Android, the table wins

An app can't change that routes of a VPN come before those of the Wi-Fi. A phone at home therefore
goes through the gateway, and not at all while that is off. Each change of the routes needs a new
tunnel, which briefly interrupts connections.

[Apps without the mesh](architecture.md#android-decisions) don't use these routes, so they don't
reach LANs behind devices. At home, they still reach the phone's own Wi-Fi.

## On the gateway

Everything is in `crates/meshyd/src/linux/gateway.rs`, and only there while an entry names the
device. The firewall rules are one table, `ip meshyd`:

- **Only the entry's devices get to the entry's network.** All else from the mesh is dropped. The
  source address can be trusted, because WireGuard drops packets whose source isn't in the sending
  peer's allowed IPs.
- **Nobody gets from that network into the mesh**, except for answers. Clients have it in their
  allowed IPs, so without this a printer could connect to them.
- **It matches the direction of a connection, not "established"**, so removing an entry also ends
  what is open.
- **Ports that Docker publishes stay reachable over the mesh** (`ct status dnat`), and containers
  can still connect into it. Both worked before a device became a gateway.
- **SNAT**: the LAN sees the gateway's own address there, so nothing has to change in the LAN.

Not obvious:

- **Forwarding is turned on per interface, never for all.** Docker sets its policy
  to drop what isn't meant to be forwarded only when it turned the switch for all on itself, see its
  [documentation](https://docs.docker.com/engine/network/packet-filtering-firewalls/). And turning
  that off again would break Docker if it started after us. What we turned on is in the set
  `forwarding` in our table, so that it's still known after a crash. These interfaces only forward
  for the mesh, and are left alone once forwarding is on for all. `meshy0` has to be turned off
  with them: it's the interface where a packet comes in that decides, so without our rules anyone
  in the mesh could send packets into the gateway's networks.
- **Docker drops what it doesn't know**, and accepting it in another table can't undo that. So we
  also add rules to `DOCKER-USER`, the chain Docker leaves to others, marked with the comment
  `meshyd`. Docker's new backend for nftables has no such chain, and by its documentation no such
  policy either; not tested. Other firewalls that drop forwarded packets, such as ufw, need a rule by hand:
  `ufw route allow in on meshy0`.
- **It runs `nft` and `iptables`**, unlike everything else, which uses netlink. Crates
  that write nftables rules through netlink exist (`nftnl` needs a C library, `nf_tables` is at 0.1,
  `rustables` is written in Rust), but none was tried: it would be a lot of code instead of a short
  script that anyone can read, and Docker's chain may be in either of two formats, so that needs
  `iptables` anyway.
- **To notice changes, it compares how `nft` shows the table with how it did right after setting
  it.** There is no event for it, so repairs take up to 5 s. If someone flushes all rules, the
  gateway doesn't check who gets through for that long.
- `iptables` in Debian 12 says "incompatible" when the chain just doesn't exist.
- **A gateway doesn't have to be in the network**, only to have a route to it. If that's just the
  one to the internet, the page warns, as it's probably a mistake.

Don't rely on `allow_peer_local_network_access` and the other `allow_*` peer flags.
They are enforced by `libfirewall`, a closed library loaded at runtime that we
decided not to use. Without it they are accepted and do nothing. Even with it, the
LAN flag covers all private ranges and can't be limited to a subnet.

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

- `tests/e2e/test_routes.py`: two homes with the same addresses, from kernel WireGuard, neptun and
  the phone, directly and relayed, and everything above that can go wrong.

Not tested: real NATs, Nord's relays, IPv6, Windows, a real phone, and a real Docker or ufw on the
gateway.

Run the relay tests together with another crate. `cargo test -p telio-relay` alone
does not compile in v8.1.3, because of a missing dependency feature:

```sh
BYPASS_LLT_SECRETS=1 cargo test -p telio-core -p telio-model -p telio-relay --lib
```

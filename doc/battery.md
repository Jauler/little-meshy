# Battery use

What keeps a phone's modem awake when the mesh is idle, and what we do about it.

## The cost is wakeups, not data

An LTE modem stays at high power for about 10 s after every packet. One small packet
every 10 s costs as much as a constant stream, so judge a change by how long the modem
stays on, not by packets or bytes. Wi-Fi has almost no such tail.

Traffic sent by other nodes wakes the phone just as much, so settings only help when
**all** nodes use them.

Devices get these settings from [the hub](hub.md), and they are its defaults. `Settings` in
meshy-core turns them into the features below. With direct paths "always", it adds a
keepalive through the relay: libtelio looks for a direct path only once a peer is connected,
and without traffic nothing else connects it (seen in E2E).

## Measured

Tested in a lab on Linux: one "phone" and three online peers, all idle, with a 10 s
modem tail applied to the captured packets. Not tested: a real modem, carrier NAT,
packet loss, or a phone whose CPU sleeps.

| Setup | Modem on |
|---|---|
| Defaults, direct peers | 100% |
| Defaults, relayed peers | 87% |
| `enable_battery_saving_defaults`, direct peers | 100% |
| Tuned phone, other nodes on defaults, direct peers | 100% |
| Tuned everywhere, relayed, current `derper` | 46% |
| Same, with 600 s client TCP keepalive | 16% |
| Same, but direct peers | 56% |
| Same, direct on demand, after the traffic stopped | 17% |

"Tuned" means no `proxying`, `stun` and `vpn` keepalives, `direct` at 100 s, and
`tcp_keepalive` and `derp_keepalive` at 600 s. The `derper` rows also had STUN off.
The 16% is just `derper`'s own message about every 63 s.

What sends while idle:

- **Direct peers:** a WireGuard keepalive and a ping from each side, every 5 s.
- **Relayed peers:** a WireGuard keepalive from each side, every 25 s. An offline peer
  gets a handshake attempt about every 5 s instead, forever.
- **The relay connection:** TCP keepalives from both ends, and the relay's own messages.
- **STUN:** every 25 s while any connected peer is relayed.

## Recommended config

libtelio features for **every** node, not only phones, since each node's keepalives wake
the others:

```json
{
  "nurse": null,
  "wireguard": {
    "persistent_keepalive": {"vpn": null, "proxying": null, "stun": null, "direct": 25}
  },
  "derp": {"tcp_keepalive": 600, "derp_keepalive": 600, "enable_polling": false},
  "direct": {
    "endpoint_interval_secs": 120,
    "on_demand": {"upgrade_bytes_per_sec": 500, "idle_bytes_per_sec": 100, "idle_timeout_secs": 60}
  }
}
```

| Setting | Why | Consequence |
|---|---|---|
| `nurse: null` | Its measurements ping peers. It is on by default in JSON | None for us |
| `proxying: null` | The relay connection needs no WireGuard keepalives. Also stops the retries to offline peers | An idle peer is reported as `connecting` after 3 minutes. Don't show that as offline |
| `stun`, `vpn: null` | The same, for the STUN peer and VPN servers | Behind NAT, a VPN server can't send us anything new after a quiet period, until we send first |
| `on_demand` | Only peers with traffic get a direct path, see [below](#direct-paths-on-demand) | Slow traffic stays on the relay |
| `direct: 25` | Only busy peers pay for it, so it can be short | A dead direct path is noticed after 75 s, three times the value |
| `tcp_keepalive: 600` | See below | An idle dead relay connection is noticed after about 10 minutes |
| `derp_keepalive: 600` | Asks the relay to send less often | [Our hub](hub.md) follows it, `derper` and Nord's don't |
| `enable_polling: false` | It only turns off `proxying` keepalives, which are off already | None |
| `endpoint_interval_secs: 120` | STUN polls this often while a connected peer is relayed | Finding a new endpoint can take longer. Above 120, starting meshnet fails (read in code) |

- Don't use `enable_battery_saving_defaults`: it keeps direct peers at 10 s.
- `derper` can't answer libtelio's STUN requests, which direct connections through NAT
  need, see [stun.md](stun.md). Our hub does. Without a server for them, add `"providers": ["local"]` to `direct`, as we did in the lab.
- Call `notify_network_change` when the network changes. With these long intervals
  nothing else notices it soon.

## Direct paths on demand

Decision: a peer gets a direct path only while it has enough traffic. Otherwise it stays
on the relay, which needs no keepalives per peer. Our patch, set with `direct.on_demand`.
Without it, libtelio connects directly whenever it can, as upstream does.

Speed is everything sent to and received from the peer, averaged over 10 s:

- **Go direct** at `upgrade_bytes_per_sec` or more.
- **Return to the relay** after `idle_timeout_secs` below `idle_bytes_per_sec`.
- In between, stay on the current path, so that it doesn't alternate.

```
            speed >= 500 B/s                 direct path verified
 +---------+ --------------> +-------------+ -----------> +-----------+
 | RELAYED |                 | CONNECTING  |              | UPGRADING |
 |  quiet  | <-------------- | still relay |              |   15 s    |
 +---------+ speed < 500 B/s +-------------+              +-----------+
      ^                                                         | 15 s, peer heard
      |            < 100 B/s for 60 s                           v
      +--------------- or nothing received for 75 s ------- +--------+
                                                            | DIRECT |
                                                            +--------+
```

| State | Data goes via | Keepalive | Hole punching, STUN |
|---|---|---|---|
| Relayed | relay | `proxying` (none) | off |
| Connecting | relay | `proxying` (none) | on |
| Upgrading, Direct | direct | `direct` | off for this peer |

The states aren't stored. Each consolidation derives them from the current endpoint and
the traffic counters. The measuring is in `telio-traversal/src/on_demand.rs`, the
decision in `wg_controller.rs`. New peers start as relayed.

Why it is like this:

- **No messages between nodes.** Both ends see the same traffic, so they decide alike.
  If one is slower, its direct packets make WireGuard switch the other one back to
  direct (tested with the kernel). The next consolidation corrects that.
- **A request from the other side wins** over our own measurement, so small differences
  between the ends don't matter.
- **When our relay is down, a quiet peer stays direct**, as nothing else is left.
- **Verified direct addresses of quiet peers are dropped.** Otherwise the next upgrade
  could use an outdated one, and lose traffic until that is noticed.
- **Keepalives, handshakes and pings need no special handling.** They stay below the
  idle limit, as long as direct paths aren't checked too often: with `direct: 5` they make
  100 B/s, and the path stays open forever (tested). The hub refuses such settings.
  Rejected: recognizing them by size, because a TCP SYN looks like a
  handshake with neptun.
- **Rejected: any packet as the trigger.** One small message every 30 s would keep the
  path open forever.

The limits come from a simulation. At 1000 B/s, typing over ssh stayed on the relay. At
250 B/s, every 3 KB clipboard copy opened a direct path, and the modem was on 60% of the
time instead of 23%.

Things to know:

- **All nodes need it.** Pings from a node without it keep the path direct.
- Slow but delay-sensitive traffic, such as a plain `ping`, stays on the relay.
- `idle_timeout_secs` is at least 15, because relayed packets are ignored for that long
  after an upgrade. `idle_bytes_per_sec` can't be above `upgrade_bytes_per_sec`.
- **A relay connection that died silently is now worse**: a quiet node can't be reached
  until that is noticed, see below.

Tested in the lab, with 5 pings/s as the traffic:

- Direct after 5-7 s, relayed until then, and back on the relay about 70 s after the
  traffic stops. At most 1 of 150 pings was lost on the way to direct.
- Resuming traffic 62 to 74 s after it stopped, so around the return to the relay: none
  of 800 pings lost.
- With kernel WireGuard on the other nodes, with STUN, through a simulated NAT on the
  phone's side, and with the relay killed while direct.
- With `nordderper`, the modem stays on about 70% of the time even so, because of its
  TCP probes every 15 s.

Not tested: real NATs, a real phone, and packet loss.

## Relay TCP keepalive

Decision: `derp.tcp_keepalive` sets our side of the connection as well as the value
requested from the server. Upstream hardcodes our side to 25 s. Unset, it still is 25 s.

- **One setting for both sides**, because the end that probes more often decides how
  often the modem wakes. Rejected: a separate field, which would change the API and the
  bindings without a use for it.
- **The interval between retries stays at 25 s.** It only applies after a probe goes
  unanswered, so it costs nothing while the relay responds.
- **The price is noticing a dead connection later** when nothing is being sent: after
  the idle time plus 25 s, but never before `TCP_USER_TIMEOUT`, 125 s (tested on Linux
  with scaled-down values). Until then others can't reach the node through the relay.
- It has no effect with `poll_keepalive` when the relay supports it, because TCP
  keepalives are then off.

The server decides about its own side. `nordderper` 1.0.8 ignored the request and probed
every 15 s. Upstream `derper` 1.106.8 also ignores it, but defaults to 10 minutes
(`-tcp-keepalive-time`), and sends its own message about every 60 s. Not known: what
Nord's current relays do.

[Our hub](hub.md) sends no TCP probes, and its own message only as often as
`derp_keepalive` says. An idle node behind it got no packet in 62 s, so the 16% above should
get lower. Not measured yet over a longer time.

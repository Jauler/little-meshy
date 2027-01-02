# Battery use

What keeps a phone's modem awake when the mesh is idle, and what we do about it.

## The cost is wakeups, not data

An LTE modem stays at high power for about 10 s after every packet. One small packet
every 10 s costs as much as a constant stream, so judge a change by how long the modem
stays on, not by packets or bytes. Wi-Fi has almost no such tail.

Traffic sent by other nodes wakes the phone just as much, so settings only help when
**all** nodes use them.

Devices get these settings from [the hub](hub.md), and they are its defaults. `Settings` in
meshy-core turns them into the features below. Single pairs of devices can use direct paths
always or never instead, see [below](#always-or-never-for-single-pairs).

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

**On a real phone**, a Pixel 8 with Android 17 and 0.5.0, from 2026-12-31 22:36 for 19 h 22 min,
mostly on mobile data (`dumpsys batterystats`, the history and the app's report):

- The phone used 2129 mAh. Android estimates 5.3 mAh for the app, which is probably too low: it
  had 29 min of 8 h 20 min of modem time, 5.8%, which would be about 40 mAh.
- 313 of 544 wakeups by packets from the modem were for the app, more than for any other.
  4 to 12 per hour in quiet hours, as `derp_keepalive` of 600 s suggests.
- About half of its wakeups, by modem and Wi-Fi, came in 16 series, 11 to 25 s apart and often 5 min
  long. In the report's 2 hours, each unlock made the [clipboard](clipboard.md) ask the laptop. That
  exchange was over 120 B/s, so the pair went direct for the 5 min of `idle_timeout_secs`. That the
  earlier series had the same cause is inferred from their length and from the screen. The clipboard
  doesn't ask any more since then. Any other short exchange still costs as much.
- No switching between direct and relay seen from two other nodes.

**The same phone on mobile data while in use**, 0.5.0, 2027-01-02 14:07 to 17:43: 2 hours of an app
reading from a node over a direct path (15 packets/s), with music from the internet.

- The phone used about 1600 mAh, 426 mA while the node was in use. Android estimates 12 mAh for our
  app in the 6 hours around it, 3 of them for the CPU. By its 5.3% of the modem's time it would be 40.
- Android counts tunnelled traffic for the app that caused it, and only our overhead for us: 13 MB
  of 430 MB. The modem was on all the time anyway, so our keepalives cost nothing extra.
- After the node was switched off, the app's retries kept our handshakes going, and these kept the
  modem on: it went off 9 s after each `CONNECTION_EXPIRED` and on again a second later. 121 mA,
  against about 50 mA in the night before. See `bugs.txt`.

**Names of devices** ([dns.md](dns.md)) make no measurable difference while idle: processor time of
the debug app on a OnePlus 5 (Android 10, Wi-Fi, on a charger), 40 s each, alternating, was 1.9 and
1.1 s with names off, and 0.5 and 1.6 s with names on (2027-01-02, before 0.6.0). Not measured: real
battery use, and the wakeups on mobile data, where every lookup of any app now passes our process.

## Recommended config

libtelio features for **every** node, not only phones, since each node's keepalives wake
the others:

```json
{
  "nurse": null,
  "wireguard": {
    "persistent_keepalive": {"vpn": null, "proxying": null, "stun": null, "direct": 25}
  },
  "derp": {"ping_interval": 125, "tcp_keepalive": 0, "derp_keepalive": 600, "enable_polling": false},
  "direct": {
    "endpoint_interval_secs": 120,
    "on_demand": {"upgrade_bytes_per_sec": 120, "idle_bytes_per_sec": 100, "idle_timeout_secs": 300}
  }
}
```

| Setting | Why | Consequence |
|---|---|---|
| `nurse: null` | Its measurements ping peers. It is on by default in JSON | None for us |
| `proxying: null` | The relay connection needs no WireGuard keepalives. Also stops the retries to offline peers | An idle peer is reported as `connecting` after 3 minutes. Don't show that as offline |
| `stun`, `vpn: null` | The same, for the STUN peer and VPN servers | Behind NAT, a VPN server can't send us anything new after a quiet period, until we send first |
| `on_demand` | Only peers with traffic get a direct path, see [below](#direct-paths-on-demand) | Single small messages stay on the relay |
| `direct: 25` | Only busy peers pay for it, so it can be short | A dead direct path is noticed after 75 s, three times the value |
| `ping_interval: 125` | See [below](#pings-to-the-relay) | An idle dead relay connection is noticed after 140 s, or soon after waking up |
| `tcp_keepalive: 0` | The pings replace it, see [below](#relay-tcp-keepalive) | None |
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
            speed >= 120 B/s                 direct path verified
 +---------+ --------------> +-------------+ -----------> +-----------+
 | RELAYED |                 | CONNECTING  |              | UPGRADING |
 |  quiet  | <-------------- | still relay |              |   15 s    |
 +---------+ speed < 120 B/s +-------------+              +-----------+
      ^                                                         | 15 s, peer heard
      |            < 100 B/s for 300 s                          v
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

- **One ping, but no agreement between nodes.** Both ends see the same traffic, so they decide alike,
  only not at the same moment. Direct packets of the slower one make WireGuard switch the other one
  back to direct. So who moves a peer from direct to the relay sends it one ping there, and
  WireGuard at the other end follows it, even while the checks of a sleeping phone stand still. If
  the ping gets lost and we are pulled back, the next check moves the peer again, with another ping.
  Without the ping, a pair switched for as long as the two disagreed, see
  [past_bugs](past_bugs/quiet-paths-switching.md). Tested with the kernel and neptun on both ends.
- **Bytes counted over more than 10 s are spread evenly.** Nobody reads the counters while a phone
  sleeps, so the keepalives of all that time would look like traffic, and keep the path direct.
  The price: a short burst just before waking up may not count (calculated).
- **A request from the other side wins** over our own measurement, so small differences
  between the ends don't matter.
- **When our relay is down, a quiet peer stays direct**, as nothing else is left.
- **Verified direct addresses of quiet peers are dropped.** Otherwise the next upgrade
  could use an outdated one, and lose traffic until that is noticed.
- **Keepalives, handshakes and pings need no special handling.** They stay below the
  idle limit: with `direct: 25` an unused path had at most 824 bytes in any 10 s (tested).
- **`idle_bytes_per_sec` can't be 0**, or as low as those 824 bytes: the path would keep itself
  open forever. With `direct: 5` even 100 B/s is too low (tested). What counts is the busiest
  10 s, not the average of 23 B/s. The hub refuses such settings.
- **5 minutes until going back**, so that in practice only the timer ends a direct path: three
  keys typed over ssh within 10 s start it again. It was 60 s, so that the phone's
  modem could sleep sooner.
  Rejected: recognizing them by size, because a TCP SYN looks like a
  handshake with neptun.
- **Rejected: any packet as the trigger.** One small message every 30 s would keep the
  path open forever.

**The limit is 120 B/s, so 1.2 KB within 10 s**, because light use such as ssh should be direct.
It was 500, from a simulation with invented ssh traffic. Measured through WireGuard, with a
round trip of 120 ms:

| Use | Average over 10 s |
|---|---|
| One key and its echo, OpenSSH 9.2 | 350 bytes, so 35 B/s |
| Short commands with pauses, OpenSSH 9.2 | 459 B/s in the median, up to 979 |
| Short commands with pauses, OpenSSH 10.0, which hides the typing speed with extra packets | 5224 B/s in the median |
| `ls`, `w` or `pwd` every 20 s, OpenSSH 9.2 | up to 211 B/s |
| A log with a new line every 2 s | 144 B/s |
| Idle ssh, with `ServerAliveInterval` 30 | up to 35 B/s |

- **The price**, as the share of time that a phone's modem is on (calculated):

  | Use | 500 B/s, 60 s | 120 B/s, 60 s | 120 B/s, 300 s |
  |---|---|---|---|
  | 2 minutes of ssh every 30 minutes | 24% | 24% | 33% |
  | 3 KB every 10 minutes | 17% | 25% | 51% |
  | 3 KB every 2 minutes, such as a shared clipboard | 23% | 60% | 85% |

  From 250 down to 120 B/s nothing changed in that calculation.
- **It rarely alternates, though the two limits are close**, because going back takes 5 minutes
  in a row below the lower one. Even with 60 s, random traffic of 90 to 150 B/s went direct less
  than once per hour and stayed there (calculated).
- **Not lower:** at 100 B/s a single message of 1 KB opens a direct path, and it would leave
  no distance to `idle_bytes_per_sec`.

Things to know:

- **All nodes need it.** Pings from a node without it keep the path direct.
- A plain `ping` once per second is 256 B/s, so it goes direct after a few seconds.
- A hub on which someone has saved settings keeps its old limit, see [hub.md](hub.md).

### Always or never for single pairs

Each peer has a mode in libtelio's mesh configuration, `direct_mode`: on demand, always or
never. Also our patch. The hub sends it with the network, the same to both ends.

- **It replaced a setting for whole devices.** There, one device with "always" woke all others.
  Now only the two devices of the pair pay for it: the checks of a direct path every 25 s, each of
  which keeps a phone's modem on for about 10 s.
- **It's part of the peer and not of the features**, because libtelio applies changes to peers
  while it runs. Features need a new tunnel, which interrupts every connection.
- **"Always" adds a keepalive through the relay**, only for that peer and only until the path is
  direct. libtelio looks for a direct path only once a peer is connected, and without traffic
  nothing else connects it (seen in E2E). It uses the interval for direct paths, unless
  there is one for relayed ones.
- **While a pair can't connect directly, "always" keeps trying**, so the keepalives and STUN
  stay on. That costs as much as a direct path.
- **"Never" also ignores the other end's requests**, and holds while the relay is down.
- **`on_demand` has to be on**, or libtelio ignores the modes.
- **Both ends need a version that knows the modes.** An older one treats every pair as "on
  demand": it keeps moving an "always" pair back to the relay, and keeps trying to go direct
  with a "never" pair (read in code).
- **While the two ends have different modes, the path can switch every 5 s**: "always" asks for a
  direct path, "on demand" moves the idle pair back (seen in E2E). It ends when both have asked
  the hub, after 5 minutes at most, so we don't handle it. It can cause a report of a flapping path.
- `idle_timeout_secs` is at least 15, because relayed packets are ignored for that long
  after an upgrade. `idle_bytes_per_sec` can't be above `upgrade_bytes_per_sec`.
- **A relay connection that died silently is now worse**: a quiet node can't be reached
  until that is noticed, see below.

Tested in the lab, with 5 pings/s as the traffic:

- Direct after 5-7 s, relayed until then, and back on the relay about 70 s after the
  traffic stops, with the timeout of 60 s from then. At most 1 of 150 pings was lost on the way to direct.
- Resuming traffic 62 to 74 s after it stopped, so around the return to the relay: none
  of 800 pings lost.
- With kernel WireGuard on the other nodes, with STUN, through a simulated NAT on the
  phone's side, and with the relay killed while direct.
- With `nordderper`, the modem stays on about 70% of the time even so, because of its
  TCP probes every 15 s.

Not tested: real NATs, a real phone, and packet loss.

## Pings to the relay

Decision: the device pings the relay after receiving nothing for `ping_interval` seconds, and
connects again when nothing comes within 15 s. Our patch, in `telio-relay/src/derp/ping.rs`.
It replaces the TCP keepalive, whose timer in the kernel stands still while a phone sleeps.

- **The device asks, not the relay**, because only the device can connect again, and because it
  only asks while it's awake anyway. The relay would wake it.
- **The silence is measured in real time, the 15 s only while awake.** So a ping is due within
  5 s after waking up, but an answer that came during the sleep isn't too late.
- **Anything received counts.** The hub drops packets when too many are waiting, answers too.
- **One ping, not several.** They would wait behind each other in the same TCP connection.
- **One ping right after connecting**, which tells the hub that this device answers pings.
- **The pauses between attempts to connect count time asleep too**, and have a random part, so
  that not all devices come at once after the hub was gone.
- **It can't make things worse for a hub that is too slow to answer**: a device connects again at
  most every 140 s.
- **The price:** a ping is often due when a phone wakes up for something else, while the TCP timer
  would have slept on. At most one per `ping_interval`, and it never wakes the phone. Not
  measured on a phone yet.
- Rejected: libtelio's `poll_keepalive`. Its timer sleeps as well, a missing answer has no
  effect, and it needs a relay that knows the state of all peers.

**The relay asks as well**, but only to know who is gone: when a device was silent for
`derp_keepalive`, it gets a ping instead of just a message, so it's woken as often as before.
See [hub.md](hub.md#the-relay).

## Relay TCP keepalive

Only used when the pings above are off (`relay_ping_secs` = 0), and by devices up to version
0.3.0. Never both off, or nobody would notice a dead connection.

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
- **125 s, and not 600 s as at first.** On 2026-12-30 a phone was shown as disconnected after
  deep doze. Awake for 3 minutes, it still held a dead connection, because nothing had been
  sent on it. A Linux node was unreachable for 9 minutes, it seems for the same reason.
  Shorter than `TCP_USER_TIMEOUT` gains little, as nothing is dropped before that. The price
  is one more probe every 125 s on an idle phone. With a 10 s modem tail that's up to 8% more
  time with the modem on (calculated, not measured; the 16% above are with 600 s).
- **It probably doesn't help during doze**: the timer stands still while the processor sleeps, and
  counts from when the phone is awake. Android can also block the app's network then, but in forced
  deep doze it didn't on two phones ([clipboard.md](clipboard.md)). A real night wasn't tested.
- 0 turns it off on our side.
- It has no effect with `poll_keepalive` when the relay supports it, because TCP
  keepalives are then off.

The server decides about its own side. `nordderper` 1.0.8 ignored the request and probed
every 15 s. Upstream `derper` 1.106.8 also ignores it, but defaults to 10 minutes
(`-tcp-keepalive-time`), and sends its own message about every 60 s. Not known: what
Nord's current relays do.

[Our hub](hub.md) sends no TCP probes, and its own message only as often as
`derp_keepalive` says. An idle node behind it got no packet in 62 s, so the 16% above should
get lower. Not measured yet over a longer time.

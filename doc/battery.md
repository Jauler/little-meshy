# Battery use

What keeps a phone's modem awake when the mesh is idle, and what we do about it.

## The cost is wakeups, not data

An LTE modem stays at high power for about 10 s after every packet. One small packet
every 10 s costs as much as a constant stream, so judge a change by how long the modem
stays on, not by packets or bytes. Wi-Fi has almost no such tail.

Traffic sent by other nodes wakes the phone just as much, so settings only help when
**all** nodes use them.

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
    "persistent_keepalive": {"vpn": null, "proxying": null, "stun": null, "direct": 100}
  },
  "derp": {"tcp_keepalive": 600, "derp_keepalive": 600, "enable_polling": false},
  "direct": {"endpoint_interval_secs": 120}
}
```

| Setting | Why | Consequence |
|---|---|---|
| `nurse: null` | Its measurements ping peers. It is on by default in JSON | None for us |
| `proxying: null` | The relay connection needs no WireGuard keepalives. Also stops the retries to offline peers | An idle peer is reported as `connecting` after 3 minutes. Don't show that as offline |
| `stun`, `vpn: null` | The same, for the STUN peer and VPN servers | Behind NAT, a VPN server can't send us anything new after a quiet period, until we send first |
| `direct: 100` | Every direct peer costs wakeups | A dead direct path is noticed after 300 s, three times the value. Some carriers may drop the path sooner than 100 s (not tested) |
| `tcp_keepalive: 600` | See below | An idle dead relay connection is noticed after about 10 minutes |
| `derp_keepalive: 600` | Asks the relay to send less often | The relays we tested ignore it |
| `enable_polling: false` | It only turns off `proxying` keepalives, which are off already | None |
| `endpoint_interval_secs: 120` | STUN polls this often while a connected peer is relayed | Finding a new endpoint can take longer. Above 120, starting meshnet fails (read in code) |

- Don't use `enable_battery_saving_defaults`: it keeps direct peers at 10 s.
- Upstream `derper` has no WG-STUN, which libtelio needs to connect directly through
  NAT. With it, add `"providers": ["local"]` to `direct`, as we did in the lab.
- Call `notify_network_change` when the network changes. With these long intervals
  nothing else notices it soon.
- `direct` is the main cost left, and a compromise. Closing idle direct paths would
  allow a short value again.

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

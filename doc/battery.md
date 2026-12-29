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

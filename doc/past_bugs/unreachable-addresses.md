# Nodes were told to use an address they can't reach

Found 2026-12-30, when `test_the_others_find_and_use_a_service` failed on GitHub. A bug in libtelio,
fixed in our patch "Ping from the address that is tested".

**Seen:** a node with addresses in several networks could send to the others directly, but nothing
from them arrived. It got better after 5 s, with the next keepalive. Before that, the same had been
seen on a laptop with Docker, see [old-ping-answers.md](old-ping-answers.md).

**Root cause:** libtelio tests each of our addresses with a ping, but all pings took the same path.

1. The local provider has one UDP socket for all addresses, bound to `0.0.0.0`. Linux chooses the
   source address by the destination. So the ping for `10.79.1.3` left from `10.77.0.132` as well.
2. The peer answers to where the ping came from. The answer says which address that was, but
   `handle_pong_rx_event` skips that check when the pong comes from a "local" or UPnP socket.
3. So all our addresses counted as working. They have the same score, and one is picked by chance.
4. We asked the peer to use it. A request from the other side wins over what the peer has found out
   itself, which was right in this case.
5. Our packets still arrived, and the first one showed the peer the right address, as WireGuard
   answers to where the last valid packet came from. Until then the path only worked one way.

**Proof:** the logs of that run. `kernel2` got all three pings from `10.77.0.132`, and `kernel1` then
asked it to use `10.79.1.3`. The three TCP packets that `kernel2` sent there are in its counters, and
not in those of `kernel1`. `test_gateways_are_only_reached_where_they_can_be` shows it on purpose.

**Fix:**

- **A ping for a local address leaves from that address and over its interface,** with `IP_PKTINFO`
  for each packet, so there is still only one socket. If the answer can't come back, there is none.
- **Only the local socket tests local addresses.** Those of STUN and UPnP sent pings for them too, and
  the answers counted.
- **Pings that only open the way for the peer have a session of their own.** They had any of ours, so
  an answer could confirm an address that wasn't tested.

Only on Linux and Android. Elsewhere the system still chooses.

**Both the address and the interface are needed.** Tried in a network namespace: with only the address,
a NAT rule like Docker's replaces it on the way out, and the wrong one passes. With only the interface,
Linux picks one of its addresses, so a second one there isn't tested.

**Rejected:**

- **Comparing the address in the answer with our others:** a smaller change, but it only notices that
  the wrong path was tested, and never tests the right one. With Ethernet and Wi-Fi in the same
  network, only one of them could ever be used.
- **Always comparing it, without the exception:** breaks nodes behind NAT, where the peer sees the
  address of the router.
- **One socket per address:** they would have to follow every network change, and stay out of the
  tunnel on Android.

**Side effects:** an address that fails is tried again after 2 s, then less and less often, up to every
2 minutes, but only while the pair wants a direct path. On a phone with Wi-Fi and mobile data at once,
that ping goes over the modem.

**Learned:** a check has to take the same path as what it stands for.

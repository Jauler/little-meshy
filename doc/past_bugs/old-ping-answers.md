# No connection for over a minute after the switch to a direct path

Found 2026-12-30 with a report from the timer. A bug in libtelio, fixed in our patch
"Ignore pongs of old pings".

**Seen:** a laptop and the timer talked over the relay, switched to a direct path, and then nothing
arrived in either direction for 78 s. After that they found the right path by themselves.

**Root cause:** the laptop took an old answer for a new one.

1. To check a path, libtelio pings the addresses of the other node and waits for a pong. The STUN
   provider has its own socket for that, and doesn't read it while it's paused. With direct paths
   on demand it's paused nearly always.
2. Pongs that come late, or during a pause, stay in the socket. There were 17 KB of them on the
   laptop when we looked.
3. On resume the oldest one was read first. It came from `10.73.0.3`, an address in another VPN
   that the timer had had before. Its session was still known, and nothing checked its age.
4. The laptop sent to that address, and told the timer to use the laptop's address of that session,
   which belonged to a Docker network. The timer believed it. Neither address worked.
5. libtelio gives up a silent direct path only after 75 s.

**Proof:**

- The laptop's log. STUN resumed at 15:01:18.413, the pong from `10.73.0.3` was read at 18.414,
  and it switched at 18.417. In that round it had pinged only the timer's two current addresses,
  and the timer's log has no pong from the old one.
- At 15:02:38, after the next pause, 11 pongs were read within 1 ms. The last pings before were
  25 s old.
- `new_pongs_are_found_behind_old_ones_after_a_pause` in `stun.rs` fails without the fix.

**Fix:**

- **A pong counts only for 10 s after its ping,** as long as a check waits for it. The ping carries
  the sender's own time, which the other node copies into the pong. So clocks of two nodes are never
  compared, and nodes without the fix can be on the other end. The time comes from a clock that is
  never adjusted and also runs during sleep.
- **On resume, everything in the socket is read at once.** Pauses can follow each other within 5 ms,
  so some packets were left each time, and new pongs waited behind old ones.

Only the node with the fix is protected. If the other one takes an old pong, it still asks this
one to switch.

**Rejected:**

- **Throwing away all packets on resume:** pings are also sent during a pause, up to 5 s before it
  ends, so good pongs would be lost.
- **A limit of 5 s:** too close to those 5 s, for the same reason.

**Explanations that were wrong:** an outdated stored result of an earlier check, and a pong that
really came through the other VPN at that moment. Its address suggested both.

**Learned:**

- A socket that nobody reads is a queue of old news. Whoever pauses reading has to deal with that.
- The other node's address and ours are checked together only if the ping came from ours. libtelio
  skipped that when the pong came from a "local" socket. That made it worse here, and was fixed later, see
  [unreachable-addresses.md](unreachable-addresses.md).

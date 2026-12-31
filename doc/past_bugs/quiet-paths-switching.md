# A quiet pair switched between direct and the relay for minutes

Found 2026-12-31 in the logs of one night with a sleeping phone. A gap in our own patch "Connect
directly only to peers with enough traffic", fixed in libtelio, "Ping a peer after moving it to the
relay".

**Seen:** a Linux machine moved a quiet phone to the relay, and was back on the direct path seconds
later, several times in a row. That can wake the phone needlessly, and cause a
[report](../reports.md) of a flapping path.

**Root cause:** the end that moves to the relay did so silently.

1. Relayed peers have no keepalive, so the first end sends nothing through the relay after moving.
2. The other end notices nothing. It goes on with its keepalives on the direct path until its own
   time without traffic is over. The two times can be minutes apart: a phone's checks stand still
   while it sleeps.
3. WireGuard sends to where the last valid packet came from. So each of those keepalives moves the
   first end back to the direct path, until its next check 5 s later at most.

**Proof:**

- The night's logs. The machine moved the phone three times within 90 s. The bytes sent to it stayed
  the same all that time, and those received grew by 32 before each return: one keepalive.
- `test_both_ends_of_a_quiet_path_return_to_the_relay`, with idle times of 15 s and 2 minutes at the
  two ends. All four combinations of kernel and neptun behaved alike:

  | | Without the ping | With it |
  |---|---|---|
  | Moves per peer in 40 s, checks every 5 s | 9 | 1 |
  | Moves in 100 s of two nodes with two peers each, keepalives every 25 s | 10 and 11 | 2 and 2 |

**Fix:** one ping through the relay after each move from direct to the relay. WireGuard at the other
end follows it, also while the checks there stand still.

- **It's sent after the new endpoint is set,** or it would take the direct path.
- **It isn't repeated.** If it gets lost, the next keepalive of the other end pulls us back, and the
  next check moves the peer again, with another ping.
- **It doesn't count as enough traffic to go direct:** at most 732 bytes in any 10 s around a move with
  the default limits, which are 1000 and 1200.

**What it doesn't change:**

- **Lost packets.** There were none before either, neither with continuous traffic nor with a small
  ping every 3 s from both ends. Such traffic also makes the other end follow, so only silent pairs
  went on switching. What the ping saves is needless switches, which can wake a phone and cause
  reports. How much battery that is wasn't measured.
- **A dead direct path** is given up as late as before.
- **For 15 s after an upgrade the other end ignores relayed packets,** the ping too. A pair that is
  told to leave the direct path in that time still switches until they are over: 5 moves within 20 s,
  then both were on the relay.
- **Two ends with different modes** go on switching, see
  [battery.md](../battery.md#always-or-never-for-single-pairs). That was another cause of the same
  symptom, after a device joined again, and is in `bugs.txt`.
- **A crashed `meshyd` with kernel WireGuard:** the kernel goes on sending keepalives, so the others are
  pulled back every 25 s until it runs again.

**Also fixed, but not proven as a cause:** the traffic meter took all bytes of a long sleep as traffic
of the last 10 s. Then keepalives alone could keep a path direct, and the two ends would disagree for
longer. libtelio now logs which traffic makes a quiet peer busy again, so the next night will show it.

**Learned:**

- **A decision that both ends make alone still has to be visible to the other one.** "Both see the same
  traffic" was true, but not at the same time.
- **The same symptom had two causes.** The other one looked like this bug, but the ping doesn't help
  there. It took a test for each to tell them apart.
- **Check the limits of a test first.** In the first try, one node never left the direct path: three
  checks of it had fallen into one window, 36 bytes above the limit.

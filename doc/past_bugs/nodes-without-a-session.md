# Two nodes without a session after a start

Found 2026-12-30. Fixed in libtelio, `telio-proxy` and `telio-wg`.

## Seen

`test_nodes_work_without_the_hub` sometimes failed on GitHub: kernel1 and kernel2 couldn't
ping each other after the hub stopped. Both had been restarted 25 s earlier and called each
other connected, but had never finished a handshake. Runs 52606922211 and 52617772545.

## Root cause

Two things together. The first alone costs 5 s, the second makes it up to 30 s.

**1. libtelio lost the answer to its first handshake.** It connects to the relay about 50 ms
before it knows WireGuard's port. The peer's answer arrives in between, and the proxy couldn't
pass it on. There were two variants:

- The port was unknown: "WG listen port not known" in the log, and the packet was dropped.
- The interface wasn't up yet. The kernel then reports port 0, and libtelio took that for a
  real one. Sending to it failed with "Invalid argument", which also made the proxy replace
  the peer's socket again and again for about 20 s.

**2. Both kernels then tried again at the same moment, over and over.** When both ends send an
initiation at once, each replaces its own handshake with the other's, and refuses the answer
to its own. The 5 s keepalive keeps them in step: the crossing packets restart that timer on
both ends at the same moment, and the kernel rounds it to a coarse grid (256 ms at 250 Hz),
which hides the few ms between them. WireGuard's random delay before a retry doesn't help,
as the keepalive comes first.

## Proof

- Byte counters in the log on GitHub: in every round both ends received an initiation (148
  bytes) and sent an answer (92 bytes), and never accepted one.
- Pairs of plain kernel WireGuard, without our code, whose first answers were dropped by a
  firewall, 40 per row:

  | Keepalive | First answer | Session after (median) | Not after 15 s |
  |---|---|---|---|
  | 5 s | arrives | at once | 0 |
  | 5 s | lost | 20.6 s | 25 |
  | 6 s | lost | 5.3 s | 0 |
  | 25 s | lost | 5.3 s | 0 |

- `meshyd` on two kernel nodes, the second started 2 s after the first. Before: the answer was
  lost in 20 of 20 starts, and a session took over 5 s each time. After: 0 of 36, and all had
  a session as soon as both ran. With only the first variant fixed, 4 of 18 still took over 15 s.

The log of the first failure is too short to show the lost answer. The second shows it.

## Fix

- The proxy keeps up to 128 packets until the port is known for the first time.
- Port 0 from the kernel means "no port". The parser for the text protocol already did that.

## Who was affected

Every start with a relay and kernel WireGuard could lose 5 s. Getting stuck needs a 5 s keepalive, which
only the E2E tests use; the default is 25 s.

If both ends start at the very same moment, their handshakes can still cross. That is
WireGuard itself, and why the tests start nodes with `one_by_one`.

## Learned

- **"Connected" in libtelio only means that bytes arrived.** Look at the last handshake.
- **Two wrong explanations came first**: nodes starting at the same moment, and both moving to the
  direct path at the same moment. Each fit what was seen, and starting them 2 s apart even
  made failures rarer. Only the full log of a failed run and counting bytes told them apart.
- **A fix that removes the proven cause can leave a second one.** The many restarts showed the
  port 0 variant, the test alone wouldn't have.
- **A fix can break a test that relied on the bug being slow.** `test_direct_paths_only_while_busy`
  failed after this one: the test before it now ended 5 s earlier, while kernel2 was still
  connecting, and kernel2 then connected to the already restarted kernel1. Tests have to
  wait until all nodes are connected again before they end. The repeats of the two tests
  alone all passed; only the full run showed it.

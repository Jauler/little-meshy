# Two Linux machines never connected directly

Found 2026-12-30 with v0.2.0 on real devices. Fixed in libtelio, `peer_state()` in
`wg_controller.rs`.

**Seen:** two Linux machines in the same LAN stayed on the relay with any amount of traffic, at
120 ms instead of about 5. Each of them went direct with every phone.

**Root cause:** a peer counts as disconnected when nothing came for three keepalive periods. By
default relayed peers have no keepalive (`keepalive_relayed_secs: 0`), which the kernel reports
as 0, and three times 0 s are always over. A disconnected peer isn't upgraded, though both ends
had found and checked a direct path. With neptun it worked, and one such end is enough, as the
other one accepts its request.

**Proof:** littleworker's debug log said "Connections seems to be dead, forcing proxied EP" for
a peer that had answered 150 ms before. A unit test with a keepalive of 0, and the E2E test
with two kernel nodes, both failed before the fix and pass with it.

**Fix:** without a keepalive, the period for direct connections counts.

**Learned:**

- **0 and "none" mean the same to us, but not to libtelio.** Check both when a setting turns
  something off. Which one comes back depends on the adapter.
- **Test pairs, not nodes.** The E2E test for busy peers used one kernel and one neptun node, so
  all adapters were covered, but not two kernel nodes with each other.

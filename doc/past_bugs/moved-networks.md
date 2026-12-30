# A device was cut off when a network got another gateway

Found before the release that brought the routing table.

**Seen:** in an E2E test, the phone had no connection to anybody after a route got another
gateway. Its log repeated "Runtime error occurred within WireGuard wrapper Failed to execute".
The same test had passed in the run before.

**Cause:** libtelio changes its peers one by one, in the order of a hash set, which is random
(`consolidate_wg_peers` in wg_controller.rs). If the new gateway comes first, both have the
network for a moment. `add_peer` in wg.rs refuses that ("Dublicate Allowed IPs detected"), and
an error inside of a libtelio task ends the task. So its WireGuard is gone for good, and every
later call fails with `ExecError`. It's the same code for the kernel's WireGuard, so it isn't
only about phones.

**Proven:** by the log of the phone, and by `networks_can_move_to_other_peers` in `meshy-telio`,
where two gateways exchange their networks. That fails in every order, and did so without the
fix.

**Fix:** `Worker::apply` in `meshy-telio` compares with what libtelio's peers have. If a network
is still at another peer, it first applies the mesh without that network, then all of it.

**Learned:**

- Any error that libtelio returns from inside of a task leaves that task dead. "Will try again"
  doesn't help then, only a new start does.
- With two peers, a wrong order comes up half of the time. A test that passed once says little
  about such code; exchanging two things covers both orders.

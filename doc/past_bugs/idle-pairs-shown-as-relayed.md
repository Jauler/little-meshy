# Quiet pairs were shown as relayed instead of idle

Found 2026-12-30 on GitHub, in run 52763695118. A bug in our E2E tests, fixed in `test_linux.py`.

**Seen:** `test_a_dead_relay_connection_is_replaced` failed with "not within 60 s: nobody talks",
the first time it ran on GitHub. It hadn't cut the relay connection yet: it was still waiting for
all pairs to be idle. kernel1 showed neptun1 as "relay", and kernel2 showed neptun2 the same way.

**Root cause:** the test before it ended too early.

1. `test_the_relay_is_used_while_udp_is_blocked` blocks UDP on two nodes, and then waited only
   until these two were direct again. The other pairs were still looking for a direct path.
2. The next test changes the settings, so each node starts a new tunnel, one every 2 s. Until its
   turn, a node keeps the old settings, with permanent direct paths.
3. Such an old node found its direct path to an already restarted one, and pinged it to open the
   path. That made a new session.
4. libtelio counts a peer as connected for 180 s after the last packet from it. So the restarted
   node showed "direct", then "relay", and "idle" would have come after 3 minutes.

**Proof:**

- The log on GitHub. kernel1's new tunnel had received 0 bytes from neptun1 until 13:58:41.67.
  neptun1 switched to the direct path at that moment, 2 s before its own restart. The same
  happened between kernel2 and neptun2 at 13:58:42.42.
- Forced on littleworker: UDP blocked on kernel1 until neptun1 fell back to the relay, then the
  settings changed at once. It failed the same way in 1 of 5 runs without the wait, and in 0 of 5
  with it. Alone, that is too few to prove the fix; the log is the stronger part.
- Just repeating the two tests there didn't show it: 6 of 6 passed without the wait too, though
  in all of them a pair wasn't direct yet. It needs a switch within the 2 to 6 s in which some
  nodes have restarted and others haven't.

**Fix:** the test waits until all nodes are direct again, not only its two.

**Learned:**

- **The test that fails isn't always the one that is wrong.** The new test and the new relay ping
  were the obvious suspects. The time at which the test before ended showed more.
- **The rule was already in [testing.md](../testing.md)**: a test that restarts nodes ends by
  waiting until all are connected again. The old test broke it without harm, until another test
  followed that needs quiet pairs.
- **The end of the log in a failure's report is too late.** It shows the cleanup. The complete logs
  are in the artifact of the run.
- "relay" can be up to 3 minutes old for a peer that is quiet. That is in `bugs.txt`, and also true
  outside the tests.

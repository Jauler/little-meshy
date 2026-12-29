# Direct connections took 25 s longer

Fixed in libtelio, "Look for endpoints as soon as WireGuard has a port".

**Seen:** after a start, nodes used the relay for about 25 s, though a direct path was there.

**Root cause:** libtelio looks for its own endpoints once at start. WireGuard's port isn't
known yet at that moment, so the search fails, and the next one only came with the regular poll.

**Fix:** search again when the port becomes known.

**Learned:** at start, WireGuard's port comes later than everything else. This is the same gap
as in [nodes-without-a-session.md](nodes-without-a-session.md); check it first when something only goes
wrong right after a start.

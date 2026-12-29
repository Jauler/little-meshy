# Membership and discovery

Status: decided, not implemented. Everything about Nord's API below comes from client
code (`clis/tcli/src/nord.rs`) and libtelio's test mock unless noted. **It has not been
tried against the real API yet.**

## Decision

- **Nord provides membership, relays and STUN**, used as they are. little-meshy replaces
  the NordVPN app's Meshnet on the owner's devices.
- **There is no admin node, and no election.** Nodes arrange everything else directly
  with each other over the mesh.
- **The source of the peer map is replaceable** in `meshy-core`. A file is the second
  source, used by the tests.

Finding each other's addresses needs nothing from us: libtelio exchanges them through
the relay once two nodes know each other's keys.

| Need | Source |
|---|---|
| Members, keys, mesh IPs, relay list | Nord's API |
| Relays, plain STUN, STUN over WireGuard | Nord |
| LAN subnets, capabilities, services | Announced between nodes |
| Permissions | Each device, locally |

**We can't extend Nord's side, so extensions go into our nodes.** That is why the API
having no field for LAN subnets doesn't matter.

## Rules

- **Being a member gives no access by itself.** LAN access, files, clipboard and
  terminal are each allowed on the device that offers them.
- **Accept only announced subnets that are allowed for that peer** in local config.
  Otherwise any member could attract our traffic by announcing a network.

## The 10-device limit

Nord allows 10 devices (from the project owner), and 7 were in use in December 2026.

- Keep the key and machine ID across restarts and upgrades. Registering again may use
  another slot.
- Offer `unregister`, and a way to list and remove registrations of dead devices.
- When the limit is reached, say so and list the devices.
- Tests never use the real API, so they never take slots.
- Use one node per network and route to the rest, see [lan-routing.md](lan-routing.md).
- A device running both the NordVPN app's Meshnet and little-meshy probably takes two
  slots, so replace devices a few at a time.

## Known costs

- There is no mailbox: both devices must be online to exchange anything.
- Nord decides who is a member, and every device needs an account token.
- If the API changes, we have to follow.

## Alternatives considered

- **`meshy-admin` on a VPS** (own membership, relay and web page). No device limit and
  full control, but it needs our own relay setup, a responder for STUN over WireGuard,
  which `derper` lacks, and a public server to protect. **This is the way out if the
  limit becomes a problem.** Devices would have to join again. If it's built: nginx with
  basic auth for the web page, tokens per device for the node API, and `derper` asking
  the admin which keys to accept.
- **A signed member list shared between nodes**, without a server. Safer against a
  hacked server, but we'd still need relays, and removals spread slowly.
- **An elected admin among the nodes.** Little is left for it to do. Every node knows all
  its peers and can show an overview itself. Election also has to handle nodes that
  can't see each other. If something central is needed, name a machine in the config.

## To check against the real API

- Registration, the peer map and the relays work with our client.
- Whether a registration expires.
- Whether registering the same machine again reuses its slot.
- Whether little-meshy and NordVPN app devices can reach each other, which would make
  the replacement gradual.

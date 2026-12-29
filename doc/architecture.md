# Architecture

Status: decided, not implemented yet.

## Three layers

```
 OS integration   Linux: meshyd (Rust)  |  Android: app (Kotlin), later
   tunnel, addresses, routes, firewall, NAT, clipboard, file access
        | capabilities, events            ^ wanted OS state
        v                                 |
 meshy-core       runs libtelio, identity, peer map, services (files, clipboard...)
        | whole mesh config               ^ peer states
        v                                 |
 libtelio         network transport: WireGuard, direct paths, relays
```

| Layer | Owns | Must not |
|---|---|---|
| libtelio | Providing and maintaining the network transport | Know about services or our OS setup |
| `meshy-core` | Running libtelio, identity, peer map, services | Contain OS-specific code |
| OS integration | Everything that differs per platform, and what is possible there | Talk to libtelio or Nord |

**Why:** Linux and Android differ in almost everything around the tunnel, but the mesh
and the services should behave the same on both.

## Rules

- **Core decides what, the OS layer decides how.** Core hands over the whole wanted OS
  state, just as it hands libtelio a whole config. There are no "add route" calls.
- **The OS layer defines what's possible.** It reports its capabilities when it starts.
  Core offers only what they allow, and logs what it leaves out and why.
- **Services live in core.** They use the OS layer for things like reading the clipboard
  or saving a file, and mesh IPs to reach other nodes.
- **Every layer keeps the requested state and consolidates it**, as described in
  [libtelio.md](libtelio.md#core-principle). Changes trigger it, with a periodic check
  as a safety net.
- The boundary between core and the OS layer is a Rust trait defined in core. Add to it
  when a service needs something, not in advance. A fake implementation makes core
  testable without root.

Where does new code go? If it would be the same on Android and Linux, core. If not, the
OS layer. Change libtelio only if neither can do it.

## Expected platform differences

Assumed, not tested:

- Android without root can't route a LAN for others, or read the clipboard in the
  background.
- A root daemon on Linux can't reach the desktop clipboard without a helper in the
  user's session.

## Tunnel creation

This is the one place where the layers don't separate cleanly:

- **Android:** the OS layer creates the tunnel through `VpnService` and passes the file
  descriptor down to libtelio.
- **Linux:** libtelio creates the interface, because its kernel adapter can't take an
  existing one (`set_tun` in `linux_native_wg.rs` returns `UnsupportedAdapter`). The OS
  layer picks the name and adapter, and cleans up leftovers.

## Android decisions

- **No Google Play services**, directly or through a library, so the app also works on
  phones without them. The build fails if one gets in. This rules out Firebase push
  messages for waking the app; anything like that has to go through the mesh.

## Linux decisions

- **Use kernel WireGuard where available** (`linux-native`), and fall back to userspace
  `neptun` only when the kernel lacks it. Report other errors, such as missing
  permissions, instead of hiding them behind the fallback. Android uses `neptun`.
- **A kernel interface outlives a crashed process.** Remove a leftover before starting,
  but only if it's a WireGuard interface with our key.
- **Use netlink for system changes.** It reports when a route, rule or address changes,
  so consolidation can react at once, and returns proper error codes. Rejected: running
  the `ip` command, which needs the binary and polling.
- Routes go in their own table. See [lan-routing.md](lan-routing.md) for why, and for
  forwarding, NAT and access control.

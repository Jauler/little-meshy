# Testing

Status: decided, not implemented yet. "Tried" means it was run by hand on the
development machine (Debian 12, kernel 6.1, x86_64, KVM).

## Levels

| Level | Covers | Runs |
|---|---|---|
| Core unit tests | All logic in `meshy-core` | Every change |
| OS layer tests | Decisions, and system calls against a real kernel | Every change |
| Linux E2E | Several nodes, relay, NAT | Every change |
| Android E2E | The same network, with an Android node | Before merging Android or core changes |
| Windows E2E | Later | Later |

Test at the lowest level that can catch the problem. E2E shows that the parts work
together; it isn't the place to cover branches.

## Core: fully covered by unit tests

Everything core talks to sits behind a trait with a fake: libtelio, the OS layer, the
source of the peer map (Nord's API or a file) and the clock. No unit test needs root,
a network or real waiting.

- Measure coverage, and fail the build when it drops.
- The only exception is the thin code that calls the real libtelio. Keep logic out of
  it. E2E covers it.
- For consolidation, always test that a second run with nothing changed does nothing,
  and that a failed step is retried.

If something in core is hard to unit test, it probably belongs behind one of the traits.

## OS layer: as much as makes sense

Split deciding from doing. Comparing requested with actual state and choosing the
actions is plain logic, so unit test it. The code that carries the actions out should
be small.

On Linux, test that code against the real kernel in a throwaway namespace. Tried with
`unshare -rn`, without root or Docker and without touching the host: creating a kernel
WireGuard interface and a tun device, adding an address, a route in our own table and
the fwmark rule. This needs unprivileged user namespaces, and the `wireguard` module
already loaded.

## E2E

Docker Compose, with scenarios in Python and pytest as in libtelio's `nat-lab`. A
scenario shouldn't care which OS a node runs, so the same one can run on all of them.

First scenarios: ping directly, ping through the relay with direct UDP blocked, restart
keeps the identity, recovery after a crash.

Keep it isolated from the internet: own relay, and the peer map from a file.

### Android

Tried: the Android 11 emulator (`google_apis`, x86_64) headless in a container. A small
app created a tunnel through `VpnService`, and ping through it worked. The guest also
reached another container over ICMP and UDP. Boot took about 35 s, the whole run 66 s,
and memory about 3 GB. libtelio on Android has **not** been tried.

- It is a virtual machine inside the container and needs `/dev/kvm`.
- The Android SDK can be mounted read-only, with the virtual device created inside the
  container. Nothing needs to be installed in the image except libraries and a JDK.
- Flags used: `-no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect`.
- VPN consent without tapping: `adb shell appops set <package> ACTIVATE_VPN allow`.
- `sys.boot_completed` comes before the network is up. Wait for a route as well.
- Keep a reference to the `ParcelFileDescriptor` of the tunnel for as long as it's used.
  Otherwise the garbage collector closes it, and the tunnel disappears.
- The guest is behind the emulator's own NAT. That is a useful case, but other nodes
  can't reach it directly. `nat-lab` bridges it with a TAP interface where that matters.

### Windows

Not tried. `nat-lab` runs it with [dockur/windows](https://github.com/dockur/windows),
also a virtual machine that needs `/dev/kvm`, with 4 GB of memory and 2 cores.

Android and Windows are heavy, so run one at a time on a development machine.

### Rejected

- **redroid** (Android without a virtual machine) needs `binderfs`, which Debian 12's
  kernel doesn't have. It would also run on the host's kernel instead of Android's.

## What still needs real devices

Battery use, switching between Wi-Fi and mobile data, manufacturer restrictions on
background apps, real carrier NATs, and Nord's relays and API.

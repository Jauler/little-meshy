# Architecture

Status: Linux and Android nodes join a hub and reach each other's mesh IPs. They can run
[services](services.md). So far they collect [reports of problems](reports.md), share the
[clipboard](clipboard.md) and receive [files](files.md).

## Crates

| Crate | What it is |
|---|---|
| `meshy-core` | Keys, settings, the engine, the service manager, asking the hub, what is said to the hub. Knows libtelio, the OS and services only as traits |
| `meshy-services` | What devices can do for each other, see [services.md](services.md) |
| `meshy-telio` | Implements core's `Transport` with libtelio. Only translates |
| `meshy-client` | HTTP to the hub, the state folder, and reports of problems, for `meshyd` and `meshy-android` |
| `meshyd` | Linux layer, daemon `meshyd` and command line tool `meshy` |
| `meshy-android` | What the Kotlin app in `android/` calls, through UniFFI |
| `meshy-hub` | Runs on a public server, keeps the members and relays between them, see [hub.md](hub.md) |

`meshy-telio` is separate so that core builds and tests without libtelio, and needs no
exception from full coverage.

## Layers

```
 OS integration   Linux: meshyd (Rust)  |  Android: app (Kotlin), later
   tunnel, addresses, routes, firewall, NAT, list of services
        | events                          ^ wanted OS state
        v                                 |
 meshy-core       runs libtelio, membership, service manager  <-->  services
        | whole mesh config               ^ peer states
        v                                 |
 libtelio         network transport: WireGuard, direct paths, relays
```

| Layer | Owns | Must not |
|---|---|---|
| libtelio | Providing and maintaining the network transport | Know about services or our OS setup |
| `meshy-core` | Running libtelio, identity, peer map, starting and stopping services | Contain OS-specific code, or know what a service does |
| Services | One thing each, with their own protocol, port and storage | Know about the hub, WireGuard or libtelio |
| OS integration | Everything that differs per platform, and what is possible there | Talk to libtelio or Nord |

**Why:** Linux and Android differ in almost everything around the tunnel, but the mesh
and the services should behave the same on both.

## Rules

- **Core decides what, the OS layer decides how.** Core hands over the whole wanted OS
  state, just as it hands libtelio a whole config. There are no "add route" calls.
- **The OS layer defines what's possible.** `meshyd` and the app each list the services they
  can run, and give them what differs per platform, such as a folder. Core offers these.
- **The trait `Service` and the service manager live in core, services in `meshy-services`.**
  They reach other nodes by their mesh IPs, like any program.
- **Every layer keeps the requested state and consolidates it**, as described in
  [libtelio.md](libtelio.md#core-principle). Changes trigger it, with a periodic check
  as a safety net.
- **What devices agree on heals itself.** Any message can be lost, late, repeated, or unknown to an
  older version, and any device can sleep or restart at any moment. So:
  - A message only makes things faster. Without it, each device still gets to a working state
    alone, from what it sees, within a known time.
  - Nobody waits for an answer without a limit, or relies on what the other one was told before.
  - When two devices disagree, traffic still gets through. Switching paths too often is a bug, but a
    small one. Losing the connection until somebody restarts something is a big one.

  Decided with the project owner in December 2026, after a sleeping phone and another device
  disagreed about their path for minutes: it switched back and forth, but recovered alone.
- The boundary between core and the OS layer is a Rust trait defined in core. Add to it
  when a service needs something, not in advance. A fake implementation makes core
  testable without root.

Where does new code go? Something devices do for each other is a service. Otherwise, if it
would be the same on Android and Linux, core. If not, the OS layer. Change libtelio only if neither can do it.

## Expected platform differences

Assumed, not tested:

- Android without root can't route a LAN for others (so the hub doesn't offer phones as gateways),
  or read the clipboard in the
  background.
- A root daemon on Linux can't reach the desktop clipboard without a helper in the
  user's session (true, see [clipboard.md](clipboard.md)).

## The engine

One task in `engine.rs` owns all state and takes events from a queue, so there are no
locks. Not obvious from the code:

- **The mesh is only sent to libtelio when it differs** from what it last accepted.
  `set_config` does real work each time, and libtelio has its own tick.
- **A trigger that needs an action is stored until the action worked**, like
  `Running::reconnect`. Otherwise a failure would be forgotten with the event.
- **The OS layer may return a new tunnel at any time.** Android can only replace tunnels.
  Linux does it when the interface was deleted; libtelio can't take a new one there, so
  the engine starts everything again. That costs about 10 s and is rare.
- **libtelio's features are part of the requested state.** It only takes them at the start,
  so different ones need a new tunnel, which interrupts connections. If libtelio refuses
  them, the engine goes back to the last ones that worked and says so in the status.
- **A libtelio that can't go on is started again**, at once the first time. If it fails again, the
  pauses are 10 s, 20 s and so on, up to 5 minutes: the same configuration may break it every
  time, and each restart interrupts all connections. It counts from the start again after 10
  minutes without a failure, or when the hub sends something different. During a pause the broken
  one keeps running, since a device doesn't need all of its tasks to be reachable, and the status
  names the problem. See [libtelio.md](libtelio.md#when-one-of-its-tasks-ends) for how it's noticed.
- **On Android, a restart opens a new tunnel** through `VpnService`, as different features do. The
  old one is closed first, so for a moment there is none.
- **A panic ends the process** (`panic = "abort"`). A panic in a libtelio thread once left
  a daemon that kept retrying without a chance. A restart cleans up and works.

## The network

- It comes from [the hub](hub.md), the same for all. A node finds itself by its key.
- **Relays have no key in it.** libtelio accepts any key a relay presents (read in
  `exchange_keys` in `telio-relay/src/derp/proto.rs`, and seen in a test with a wrong one).
  A relay sees who talks to whom and when, but no content.
- **"Offline" and "idle":** libtelio keeps trying forever and calls both "connecting".
  Without keepalives through the relay, a quiet peer looks just like one that is off, so we
  call it idle: the next packet tells. With them, it's offline.

## Tunnel creation

This is the one place where the layers don't separate cleanly:

- **Android:** the OS layer creates the tunnel through `VpnService` and passes the file
  descriptor down to libtelio.
- **Linux:** libtelio creates the interface, because its kernel adapter can't take an
  existing one (`set_tun` in `linux_native_wg.rs` returns `UnsupportedAdapter`). The OS
  layer picks the name and adapter, and cleans up leftovers.

## Android decisions

- `VpnService` keeps the app alive while the tunnel is open, so there is no foreground
  notification, except while [files](files.md#android) are being sent and for a moment after a
  restart. If the app crashes or is killed, Android does **not** start it again, although the
  service is `START_STICKY`: the tunnel disappears first, and with it Android forgets the service
  (seen in the emulator with Android 11 and 16).
- **On again after a restart and after an app update, if it was on** (`Autostart.kt`). There is
  no switch for it.
  - `Wanted` remembers what the person wants: the switch, joining and leaving change it, and so
    does turning on another VPN or removing ours in the system settings. A failure doesn't.
    If Android gives us no tunnel, because the permission is gone or another VPN came first, that
    counts as turned off too. Trying again at every start would fight the other VPN.
  - Rejected for now: **Android's always-on VPN** (`SUPPORTS_ALWAYS_ON`). It has to be turned on
    in the system settings, it conflicts with our own switch, and its option "Block connections
    without VPN" would probably cut off the internet, and the apps without the mesh. It's what
    to change to if our own way causes problems.
  - **Another VPN is never pushed out.** After a restart Android has forgotten whose turn it is,
    so `VpnService.prepare()` is needed, and that ends any other VPN without asking. So it's only
    called if ours was on and no other VPN is. If another one starts later, it wins and ours
    stays off. What's left: one that is still connecting can't be seen. That only matters if it
    was turned on while our app wasn't running, as we otherwise know about it.
  - Android 9 to 11 don't let an app start a plain service then. A foreground service of the type
    `systemExempted` works everywhere, also with the limits of Android 15 for `BOOT_COMPLETED`.
    It ends when the tunnel is open. Until then there is a notification, which Android 12 and
    later only show after 10 s.
  - Only **after the first unlock**, because the private key can't be read before. Rejected:
    direct boot, which would need the key outside of the encrypted storage.
  - It doesn't start after a **force stop**, until the app was opened again. Android saves that
    only after about 10 s, so a restart right after opening it doesn't count. Some manufacturers
    also stop apps from starting by themselves, unless that is allowed in their settings.
  - **It can take 90 s after the unlock.** Android 10 delivers `BOOT_COMPLETED` to one receiver
    after another and starts each app for it. On the OnePlus 5 with 92 installed apps ours was
    number 166, and got it 89 s after the unlock; the relay was connected 1 s later (logcat,
    2026-12-31). Not done, as the project owner is fine with the wait: `android:priority` in the
    intent filter. An app with 999 was number 6 there. Not tested with ours, nor on newer Android.
  - Versions before 0.5.0 remembered nothing. At the update from one, Android still knows how
    important the app was when it was stopped, which tells whether the tunnel was open. Before
    Android 11 it doesn't, so there it has to be turned on once more. The same if the app was
    open on the screen, as that hides the tunnel's importance (seen on a tablet with Android 11).
- libtelio can't see network changes on Android. The app reports them, but only when an
  IPv4 address changed (`NetworkTracker`), because reconnecting interrupts connections.
- Backups are off, since they would copy the private key.
- `DebugActivity` lets tests control the app through adb. It's only in debug builds.
- **One screen with only what a phone needs:** on and off, join, leave, refresh settings, and
  whether it's connected. Everything about other devices belongs on the hub's web page. The
  Rust status still has peers and links, for `DebugActivity` and the tests. The one exception
  is the list below.
- **Apps without the mesh** (`AppsActivity`) are a list in the app, not at the hub. Only the
  phone knows which apps it has, which is private and changes often, and it concerns no other
  device. The problem is noticed on the phone, such as in a car, and can be fixed there without
  the hub. Rejected: one list at the hub for all phones. It could come later, as a default.
  - They behave as if little-meshy was off: no devices, and [no LANs](lan-routing.md#on-android-the-table-wins)
    behind them. Our own app isn't in the list, as files and the clipboard need the mesh.
  - **Only leaving out.** Rejected: "only these apps", as each new app would silently have no mesh.
  - **Android Auto is on it by default**, because its wireless connection doesn't work while a
    VPN is on: seen by the project owner with this app, and leaving it out helped with NordVPN's.
    It's `com.google.android.projection.gearhead`
    ([Exodus Privacy](https://reports.exodus-privacy.eu.org/en/reports/494710), which has it from
    Google Play). Leaving it out is enough with this app too: the project owner reported on
    2026-12-31 that Android Auto works with 0.5.0.
  - Only what the person chose is saved (`LeftOut.kt`), so a default that was switched off stays
    off, and a new default would reach everyone else. Leaving the network keeps it.
  - **Another list needs a new tunnel**, as `VpnService` can't change one, and that briefly
    interrupts connections. So changes apply together when the list is left. The list is part of
    `TunnelSettings`, so the same one changes nothing.
  - **Android turns the names into uids when the tunnel is made.** An app that is installed later,
    or again, has a new one and would be in the mesh while the list says otherwise. So only
    installed apps are passed on, with their uid, and again whenever one is installed or removed.
    Apps that share a uid, such as some that come with Android, are only left out together.
  - The app sees only apps with an icon and those named under `<queries>` in the manifest.
    Rejected: `QUERY_ALL_PACKAGES`, which shows everything.
- "Connected" means that the relay or any direct path works (`Status::is_connected`), so
  the app doesn't look broken while only the hub is down.
- The screen asks for the status every second while it's visible, but draws only changes.
- One APK for 64-bit and 32-bit ARM and x86-64. `abiFilters` keeps it to these: JNA brings
  its library for more, and Android then installs the app where ours is missing. `v0.1.0` was
  like that on 32-bit tablets. The emulator only covers x86-64.
- Views and drawables of our own instead of AndroidX or Material, to keep the app small.
  `Switch` removes the margins of an `<inset>` thumb, so the knob is a `<layer-list>`.
- The color for connected is the one of the launcher icon, so the debug app looks different
  inside as well.
- Turning off stops the service with `stopSelf(startId)`. A plain `stopSelf()` also ended a
  start that came right after it.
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
  the `ip` command, which needs the binary and polling. The firewall of a gateway is the
  exception, see [lan-routing.md](lan-routing.md#on-the-gateway).
- Routes go in their own table. See [lan-routing.md](lan-routing.md) for why, and for
  forwarding, NAT and access control.

# Testing

Status: implemented for Linux and Android. The E2E tests only have Linux nodes behind
NAT; for real ones see [stun.md](stun.md#tested). "Tried" means it was
run by hand on the development machine (Debian 12, kernel 6.1, x86_64, KVM).

## Running them

Everything builds in containers, so only Docker, Python and pytest are needed.

| Command | Runs |
|---|---|
| `./dev check` | The web page's types, formatting, clippy, unit and OS layer tests, coverage of core |
| `./dev test -p meshyd` | The tests of one crate |
| `./dev e2e` | Four Linux nodes and a hub, then three nodes behind NAT, about 10 minutes |
| `./dev android`, then `./dev e2e --android` | The same plus a phone, 2 minutes more. Needs `/dev/kvm` and the Android SDK with the emulator and `system-images;android-30;google_apis;x86_64` |

`--keep` leaves the containers running, to look around with `docker exec
meshy-e2e-kernel1-1 meshy status`. Build results are in the volume `meshy-build-cache`.

GitHub runs all of this as well, see [ci.md](ci.md).

### On another computer

`./dev on root@100.64.1.10 e2e --android` does the same on littleworker over SSH, building
included, also of the app. Any other computer works too. The address is the one in our own mesh,
see `CLAUDE.md`.
`check`, `test`, `cov`, `lint` and `android` work too. So two checkouts can be tested at the same
time, one here and one there.

- The first run of a checkout there takes about 10 minutes longer, to build everything once.
- It needs Docker, rsync, Python and pytest, and for the phone `/dev/kvm` and the emulator from
  the Android SDK in `/var/lib/meshy-dev/sdk`. The build images are made on first use.
- It sends what git would take, also without a commit, so `signing/` stays here. Files are
  compared by content.
- **Each checkout has a folder and a build cache of its own there**, by the name of its folder.
  Here, all checkouts share one cache and overwrite each other's results. That's also why
  nobody may build while the E2E tests of another checkout run here: the containers start the
  programs from the cache.
- Only one E2E run at a time per computer, because of the names and addresses of the
  containers. A second one waits. The phone needs 3 to 5 GB of memory, so two are too much
  for most computers anyway.

### How often

A complete E2E run takes about 15 minutes, and only one fits on a computer at a time. On
2026-12-30 three sessions waited for each other, mostly to test the same code before a merge,
after it, and again on GitHub. So:

| When | Run |
|---|---|
| While working | `./dev test -p <crate>`, and the E2E tests that concern the change: a file such as `tests/e2e/test_nat.py`, or `-k` |
| Before a commit | `./dev check` |
| Ready for `main` | Merge `main` into the branch **first**, then `check` and one complete E2E run on the result |
| `main` moved after that run | Merge again, `check`, and only the E2E tests of what both sides touch. GitHub runs the rest |
| After the push | Nothing here. Watch GitHub's run, which does everything again |
| A test failed | That test alone, until it passes. All of them again only if the fix can affect others |
| Only docs, comments or the version changed | No E2E run |

- `--android` includes all the Linux tests, so never run both for the same code.
- When another branch is about to get into `main`, wait for it before the complete run.
- **`./dev on … e2e` skips a complete run when the same code has passed already**, in any
  checkout. It compares the content of all files except docs, `ideas.txt` and `bugs.txt`, so a
  merge that changes nothing costs nothing. `--again` runs it anyway, to look for tests that
  fail now and then. The list is `/var/lib/meshy-dev/passed` there.
- Stopping `./dev on` here doesn't stop the run there. Stop your own there too, by its
  folder (`readlink /proc/<pid>/cwd`), with SIGINT, so that it removes its containers.

## Levels

| Level | Covers | Runs |
|---|---|---|
| Core unit tests | All logic in `meshy-core` | Every change |
| OS layer tests | Decisions, and system calls against a real kernel | Every change |
| Linux E2E | Several nodes, relay, NAT, services, reports | Once per change, before it gets into `main` |
| Android E2E | The same network, with an Android node | Before merging Android or core changes |
| Windows E2E | Later | Later |

Test at the lowest level that can catch the problem. E2E shows that the parts work
together; it isn't the place to cover branches.

## Core: fully covered by unit tests

libtelio and the OS layer sit behind traits with fakes. No unit test needs root, a network
or real waiting: tests pause tokio's clock, which works as long as core only uses
`tokio::time`.

- `./dev cov` fails when a line isn't covered. An unreachable line usually means the code
  is structured wrongly, not that the rule needs an exception.
- The thin code that calls the real libtelio is in its own crate, `meshy-telio`. Keep
  logic out of it. E2E covers it, and one test starts libtelio with a real tun device, which
  `./dev test` passes in.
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

Each test in `linux.rs` moves its thread into a network namespace of its own, so they can
run at the same time. `./dev test` provides the outer one.

## E2E

Docker Compose, with scenarios in Python and pytest as in libtelio's `nat-lab`. A
scenario shouldn't care which OS a node runs, so the same one can run on all of them.

There are two nodes per adapter, so every combination is covered. `meshyd` is started with
`docker exec` and not as the container's command: killing it then leaves its interface
behind, as a crash on a real machine does.

The nodes join a real `meshy-hub`, which is also their relay. Its settings let them notice dead
paths quickly (`Hub.SETTINGS` in `mesh.py`), and every node that joins gets permanent direct
paths to all others (`Node.joined`). Tests for the battery settings change both and put them back.

Nodes also ask the hub by themselves every minute, so one can do it between two changes a test
makes at the hub. Order them so that a node with only the first one does no harm.

Let nodes connect one by one, with `one_by_one` in `mesh.py`. When both ends start a handshake
at the same moment, each cancels the other's, and the 5 s keepalive of these tests can keep
them in step for up to 30 s. See
[past_bugs/nodes-without-a-session.md](past_bugs/nodes-without-a-session.md).

**Lookups of names** (`test_names.py`, [dns.md](dns.md)): each node runs D-Bus and systemd-resolved,
which work without systemd (`Node.start_resolved`). In place of the internet, the hub's container
has two DNS servers that know every name (`dns.py`). They write down what they were asked, so a
test can tell who got a lookup. The phone's own network uses the first one too, and the phone knows
the hub only as `hub.test`. Call `forget` before expecting another answer for the same name.

Services are tested with `Echo` in `meshy-services`, which is only useful for that. `meshyd`
offers it with `test_services = true` in its settings, and the app in debug builds. So don't be
surprised to see it on the real hub's page for a phone with a debug build. It can be made to
refuse its values and to crash.

`break_libtelio` in `mesh.py` ends libtelio's relay task with an error, to test that libtelio is
started again. Ending its main task or WireGuard's shows nothing on Linux: that removes the
interface, and then `meshyd` starts everything again anyway (seen). Debug builds of `meshyd` do it
on SIGUSR1, and the debug app when `DebugActivity` is asked to. It's behind
`cfg(debug_assertions)`, so it isn't in release builds. There, the signal ends `meshyd` as it does
any program.

A test that restarts nodes ends by waiting until all are connected again. Otherwise the next
one restarts nodes while others are still connecting to them.

On the phone, ask the app for its status, don't search its log: Android drops lines when
there are many, and a test once failed because of that.

Keep it isolated from the internet: own relay, and networks without a way out. They have no
masquerading, or no default route, instead of being `internal`: with some versions of Docker, an
internal one also drops what goes through our own routers or to a mesh address. That made tests
fail on one computer and pass on another.

Every run leaves complete logs in `tests/e2e/logs/`, also when all is well. The next run
replaces them.

| File | Has |
|---|---|
| `tests.log` | When each test ended and how, with the reason of failures. Start here to find the right time |
| `meshy-e2e-hub-1.log`, `meshy-nat-hub-1.log` | The hub and its relay |
| `meshy-e2e-kernel1-1.log` and so on | `meshyd`, our crates and libtelio, at debug level |
| `meshy-e2e-phone-1.log` | The phone's whole system log. The app is the tag `meshy`, Kotlin and Rust alike |

All times are UTC.

### Android

The Android 11 emulator runs headless in a container. It boots in about 40 s while the
Linux tests run, and takes about 3 GB of memory. The tests turn Google Play services off
first, so they also show that the app doesn't need them. `MESHY_ANDROID=android-36/default`
uses another version, a folder in the `system-images` of the SDK.

- It is a virtual machine inside the container and needs `/dev/kvm`.
- The Android SDK can be mounted read-only, with the virtual device created inside the
  container. Nothing needs to be installed in the image except libraries and a JDK.
- Flags used: `-no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect`.
- VPN consent without tapping: `adb shell appops set <package> ACTIVATE_VPN allow`.
- `sys.boot_completed` comes before the network is up. Wait for a route as well.
- **Android 16 isn't part of the usual tests.** The file tests pass there. After switching Wi-Fi off
  and on, the emulator doesn't join it again by itself, so
  `test_it_recovers_when_the_network_was_gone` and those after it fail. The app recovers once
  `cmd wifi connect-network AndroidWifi open` has run.
- The size that `ls` shows for a file that is being written can be old, as Android caches it for
  other programs. As root, `/data/media/0` has the right one.
- `am start -W` never returns for an activity without a screen.
- The screen is read and tapped with `uiautomator dump` and `input tap`, by the ids in
  `layout/main.xml`. Looks are only checked by eye.
- **A second app** for [apps without the mesh](architecture.md#android-decisions) is one that comes
  with the phone: `su <uid> ping` in adb's shell is treated like that app, as Android decides by the
  uid who uses the tunnel (`Phone.app_pings`). The test uses Contacts, always the same app, and
  checks that it still reaches the hub's own address, so that it can't fail for another reason.
  The image for Android 11 also has Android Auto, so its default is tested too.
- After a tunnel was replaced, the interface of the first one stays until little-meshy is turned
  off. Android routes nothing to it. So look at the newest one (`Phone.tunnel`).
- **Restarting the phone** (`Phone.reboot`) works in the container: only Android restarts, the
  emulator keeps running and keeps the phone's data. `Phone.update` installs the same version
  again, which stops the app like any update. `Phone.asked_to_start` has what the app decided.
- Not in the tests, tried by hand on 2026-12-31 with Android 11 and 16: starting without a network,
  a phone with a PIN (`locksettings set-pin 1111`), and the update from a version that remembered
  nothing. For another VPN, our release build is good enough, as it has a different name.
- Installing an app that is left out again, which changes its uid, was tried by hand on 2026-12-31.
- Keep a reference to the `ParcelFileDescriptor` of the tunnel for as long as it's used.
  Otherwise the garbage collector closes it, and the tunnel disappears. We avoid this by
  detaching the descriptor and handing it to libtelio.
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

Done by hand on 2026-12-29: a OnePlus 5 with Android 10 and `meshyd` in a container on a
laptop, in the same Wi-Fi. Direct connection after 2 s, ping both ways without loss, also
after the relay was stopped. The [clipboard](clipboard.md) was tried there on 2026-12-30.
On 2026-12-31 with 0.5.0: turning on again after a restart (OnePlus 5) and after an app update
(also a Samsung SM-T535 with Android 11), and Android Auto in a car, by the project owner.
On 2027-01-02 with what became 0.6.0: [names](dns.md) on a OnePlus 5 with 1.1.1.1, also after Wi-Fi
was off and on again (it has no SIM card), and with `meshyd` on Debian 13 with `dhcpcd`.

Still open:

Android Auto during a connection, which needs a car: turning little-meshy on, and changing a
route at the hub, as that replaces the tunnel. It's not known whether these were tried.

Battery use, switching between Wi-Fi and mobile data, manufacturer restrictions on
background apps, and Nord's relays and API.

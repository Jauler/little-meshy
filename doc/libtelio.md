# libtelio

How libtelio is meant to work internally, and what that means when extending it or
calling it. Base: v8.1.3 plus our patches.

Sources: the core principle comes from the project owner. The rest was read from the
code. Nothing here was tested separately unless noted.

## Core principle

libtelio separates what was **asked for** from what **is**, and keeps closing the gap:

1. Any configuration requested from outside (in our case by `meshy-core`) is saved in
   `RequestedState`, in `crates/telio-core/src/device.rs`.
2. Consolidation compares it with the actual state and fixes the differences.
3. Consolidation runs again and again, so the actual state also recovers when it
   changes for other reasons.

```
meshy-core ─set_config(), connect_exit_node()──> RequestedState
                                                      │
        events, 5 s tick ──> consolidate_wg_state() <─┘
                                  │  compares, fixes differences
                                  v
             actual state: WireGuard adapter, proxy, session keeper...
```

**New modules in libtelio should follow this.** Some existing ones don't fully: for
example, `set_config` configures the relay and STUN directly, once, and `start_dns`
starts the resolver itself. Don't copy that, and don't refactor it either: it isn't
relevant for us, and it would make the fork bigger.

## Our patches

On the `meshy` branch. All could go upstream.

| Patch | Why |
|---|---|
| Omit empty DERP mesh key | Current `derper` versions reject it |
| Allow routing subnets through multiple peers | See [lan-routing.md](lan-routing.md) |
| Log task start and stop instead of printing it | Printing panics when stdout is closed |
| Look for endpoints as soon as WireGuard has a port | Direct connections took 25 s longer |
| Keep packets until WireGuard's port is known | The first handshake after a start got lost, see [past_bugs](past_bugs/nodes-without-a-session.md) |
| Take port 0 of kernel WireGuard as no port | Same |
| Make client TCP keepalive to DERP configurable | Battery, see [battery.md](battery.md). Off unless set |
| Ping the DERP server, and connect again without an answer | Phones noticed a dead relay connection late after sleeping, see [battery.md](battery.md#pings-to-the-relay). Off unless `ping_interval` is set. Also answers pings of the server, and makes the pauses between attempts suspend-aware and a bit random, always |
| Connect directly only to peers with enough traffic | Battery, same. Off unless set |
| Let single peers be connected directly always or never | See [battery.md](battery.md#always-or-never-for-single-pairs). A field of `config::Peer`, on demand unless set |
| Ping a peer after moving it to the relay | Quiet pairs switched between direct and the relay for minutes, see [past_bugs](past_bugs/quiet-paths-switching.md). Always on. Also tells in the log which traffic makes a quiet peer busy again |
| Spread bytes counted over a long sleep | The keepalives of that time looked like traffic, see [battery.md](battery.md#direct-paths-on-demand) |
| Upgrade busy peers of kernel WireGuard without relayed keepalives | Two Linux machines stayed on the relay, see [past_bugs](past_bugs/linux-pairs-stay-relayed.md) |
| Ignore pongs of old pings | Nodes switched to addresses that no longer worked, see [past_bugs](past_bugs/old-ping-answers.md). Also reads all waiting packets when STUN resumes |
| Ping from the address that is tested | Others were told to use addresses they can't reach, see [past_bugs](past_bugs/unreachable-addresses.md). Linux and Android only |
| Keep private and preshared keys out of the log | Written at debug level: to WireGuard in every build, from it in debug builds. `Hidden` still shows names and addresses in debug builds |
| Tell the bytes exchanged with each peer | For the hub's web page, see [hub.md](hub.md#traffic-and-paths). Only adds `Device::peer_traffic` |
| Report tasks that end with an error | See [below](#when-one-of-its-tasks-ends). Adds `set_failure_hook` to telio-task and `Device::failure` |
| Send all STUN requests through WireGuard | See [stun.md](stun.md). Off unless `stun_ping_port` is set |
| Make the top level domain of the DNS server configurable | For names with an ending of our own. `tld` in `FeatureDns`, `nord` unless set; a value that isn't a single label is an error when the features are read. The `hostname` of every node in the config has to end with it in lower case, or `enable_magic_dns` and `set_config` fail. See [dns.md](dns.md) |
| Stop the timers of the DNS server's tunnel once its session has expired | It logged a warning each second while nobody looked up anything, see [dns.md](dns.md#the-tunnel-to-the-dns-server) |
| Refuse DNS requests at once when there are no upstream servers | Otherwise programs wait for their own timeout. On Linux we have none |

Push `libtelio/` before this repo, or every job on GitHub fails at the checkout. Pushing this
repo with `git push --recurse-submodules=check` refuses when its commit isn't there yet (happened).

Its unit tests for changed crates: `./dev run` with `cargo test -p telio-core -p telio-task
-p telio-traversal -p telio-model -p telio-proxy -p telio-wg -p telio-dns --lib` inside
`libtelio/`. `-p telio-dns --test nameserver` asks the real 8.8.8.8 in some tests. After changes to
`src/` or what it exports: `-p telio --lib`, with `BYPASS_LLT_SECRETS=1`.

## When one of its tasks ends

Most modules are a `Task` of telio-task. Any error returned inside of one, also from a call to
it, ends it for good: nothing starts it again, and all later calls fail with "Failed to execute".
libtelio said nothing about it. Now (our patch):

1. `Task::start` waits 1 s whether somebody stops the task. libtelio stops parts that need each
   other one after the other, so one of them may fail just before its turn. That also happens
   while the device keeps running, when the mesh is turned off (we never do that).
2. If not, it logs the task and its error at `error`, which causes a [report](reports.md), and
   calls the hook of its thread. Each `Device` has a tokio runtime of its own and sets the hook on
   all of its threads, so no module had to change, and two devices can't mix up their failures.
3. The hook stores the error for `Device::failure`, and sends an event with `ErrorLevel::Critical`,
   which by libtelio's README means that it has to be started again.
4. The event wakes our engine, which asks `Device::failure`. It doesn't rely on the event, as they
   go through a queue of 256 and the oldest are dropped when it's full. Without the event, the
   next tick finds it. The engine does the restart, because events come on libtelio's own thread.

`wg.rs` had one critical event already, "Interface gone". Its task ends right after, so it needs
nothing of its own.

Not noticed, only known from reading the code:

- helpers that are started with a plain `tokio::spawn` instead of a `Task`,
- a task that hangs without ending.

A panic ends the whole process, see [architecture.md](architecture.md#the-engine).

## Where things are

| What | Where |
|---|---|
| Public API | `Device` in `device.rs`; exported to other languages in `src/ffi.rs` and `src/libtelio.udl` |
| Requested state | `RequestedState` in `device.rs` |
| Running modules | `Entities` in `device.rs` (adapter, DNS, relay, proxy, endpoint providers...) |
| Event loop | `wait_with_update` of `Runtime` in `device.rs` |
| Consolidation | `consolidate_wg_state` in `device/wg_controller.rs` |

`Runtime` is a single task that owns both `RequestedState` and `Entities`. API calls
are sent to it and run one at a time, so changing `RequestedState` needs no locks.

## What triggers consolidation

- An API call that changed the requested state, before it returns.
- Events from modules: a new endpoint, a WireGuard listen port change, a peer asking
  to upgrade to a direct connection, a STUN server change, a post-quantum key event.
- A tick every 5 seconds (`polling_interval`).

## What a consolidation step looks like

`consolidate_wg_fwmark` is the smallest complete example:

```rust
let actual_fwmark = wireguard_interface.get_interface().await?.fwmark;
let requested_fwmark = requested_state.device_config.fwmark.unwrap_or(0);
if actual_fwmark != requested_fwmark {
    wireguard_interface.set_fwmark(requested_fwmark).await?;
}
```

`consolidate_wg_peers` is the same idea for peers: it builds the wanted peer list from
`RequestedState` and what the modules report, compares it with the adapter's list, and
adds, updates or removes the difference.

## Adding something to libtelio

First check that it can't live in our own crates. If it has to be in libtelio:

1. Store the request in `RequestedState` as it was given. `meshnet_config` is kept
   unmodified on purpose.
2. Derive everything else during consolidation. Don't save derived values back.
3. Read the actual state from its owner instead of remembering what was last set.
4. Do nothing when they already match. Steps run at least every 5 seconds.
5. Compare by meaning, not representation. An adapter may return the same thing
   sorted or normalized, and then it looks changed on every run.
6. Don't assume a previous run succeeded, or that it was the previous run that
   changed something.
7. In the API call, only store the request and call `consolidate_wg_state`.
8. Test that a second run with nothing changed does nothing.

`routed_subnets` is an example: it arrives in `meshnet_config`, and
`build_requested_meshnet_peers_list` turns it into allowed IPs on every run. There is
no "add route" call and nothing to undo when the config changes. It also shows why
point 5 matters, see [lan-routing.md](lan-routing.md).

## What this means for our code

Decision: our own layers follow the same principle. Each keeps what was requested and
repeatedly brings the actual state in line with it. See
[architecture.md](architecture.md) for the layers.

When calling libtelio:

- **Send the whole wanted state.** `set_config` replaces the previous config; there is
  no call to add or change one peer. To change anything, build the full config again.
- **An error doesn't mean nothing changed.** Most calls store the request before
  consolidating. If consolidation then fails, the call returns an error, but the
  request stays and is retried on every tick. To go back, send the previous config
  again. A few checks do come before storing, such as a public key that doesn't match
  the private key.
- **Failures on later runs are only logged**, as `WireGuard controller failure: ...
  Ignoring`. Nothing is reported through the API.
- **One failing step blocks the ones after it.** Steps run in order and stop at the
  first error, so a request that can never succeed stops peers from being updated at
  all. Validate config before sending it. The known cases are in
  [lan-routing.md](lan-routing.md#known-limits).
- **It blocks on its own runtime**, so it can't be called from async code. `meshy-telio`
  gives it a thread.
- **The relay's state only comes through events.** Remember it, there is no call for it.
- **On Linux, call `set_fwmark` after `start`**, or its packets go into the tunnel.
- **Success doesn't mean connected.** It means the request was applied. Connection
  state arrives later as node events.

# Names of devices

Every device answers to `<its name in the hub>.meshy`, and to any one label in front of it. How
that works, what was decided, and what doesn't work.

```
program ─> systemd-resolved ──(only .meshy)──┐
app on Android ─────────────────(everything)─┤
                                             v
                     100.64.0.2, libtelio's DNS server on the same device
                       ├─ .meshy: answers from the list of devices it has anyway
                       └─ others: Linux refuses, Android asks the hub's `dns_servers`
```

| Part | Where |
|---|---|
| Settings `names`, `top_level_domain`, `dns_servers` and their checks | `meshy_core::settings`, see [hub.md](hub.md#settings-for-devices) |
| What is wanted from the transport (`Names`) and the system (`NameServer`) | `Engine::names`, `OsState::for_mesh` in `meshy-core` |
| Full names for libtelio, and its DNS server on or off | `convert::base`, `Worker::apply` in `meshy-telio` |
| systemd-resolved | `linux/resolved.rs` in `meshyd` |
| The DNS server itself | `telio-dns` in libtelio |

## Decisions

Those of the project owner:

- **The top-level domain is a setting for the whole network**, `meshy` by default. A single device
  can't have another one (`ONLY_FOR_ALL`), or the same name would mean different things.
- **Only full names.** No search domain, so a bare `littleworker` keeps its meaning in the home
  network.
- **Phones always ask the hub's `dns_servers`** for other names, 1.1.1.1 and 1.0.0.1 by default,
  not those of the network they are in. Then a change of network needs no action. Accepted:
  names that only the local network knows don't work in apps that use the VPN, and whoever runs
  these servers sees the lookups.
- **On by default, turned off in the hub**, for all or for one device. `meshyd` and the app have no
  switch.
- **No DNS over TCP for now**, see [limits](#limits).

Made while building it:

- **The domain in use comes from the features that libtelio runs with**, not from the wanted
  settings (`Engine::names`). When libtelio refuses new features, the engine goes back to the last
  good ones, and names and the system have to follow.
- Only another top-level domain needs a new tunnel, as it's a feature. The others are applied like
  a change of the mesh.
- `Os::ALL_LOOKUPS` says whether the system sends all lookups to us. If not, libtelio gets no
  servers to ask, and refuses other names at once (our patch).
- **`resolvectl` instead of D-Bus.** It comes with systemd-resolved, and a D-Bus library would be
  a large dependency for 5 calls. Each check runs 3 programs, so it's done every 30 s and for each
  new interface, not on every tick like routes.
- `extra` can't contain `dns.tld`, as the system has to know the domain too.

## Names that libtelio refuses

libtelio refuses labels that start with a dash or with `xn--` but aren't valid punycode. **One such
device breaks the network of all**: `set_config` fails before it configures the peers (tested:
the error; read from code: what comes after it). So:

- the hub refuses them since this change, for devices (`is_name`) and for the domain,
- a device doesn't depend on that: with such a domain it only turns names off (`Engine::names`),
- a device that has such a name from before is given to libtelio as `100-64-1-3.meshy`, by its
  address. Everything else works, only its name doesn't.

The hub also refuses a domain without letters, as browsers take `a.1` for an address, and
`local` and `localhost`, which have a meaning already.

## Linux

`meshyd` sets these for its interface: the DNS server, the routing domain `~meshy`,
`default-route no`, and no DNSSEC or DNS over TLS, which libtelio can't do. They belong to the
interface and disappear with it.

- **Nothing else changes for this machine.** Names that don't end with our domain never reach us
  (tested in E2E, also after `meshyd` was killed and the interface stayed).
- Without systemd-resolved, the mesh works, and `meshy status` has a problem that says why names
  don't. It's checked again every 30 s.
- **systemd-resolved may run without being asked**, such as when `dhcpcd` writes
  `/etc/resolv.conf`. That's a problem in `meshy status` too. Programs ask it when the first
  `nameserver` there is 127.0.0.53 or 127.0.0.54, or when the line `hosts` in `/etc/nsswitch.conf`
  has `resolve`. Debian's package sets up the first. False alarm: another local DNS server, such
  as `dnsmasq`, that passes everything on to systemd-resolved.
- systemd-resolved remembers answers for a minute, the time libtelio gives (`ttl_value`).
  `resolvectl flush-caches` forgets them.

The package needs `systemd-resolved`. Before 251.3-2, Debian had it inside `systemd`.

**After its first installation, a machine may look up nothing until it restarts** (seen on
littleworker, Debian 13, 2027-01-02). Two causes, in this order:

- D-Bus reads the new policy before the package has created the user `systemd-resolve`, and drops
  the rule (`Unknown username "systemd-resolve"`). systemd-resolved starts before D-Bus reads it
  again, doesn't get its name, and doesn't retry. `resolvectl` then times out after 25 s.
  `systemctl restart systemd-resolved` helps (tried).
- It knows no DNS servers until the network software tells it, as they were in the old
  `/etc/resolv.conf`. `dhcpcd -n <interface>` does that (tried). dhcpcd uses the package's
  `resolvconf` command by itself, so it doesn't overwrite `/etc/resolv.conf` any more.

So the README says to restart. Rejected: doing it in our `postinst`, as the second cause depends on
the network software. On a machine that is only reachable through the mesh, install it before
updating `meshyd`, with a way back.

Containers of Docker don't find our names: it gives them the real servers instead of 127.0.0.53
(tried on littleworker).

## Other names, on Android

libtelio's default forwarder (hickory) asks the servers. Measured with our settings for it, on
Linux, with servers in the test (`other_names_are_asked_elsewhere` in `meshy-telio`):

- A, AAAA, TXT, SRV and HTTPS records pass through unchanged.
- **A server that doesn't answer costs 5 s once.** Then hickory prefers the other one. It chooses
  by how fast they were, not by their order, and begins with a random one. Later it tries the
  silent one again now and then (read from code).
- It keeps its own cache, which a change of `dns_servers` empties.

On the emulated phone (Android 11, E2E):

- After the network changed, lookups need no help from us. Our own names also work offline.
- `dns_servers` may be behind a node, in a [network it leads to](lan-routing.md). Lookups then go
  through the tunnel, without coming back to our own server.

**The app looks up the hub outside of the tunnel** (`Outside::look_up`, `MeshVpnService.lookUp`),
with the DNS servers of the networks below it. Android sends all other lookups of the app to our
server as well, so with `dns_servers` that don't answer, the phone never heard from the hub again,
not even that they were corrected (seen in E2E without this). Android lets only the owner of a VPN
choose the network. The relay needs no lookup, as libtelio gets its address from the hub.

**With a provider set in Android's "Private DNS", names don't work**: Android then asks only that
one, also for our names (tried with one that doesn't exist: nothing was found any more). Its
default, "automatic", works. It tries DNS over TLS with us, and our server rejects that at once.

## Limits

- **Answers above 1490 bytes get lost**, and the app waits for its timeout, 10 s with `ping`.
  Measured on the phone: 1486 bytes arrive, 1502 don't. neptun receives packets of up to 1550
  bytes (`MAX_PKT_SIZE`), also from libtelio's DNS server, and the log then has `Decapsulate error
  InvalidAeadTag`. The tunnel's MTU of 1420 is no limit here. hickory itself asks again over TCP when
  a server says that an answer is too long, so this is only between libtelio and the app.
- **Lookups over TCP are rejected** (RST), which is what an app tries when an answer is cut off.
- The way out, if it ever matters, is upstream's change `3b7933dc` "UDP forwarder TCP fallback",
  in libtelio's main since December 2026. It belongs to the other forwarder (`use_raw_forwarder`).
  With it, answers up to 1968 bytes left libtelio whole and longer ones cut off. neptun's limit
  would stay, so it would also have to cut off everything above 1490 bytes. Without that change,
  that forwarder is worse than hickory: even 1466 bytes arrived cut off.
- `a.b.laptop.meshy` isn't found, as libtelio adds one wildcard per device.

## Looked-up names stay out of the log

libtelio and hickory write every name they are asked for at debug level, which is what the history
for [reports](reports.md) has. So `reports.rs` allows `telio_dns` only from `info`, and `hickory` only
`error`. The levels above have no names (read from code, libtelio v8.1.3). Check that again when
libtelio is updated. Someone who sets `log = "debug"` in `meshyd.toml` sees them in the normal log.

## The tunnel to the DNS server

libtelio's DNS server is a WireGuard peer on localhost. Its session ends when nobody looks up
anything. Then it used to log a warning each second (455 in 9 minutes, measured); our patch
stops that. The first lookup afterwards needs a new handshake: 8 ms together in the test.

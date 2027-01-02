# The hub

`meshy-hub` keeps the list of members and hands it out, and relays packets between members
that have no direct path. It runs on a public server, behind nginx.

Status: it works, with `meshyd` and the app.

## Trying it

`hub.toml` needs two settings, the rest has defaults (`files.rs`):

```toml
url = "https://mesh.example.com"
public_ip = "192.0.2.1"
```

Then `meshy-hub run`, and next to it `meshy-hub invite phone`, `list` and `remove phone`.

## Three interfaces

| For | Socket | Reachable |
|---|---|---|
| Devices | TCP 8080 | Public, nginx passes `/v1/` and `/derp` to it |
| The admin | `/run/meshy-hub.sock` | Only for the user that runs the hub |
| The web page | TCP, `web_listen`, off by default | Through nginx, which asks for a password |

**Why separate sockets:** passing the wrong path to the devices' port can't open the admin
interface. `web_listen` must never be reachable directly, as the hub has no passwords itself.

What is said is in `meshy_core::hub`, for devices and hub alike, so both use the same code.

## Joining

1. The admin creates an invite. It reserves a name and an address, works once, and expires
   after a day.
2. The device gets it as a token: the hub's URL and public key, and a secret.
3. The device sends the secret, its own public key, and a proof that it has the private one.

- **The proof is an HMAC.** WireGuard keys can't sign, but each side's private key and the
  other's public key give the same value. The proof covers the secret, both keys and the URL,
  so it's useless for another invite or hub.
- **A wrong proof doesn't use up the invite.** Otherwise anyone who learned the secret could
  spoil it without having a key.
- **If the answer gets lost**, sending the request again gives `409`, and the device can go
  on as a member.
- The hub only stores a hash of the secret.

The token is also a link, `meshy://join/<token>`, which is what the QR code holds. So a
phone's own camera opens the app and we need no scanner. Any website can open such a link
too, therefore the app asks first and never replaces a network it is in.

## On the device

`meshy-client` holds what `meshyd` and the app share: HTTP, and the state folder. The loop
is `member.rs` in core.

| File | Content |
|---|---|
| `key` | The private key. Stays when leaving |
| `hub.json` | The hub's URL and public key. Exists only while joined |
| `network.json` | The last answer, for starting while the hub is down |

- **The hub isn't needed to run.** Without it, everything continues with the last network,
  also after a restart. Only changes are missed.
- **`401` doesn't remove anything on the device.** It keeps the last network and says that it
  isn't a member any more. The others drop it, so it reaches nobody, and a broken hub can't
  make devices forget it.
- **The device reports which settings it uses, or why not**, with every request for changes.
  The hub doesn't store that.
- `meshyd` runs without being joined, and waits. Only root and its own user may join or leave.
- **Unknown settings are ignored by devices** but refused by the hub. Otherwise a newer hub
  would cut off older devices.

## Requests by members

- `Authorization: Bearer <public key>.<token>`. The token comes from the same shared value,
  so nothing has to be handed out or stored, but it can't be replaced without a new key.
- **Devices tell their version in `User-Agent`**, `meshy/1.2.3`, with every request. They have
  done so since the first version with a hub, so the page shows it without an update. It's only in
  memory, like the time they were last seen. Builds between two releases have the same version.
- **A key that isn't a member gets the same answer as a wrong token**, `401`, so nobody can
  find out who is a member.
- **Members are addressed by key, not by name.** A name can be given to another device, and
  a repeated request must not hit that one.
- The `ETag` is made from the content. It changes with the relays too, and survives restarts.

## Traffic and paths

After asking for changes, a device tells the hub how it reaches each other device, and what it
exchanged with it directly and through the relay (`Traffic` in `meshy_core::traffic`). The hub
adds it up by the hour (`store/traffic.rs`), and the web page shows it.

- **It's a request of its own on the same connection**, so it doesn't wake a phone. If it fails,
  the device only logs that: a hub from before 2026-12-30 answers `404`, and that must not look
  like a hub that is down. So update the hub first.
- **Devices send totals since they started, and a number for that run.** The hub adds the
  difference to the last ones. So nothing is lost or counted twice when a request or answer gets
  lost, or when either side restarts. Clocks of devices don't matter either: it counts for the
  hour in which it arrives. Rejected: sending only what is new.
- **WireGuard counts per peer, not per path.** The engine reads the counters every 5 s and
  whenever a path changes, and adds the difference to the path that was in use until then.
  Everything that isn't direct counts as relayed, also attempts to reach a peer that is off.
- **The sizes are WireGuard's**, with its overhead of 32 bytes per packet and its keepalives.
- **Speeds are what was used, not what is possible**: the highest average over 10 s. Shorter
  would be wrong, as libtelio reads the counters only every `wireguard_poll_ms`. Rejected for
  now: testing the speed, which costs data and battery.
- **The current speed is the average since the report before** (`links.rs`), so usually over
  `poll_minutes`. The hub works it out, which needs nothing from the devices. Devices also
  report right after a change, so it measures over at least 30 s. It isn't known until the
  second report after the hub or the device started. Rejected: reporting more often for a
  live number, which would wake phones.
- **Both ends report the same traffic**, each as it saw it. For the whole network the page only
  adds up what was sent.
- **The history is kept for 90 days.** Quiet hours take no space. 10 devices that never rest
  would make about 200,000 rows.
- The current paths are only in memory, like the report about settings.
- **What isn't sent when a device stops is lost**, so up to `poll_minutes` of traffic, and up to
  5 s when it needs a new tunnel. If that matters, save the totals on the device.

## Settings for devices

`meshy_core::settings` has the values, their limits, and turns them into libtelio's features.

- **One set for all devices, plus single values in which a device differs.** Most battery
  settings only help when all devices share them ([battery.md](battery.md)).
- A device gets the combined settings with the network. It reports which ones it tried, by
  `Settings::id`, and what went wrong. Reports aren't saved, devices repeat them.
- **libtelio only takes features when it starts**, so changed ones need a new tunnel. The
  page says so before saving.
- **When two devices use a direct path is set per pair**, not per device: `store/pairs.rs`. There
  is one row for both, so the two ends can't disagree, and none for pairs that go direct when
  busy, like all others by default. It arrives with the network and needs no new tunnel
  ([battery.md](battery.md#always-or-never-for-single-pairs)).
- `Settings::id` includes the choices for a device's pairs, so the page knows when they arrived.
  A device from before 2026-12-30 ignores them but still reports the id, so the page says "In use".
- `extra` is merged over the rest without checking it, for features we have no setting for. The
  only exception is `dns.tld`, see [dns.md](dns.md).
- **`top_level_domain` has to be the same for all.** `Store::set_overrides` refuses it for a single
  device, as `Settings::with` takes anything (`ONLY_FOR_ALL`).

## Services

The hub's part of [services.md](services.md). Types in `meshy_core::services`, storage in
`store/services.rs`.

1. A device sends what it offers: a title, a description of each option, and suggested rules
   for restarts.
2. The admin turns it on and chooses values and rules, on the page "Services" or the device's own.
3. With the network, a device gets what it should run, with a value for each option.
4. It reports how that is going, and how others can reach the service (`contact`).
5. Then all devices get the service in their list, with its contact.

- **The hub decides, and devices have no settings of their own for this** (decided by the project
  owner). So whoever gets into the hub or its web page can turn on whatever devices offer. Think
  about that before adding a service that gives access, such as a terminal.
- **The hub knows no service by name.** Everything on the page comes from the offer, so a new
  service or option needs no new hub. Four kinds of options are enough: number, switch, choice
  and text. Rejected: JSON Schema, which is far bigger. No secrets, as values are stored readable.
- **Offers are only sent when the hub has others.** It repeats their `id` with the network. So
  phones don't send them all the time, and they come back after a backup was restored.
- **Only the device that runs a service gets its values.** What others need to know, they ask the
  service itself.
- **The contact is passed on without looking at it,** up to 1024 bytes. It's forgotten when the
  service is turned off or moves. It stays while it only restarts, so that others don't load the
  network twice for that.
- **Nothing that changes often may get into `Current`**, or every device would load the network
  again with each poll. So free space and the like are in the report, as text for people.
- **Some services run on one device at a time** (`is_single`). Turning one on elsewhere moves it,
  in one step. Values belong to the device, so the new one has its own.
- **A choice stays when the device is off or stops offering the service.** Values that don't fit
  after an update are replaced by defaults, and the page says so.
- **Only what differs from the suggestion is stored of the rules,** so an update can improve it.
- The list says where a service should run, not that it can be reached. Who uses it has to cope.

## Routes

Networks behind devices, and who may use them: `store/routes.rs`. The rules and their reasons are in
[lan-routing.md](lan-routing.md#the-routing-table).

- They arrive with the network. `Settings::id` includes them, so the page knows when. That doesn't
  cover who may use a network, or every new member would make a gateway look outdated.
- A device reports which networks it reaches by itself, and a gateway which ones it has no route to
  and why it fails. The page shows it with the route.
- The numbers of removed routes aren't used again, or a page that is still open could change
  another one.
- Devices with an older version ignore routes and can't be gateways. So update the hub first.

## The web page

React and TypeScript in `crates/meshy-hub/web`, built by `./dev web` and included in the
binary, so the server needs neither Node.js nor files. Without the build, the hub shows a
text instead (`build.rs`), so Rust work doesn't need it.

- **It has no rules of its own.** While someone edits, it asks `settings/check` for problems
  and for the result. `src/types.ts` is generated from the Rust types by `./dev types`, and a
  test fails when it's outdated.
- **Changes need the header `X-Meshy`.** Browsers send nginx's password along with requests
  that other websites cause, but don't let those add a header unless we allow it.
- It loads nothing from elsewhere, and the `Content-Security-Policy` enforces that. So no
  inline scripts or styles in the HTML.
- **The map shows the path now, but data and top speeds of 24 hours.** So a grey line can be
  thick. When the two ends disagree, the newer report counts for the path, and the higher
  number for the data, as whoever says less has lost some. Numbers only appear for the
  device that is chosen: on every line at once they covered each other from about 6 devices.
  From 9 devices on they are only next to the map.
- Colours are defined once, with `light-dark()`. Blue and orange are kept for direct and
  relayed paths. Both were checked together for colour blindness and contrast, on the panels
  of both colour schemes.

## Storage

SQLite, in `hub.db` in the state folder. `db.rs` opens it and has the schema, `store.rs` has
the rules. The hub's key is a file of its own next to it.

- **Why a database:** the history of traffic, and the services that devices will offer, need
  more than a list. Until 2026-12-29 it was one JSON file, `state.json`. That isn't read any more,
  as no hub had members yet.
- **SQLite is compiled in**, so the server needs no library. Rejected: `sqlx`, because async
  and a pool gain nothing for one process with rare changes.
- **There is no copy in memory.** Every request reads the database, so there is one truth.
- **A storage error is `500`, never `401`**, or devices would say that they were removed.
  STUN keeps the members it knows and tries again.
- **Settings are JSON in a text column.** `meshy_core::settings` checks them and fills in what
  is missing, so a new setting needs no change of the schema. Until someone saves settings,
  the hub uses the defaults of its version.
- **To change the schema, add an entry to `SCHEMA`** and never edit a released one. Missing
  entries are applied at the start, all or none. A hub refuses a database from a newer one.
- **Tables about a member should refer to `members (id)` with `ON DELETE CASCADE`**, so that
  removing it removes the rest. This is off during upgrades: replacing a table, as SQLite
  needs for many changes, would otherwise delete those rows (tested).
- **`synchronous=EXTRA` with the normal journal**, so an answered change survives a power cut
  (read in SQLite's documentation, not tested). Each device with new traffic writes once per
  `poll_minutes`, which is little. If that changes, consider WAL. It adds two files next to
  `hub.db`, which matters for backups.
- **To back up**, stop the hub and copy the folder, or use `sqlite3 hub.db ".backup copy.db"`
  while it runs. Copying the file of a running hub can catch it in the middle of a change.
- **Back up the key together with the members.** Devices only trust the key from their
  invite, so the hub refuses to start with members but without its key.
- `stun-key` needs no backup. Devices learn a new one like any change.
- **Addresses are never given out twice**, even after an invite expired. Until all devices
  have the new list, they would send the old member's traffic to the new one.
- When a member was last seen isn't saved, so it's empty after a restart.

## The relay

It speaks DERP, the protocol of Tailscale's `derper`, because libtelio does. Our part of it
is in `relay.rs`. Packets are encrypted for the receiver, so the hub can't read them.

**Decision: our own instead of `derper`.** It's about 300 lines, and in return:

- **A removed member is cut off at once.** `derper` only asks who may connect when a
  connection starts, and never closes one later (tested).
- **Devices choose how often the relay wakes them**, with `derp_keepalive` in libtelio's
  config, from 15 s to 30 minutes. `derper` ignores that and sends something every minute.
- One program and one set of settings on the server.
- The price: restarting the hub also interrupts relayed traffic. In the lab it was back
  0.1 s after the start.

How it works:

- **The relay's key is new for every connection.** libtelio accepts any key, so this makes
  the handshake a challenge: a recorded one can't be used again.
- **The newest connection of a member wins.** After a change of networks, the old one is
  dead but looks alive.
- **A silent device is asked before it's called offline.** After `derp_keepalive` without
  anything from it, the relay pings it, and closes the connection when nothing comes within
  60 s. Silence alone isn't enough: a sleeping phone is silent, but a packet wakes it up. TCP
  can't tell, as our connection only goes to nginx. Devices up to version 0.3.0 don't answer
  pings, so only those that have sent one themselves are asked.
- **Packets for a slow member are dropped** once 128 are waiting, so it can't hold up
  others, and TCP inside the tunnel slows down as on any slow link.
- **Not told to the sender:** that a receiver isn't connected. DERP has a message for it, but
  libtelio ignores it, and it would wake a phone for nothing.
- libtelio's requests for the state of other peers (`enable_polling`) aren't answered.

## On a server

`packaging/hub` has everything: a Compose file, the hub's settings, and a site for nginx.
nginx runs on the server itself and handles TLS, the hub in a container without root rights.

1. `./dev hub` builds the image. `docker save meshy-hub | gzip | ssh server 'gunzip | docker load'`
   copies it. **Rejected: building on the server**, which would need Rust and the sources there.
2. Copy `compose.yaml` and `hub.toml` into a folder and adapt the latter. Create `state` in it,
   owned by user 10001.
3. `docker compose up -d`. The same command installs a newer image after repeating step 1.
4. `htpasswd -Bc /etc/nginx/meshy.htpasswd admin`, readable for nginx only.
5. Copy `nginx.conf` to `sites-enabled`, set the name, reload nginx, then
   `certbot --nginx -d <name>`.

Then `docker compose exec hub meshy-hub invite laptop`, or the web page. Only TCP 80 and 443
and UDP 3479 and 3480 have to be open. The UDP ports are for STUN, see [stun.md](stun.md).

### From the Debian package

Instead of the container, `meshy-hub_*.deb` from a release or `./dev deb`. As root:

1. `apt install ./meshy-hub_*_$(dpkg --print-architecture).deb`, then set `url` and `public_ip` in `/etc/meshy-hub/hub.toml`.
2. `systemctl enable --now meshy-hub`
3. Steps 4 and 5 from above. `nginx.conf` is in `/usr/share/doc/meshy-hub/examples`.

Then `meshy-hub invite laptop`, as root.

The container kept the hub apart from the rest of the server. Here `meshy-hub.service` does it:

- **It has no root rights and no permanent user** (`DynamicUser`), only `CAP_NET_ADMIN`. systemd
  hands `/var/lib/meshy-hub` to it at every start, so a `state` folder can be copied there.
- **`firewall.nft` only lets STUN in from the tunnels.** They end in the server's own network
  here, so members would reach everything that listens on all addresses.
- **It removes the interfaces and rules when it stops**, which a container does by itself.
- `/run/meshy-hub.sock` is a link, because the hub can only write to its own folder in `/run`.

`meshyd` works on the same machine when the hub runs in the container, with STUN and direct
paths. Not tested together with the hub's Debian package, as both have a route for
100.64.0.0/10. Services that Docker binds to the mesh address need Docker to start after
`meshyd` and to wait for the address; `meshyd` starts without the hub, so that's no circle.

About nginx:

- **nginx drops `Keep-Alive` unless told otherwise** (tested). Then the relay doesn't learn
  what the device wants and sends something every minute.
- The timeouts must be longer than the 30 minutes a device can ask for.
- Don't set `so_keepalive` to something short, as that would wake phones. It's off by default.

## Tested

The E2E tests use it for everything: joining, leaving, removal, settings, a hub that is down,
relaying, and that 1 MB sent directly or through the relay is reported as that. By hand, with
nginx and `meshyd` in containers:

- Two nodes that can't reach each other directly: no pings lost, about 1 ms added, and 144
  to 203 Mbit/s with debug builds. `derper` reached 89 in the same setup, but other tests
  ran at the same time, so this only shows that ours isn't slower.
- Strangers can't use the relay, and a removed member is off it within a second.
- **An idle node with the settings from [battery.md](battery.md) got no packet at all in 62 s**
  when it asked for 600 s. One that asked for 20 s got one every 20 s.
- The hub used 4 to 6 MB of memory. SQLite didn't change that (5 MB with 200 invites), but made
  the release binary 1.3 MB larger, 4.6 MB.
- The web page in Chromium, by hand with a script: every button, both colour schemes, widths
  of 390 and 1280 pixels, and the QR code with another reader. The map with made-up answers
  for 1, 2, 6 and 12 devices, in widths of 500, 1000 and 1280. It has no automatic tests.
- The current speed with the nodes of the E2E tests: 4.24 MB each way within 35 s was shown as
  121 kB/s by both ends, as it should.

On a real server with TLS, by hand: two Linux nodes and the emulated phone joined and reached
each other through the relay, and the web page asked for its password. This found that TLS
relays didn't work on Android or without `ca-certificates`, as libtelio looks for the
system's root certificates. `Settings::features` now selects its built-in ones. The E2E tests
have no TLS, so they can't notice this.

The Debian package, by hand in a container with systemd: installing, starting without and with
settings, inviting, the web page, upgrading, stopping and purging. A member's own WireGuard
interface got an answer from STUN and nothing else. Without `firewall.nft` it also reached
another port, the devices' API and ping.

Not tested: a real phone with its camera, and the Debian package on a real server.

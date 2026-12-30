# Services

What devices can do for the others, such as collecting logs. The admin chooses on the hub what
runs where, each device keeps it running, and the others can find it. It works a bit like
systemd: the hub enables, the service manager on the device runs.

| Part | Where | What it does |
|---|---|---|
| Messages | `services.rs` in `meshy-core` | What a service says about itself, what should run, how it's doing |
| Service manager | `manager.rs` in `meshy-core` | Starts, reloads, stops and restarts services, and answers who runs what |
| Services | `meshy-services` | The trait `Service` for each one. So far [logs](reports.md), [clipboard](clipboard.md), [files](files.md), and `Echo` for tests |
| Hub | [hub.md](hub.md#services) | Stores what is enabled, and tells every device |

**It assumes as little as possible about services** (decided by the project owner). Protocols,
ports, storage and processes are up to each one. The hub doesn't know any by name.

## Writing a service

- **There is only one `run`,** not `start`, `reload` and `stop`. What it needs lives in local
  variables, so nothing can be half started, and ending cleans up.
- **Everything it starts must end with it.** If it doesn't stop in time, its future is dropped.
  So keep tasks in a `JoinSet`, and put blocking work into a process of its own.
- **Listen only on `Context::address`,** and ask `Manager::member` who is calling. WireGuard has
  proven that, so no passwords are needed. Deciding what that member may do is the service's job.
- **The home network can reach the port too.** Linux takes packets for the mesh address on any
  interface, so somebody there only needs a route. `Manager::member` returns nothing for them,
  so close the connection. That's enough for TCP. With UDP the sender's address can be forged,
  so nothing may happen just because of one packet.
- **A member is a whole device.** Every app on a phone has the phone's mesh address, and could
  also listen on a port that a service had before. Where that matters, use `Manager::prove` and
  `Manager::is_proven`: only little-meshy itself has the key for it. [clipboard](clipboard.md)
  does that in both directions.
- **No fixed ports,** as nobody can make sure that one is free on all devices. Let the system
  pick one, but try the one in `last_contact` first, which `listen` does. That saves the others
  from asking the hub.
- **`contact` is for all members,** so it can't hold secrets. It must not change often, because
  every device loads the network again then. The status text may, it only goes to the hub.
- **What differs per platform goes into the constructor,** such as a default folder. `meshyd`
  and the app each have a list of the services they can run.
- **Storage is an option of the service,** not something the manager provides. So is what
  happens to the data when it's turned off.
- **Phones:** don't poll other devices. See [battery.md](battery.md).
- A panic ends the whole program in release builds. A service that might do that belongs in a
  process of its own.

Unit tests check that the defaults of a service work and that it decides right. The manager
is tested in core, and how all parts work together with `Echo` in the E2E tests.

`meshy status` shows the services that are turned on here, and who else runs some.

## Using a service

`Manager::find` answers from the hub's last answer, so it's free and works offline. The device
it returns may be off, and its contact outdated. If connecting fails, call `refresh` and look
again. It asks the hub at most once a minute for the whole device. Any part of the program can
ask, not only services.

## The service manager

- **What the hub wants is the requested state,** compared with what runs after each event, as
  in the engine. It has a task of its own, so a service can't hold up the network.
- **It never gives up,** unlike systemd, because nobody may be near the device. It waits longer
  after each failure. The number of restarts is on the hub's page, or a service that keeps
  crashing would look fine.
- **Services suggest the rules for restarts and time limits,** and the admin can override each.
  They aren't part of the config, so changing them restarts nothing.
- **A refused config isn't tried again** until it changes. The old one stays in use.
- **The hub hears at once** when a service got ready, failed or changed its contact. Status
  texts and restart counts wait for the next normal report, for the battery.
- It starts services after the engine applied the network, because they listen on the mesh
  address. If that isn't there yet, they fail and are tried again.

## Rejected

- **systemd itself:** Android doesn't have it.
- **One HTTP server for all services:** not every service fits HTTP, or needs a port at all.
  [files](files.md) has one of its own.
- **Permissions on the device:** the hub is trusted, see [membership.md](membership.md).
- **Multicast (mDNS) to find services:** the log collector matters most when devices can't
  reach each other, and then multicast doesn't work either. It also wakes phones with every
  question, Android's own discovery skips VPNs without the multicast flag, which an app can't
  set (seen on two phones), and libtelio's version has several bugs (`bugs.txt`). DNS-SD
  through libtelio's DNS server could later publish the same list to other programs.
- Dependencies between services, timers, watchdogs and starting on the first connection: not
  until something needs them.

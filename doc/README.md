# Docs for agents

Decisions, their reasons, and inner workings that are not obvious from the code.
Read the relevant doc before changing the area it covers, and update it in the
same change if it stops being true.

| Doc | Read it when working on |
|---|---|
| [architecture.md](architecture.md) | **Any code**: the layers and what belongs in each |
| [libtelio.md](libtelio.md) | Anything in the libtelio fork, or how `meshy-core` calls it |
| [membership.md](membership.md) | How nodes join and learn about each other, Nord's API, permissions |
| [hub.md](hub.md) | `meshy-hub`: its API, joining, the relay, and nginx in front of it |
| [services.md](services.md) | Things devices do for each other: writing or using a service, the service manager |
| [reports.md](reports.md) | Reports of problems: what causes one, the debug history, the log collector |
| [lan-routing.md](lan-routing.md) | Access to LANs behind nodes, routes, exit nodes |
| [dns.md](dns.md) | Names of devices, lookups on Linux and Android, libtelio's DNS server |
| [battery.md](battery.md) | Keepalives, relay settings, or anything that sends packets while idle |
| [clipboard.md](clipboard.md) | The shared clipboard: the service, the protocol, desktops and phones |
| [files.md](files.md) | Sending files between devices: the protocol, where they are stored, `meshy send` |
| [stun.md](stun.md) | Direct connections through NAT, and the server they need |
| [testing.md](testing.md) | **Any code**: which level to test at, and how to run Linux, Android and Windows |
| [ci.md](ci.md) | GitHub workflows, releases, versions, signing, the Debian package |
| [past_bugs/](past_bugs/README.md) | **Any bug hunt**: root causes found before, and how. Add yours when it's found |
| [logging.md](logging.md) | **Any code**: what to log, so a debug log explains what the code did and why |

## Writing docs

- One topic per file, listed in the table above.
- Record what was decided, why, and what was rejected. Don't restate the code.
- Refer to code by file and function name; line numbers go stale.
- Say how a claim is known: tested, read from code, or assumed.

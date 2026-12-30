# Logging

Applies to all our own code: `meshyd`, shared crates and later the apps.

## Why it matters

`meshyd` runs unattended on several machines, and problems depend on networks we
can't recreate: a NAT, a relay, a route added by something else. Consolidation also
makes effects appear away from their cause, because a fix may run seconds after the
change that made it necessary. Often the log is all we have.

**The test: from a debug log alone, a reader with the source can tell which path the
code took, and why.** Logging is part of a change, not something to add when
debugging. Review it like the code.

## What to log at debug

- **Triggers.** What started this run: a new peer map, a netlink event, the tick, a
  signal, a command.
- **Important branches.** Which one was taken, and the values that decided it. Include
  the quiet ones: skipping, falling back, returning early, retrying.
- **Differences.** For consolidation: requested, actual, and the action chosen.
- **Outcomes** of calls that leave our code: netlink, HTTP, libtelio. Failures include
  the full error.

Say why, not only what:

```rust
// Bad: which path, and why?
debug!("updating route");

// Good: trigger, deciding values, decision
debug!(?trigger, %subnet, ?requested, ?actual, "route differs, replacing it");
debug!(%error, "kernel WireGuard unavailable, falling back to neptun");
```

Not every `if` needs a line. Log a branch when taking the other one would have changed
what the user, the system or a peer sees.

## Levels

| Level | Use for |
|---|---|
| `error` | Something requested can't be done, and needs attention |
| `warn` | Unexpected, but handled: a retry, a fallback, an ignored config entry |
| `info` | What the user cares about: started, peer connected, path changed, stopped |
| `debug` | The execution trace described above |
| `trace` | High volume: consolidation runs that found nothing to do, full messages |

The fallback above is also worth a `warn` for the user; `debug` holds the details.

Runs that change nothing go to `trace`, because they repeat every few seconds and would
bury the rest. When a repeating condition starts or ends, log that at `debug` or above.

## How

- Use `tracing` with fields (`%subnet`, `?trigger`) instead of values built into the
  text, so logs can be filtered. libtelio logs through `tracing` as well, so both end
  up in one log, in order.
- **`trace` doesn't exist in release builds.** libtelio builds `tracing` with
  `release_max_level_debug`, and that applies to the whole program. Don't put anything
  there that is needed to understand a problem on a real machine.
- **Each device also keeps the last 2 hours at debug level,** whatever the normal log shows,
  unless the admin chose less for it. It sends them when something goes wrong, see
  [reports.md](reports.md). An `error` causes such a report, so use it only for what the table
  above says.
- `meshyd --log debug` or `MESHY_LOG`; on Android `adb logcat -s meshy`, with debug logs
  in debug builds.
- Put a consolidation run in a span that carries its trigger. Every line inside it then
  shows what caused it.
- **Lines of a service are in the span `service{name=...}`,** which the service manager adds. To
  see only one: `journalctl -u meshyd | grep 'service{name=logs'`. A task that a service starts
  itself needs `.in_current_span()`, or its lines lose the name.
- Log an error once, where it's handled. Pass it up with context elsewhere.
- **Never log secrets** at any level: private keys, preshared keys, Nord tokens,
  `Authorization` headers. Don't print whole config or state structs that hold them.
- libtelio hides IP addresses and domains in its log by default (`hide_user_data`).
  That makes network problems hard to follow, so logs with it turned off should be
  checked before sharing them.

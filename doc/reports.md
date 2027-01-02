# Reports of problems

When something goes wrong on a device, its logs of the last 2 hours end up on one device of the
network, where the cause can be found later. Decided with the project owner in December 2026.

| Part | Where | What it does |
|---|---|---|
| Rules | `reports.rs` in `meshy-core` | What causes a report, how often, and what it says |
| History | `history.rs` in `meshy-client` | The log of the last 2 hours, at debug level by default |
| Reports | `reports.rs` in `meshy-client` | Saves them, and sends them as soon as possible |
| Collector | `logs.rs` in `meshy-services` | The [service](services.md) "logs", and how to send to it |
| Per platform | `crash.rs`, `system.rs` in `meshyd`, `Logs.kt` in the app | Notices crashes, describes the device |

## What causes one

- **Somebody asks for it:** "Report a problem" in the app, or `meshy report "what I saw"`.
- **A path flaps:** a pair switches between direct and relay 5 times in 2 minutes, counting both
  directions. Or the relay connection is lost 5 times in 2 minutes. Idle and offline aren't
  counted, as they only say that nothing is known. Going direct only while there is traffic can't
  look like this, as that takes 5 minutes without traffic to end by default. Moving to another
  network starts over.
- **A crash,** noticed at the next start. `meshyd` keeps a file while it runs, with the id of
  the boot, so a reboot or power cut doesn't count. An error at the start does. Android tells
  the app how it ended, from Android 11 on. Being stopped to save memory isn't a crash.
- **A line with level `error`,** each place in the code once a day. Not those of neptun: it also
  writes them for wrong packets, which anyone can send, and a peer that restarts does (seen in E2E).
  All [tasks of libtelio that end](libtelio.md#when-one-of-its-tasks-ends) share one place, so a
  different one on the same day causes no report of its own. It's only in the log.

Automatic ones: one in 6 hours for the same cause and peer, 6 a day. That's kept in
`limits.json`, or a device that keeps crashing would forget it each time.

## Decisions

- **Each device decides alone, and sends only its own logs.** The hub isn't involved, apart from
  what it does for every service. Both ends of a flapping pair notice it, so both report it.
- **A log of its own at debug level,** next to the normal one, which stays at `info`: in 2 hours
  that only had 50 KB on a quiet server, too little to explain anything.
- **Without what only repeats the kernel's messages** (`DETAILED` in `reports.rs`). On three real
  devices with some traffic, 2 hours would have been 140 to 220 MB, so the 20 MB only held about
  15 minutes. Without them it's 18 to 60 MB: enough for 2 hours on a quiet device, and for
  about 40 minutes while many paths change. Calculated from logs of 10 minutes.
- **Without the names that apps look up**, at every level, as these show which websites someone
  visits. See [dns.md](dns.md#looked-up-names-stay-out-of-the-log).
- **The admin chooses the level on the hub's page** (`log_level` in the settings, for all or for one
  device), such as `info` for a device with an SD card. `debug` is the default, as problems can't
  be reproduced later. It's only about this history: the normal log has its own filter, and
  `error` lines cause reports at every level. Devices follow it without a new tunnel. A start is
  at `debug` until the saved network is read, and what was written before a change stays.
- **A report is saved at once, then sent.** Connections are often what's broken, and by the time
  they work, the history has moved on. Waiting reports may take 1 GB, then the oldest go.
- **Phones send right away,** also over mobile data, as reports are small.
- **At most 5 MB each.** If it's more, the oldest logs are left out.
- **Without a collector nothing is tried,** and with one that can't be reached, less and less
  often, up to once an hour. Otherwise it would cost battery.
- **A report about libtelio's end may arrive 70 s late.** The restart removes the tunnel for about
  50 ms just when the report is being sent. In GitHub's logs of 2026-12-31 the attempt began 15 to
  25 ms before that and never recovered, so it took 10 s to fail and 60 s until the next one. On
  littleworker the report was ready 240 ms earlier and arrived at once. The likely reason, tried
  only in a container: a connection opened without the tunnel gets the address of the normal
  network and keeps it when the tunnel is back. Accepted, as nothing is lost.

Rejected:

- **The hub as the collector:** it has little space, and shouldn't know what devices do.
- **The hub noticing that only some devices can reach another one:** devices report minutes
  apart, and a quiet one looks the same as one that can't be reached. So nothing reports a device
  that wrongly believes it's connected. Use the button.
- **Asking other devices for their logs as well.** Use the button on both.

## Reading them

They are in `/var/lib/meshy/collected` unless chosen otherwise, named by the time in UTC and the
device: `zless 2026-12-30_12-05-09.007_pixel5.log.gz`. First comes JSON with the reason,
`meshy status` and what the platform adds, such as errors of the network cards. Then an empty
line and the log. Those of both ends are next to each other.

What a device has not sent yet is in `/var/lib/meshy/logs/reports`, and its history one folder
above.

## Pitfalls

- **Whatever is logged at debug gets sent.** So the rule about secrets in
  [logging.md](logging.md) matters more than before. The E2E tests look for the private key in a
  report.
- Code of the history and of sending must not log with `error`, or it would report itself. A
  history that can't be written is silent, and `meshy report` then tells the reason.
- Two layers of `tracing` with a filter each have to be given as a list. With `and_then`, the
  stricter filter also counted for the other one (seen).
- **A line that logs another one while its text is made** got through every filter, and
  a harmless detail was reported as an error (seen, libtelio's `cross_ping_check` does it).
  `LogFilter::around` asks again, so use it for every layer with a filter of its own.
- Two `fmt` layers share the text of fields unless their formatters have different types, and
  then colors end up in the file.
- The Kotlin code logs to Android's log only, so its lines aren't in reports.

# Shared clipboard

Status: works between Linux devices and Android, in the E2E tests with sway and an emulated phone.
Tried by hand on 2026-12-30 with a OnePlus 5 (Android 10) and a Pixel 8 (Android 17) in the same
Wi-Fi: both directions, the tile, the screen off, and forced deep sleep. Not tested: KDE, and
copies during a night on battery.

| Part | Where | What it does |
|---|---|---|
| Service | `clipboard.rs` in `meshy-services` | Keeps the newest copy, sends it to the others and asks them |
| Protocol | `clipboard/talk.rs` and `clipboard/serve.rs` there | HTTP. The table of requests is in `talk.rs` |
| User's socket | `desktop.rs` in `meshyd` | Between the service and the user's session. Implements the trait `Place` |
| Desktop | `cli/clipboard.rs` and `cli/wayland.rs` in `meshyd` | `meshy clipboard`, `meshy copy`, `meshy paste` |
| Phone | `clipboard.rs` in `meshy-android`, `Clipboard.kt` in the app | Receiving, "Send to my devices" and the tile. Implements `Place` as well |

`exec meshy clipboard` in sway's config connects the desktop. It waits while the service is off.

## Decisions

Made with the project owner in December 2026, unless something else is said.

- **"Receive automatically" is a switch per device,** on by default, also for phones. It costs a
  phone about 10 s of its modem per copy. [battery.md](battery.md) has numbers for frequent ones.
- **"Send automatically" is a switch per Linux device,** off by default. While it's off,
  `meshy copy` sends what is on the clipboard, for example with a key binding.
- **Both ends prove that they are little-meshy,** with a secret from the keys of both devices
  (`Manager::prove`). The address isn't enough: every app on a phone has it, and the clipboard
  often holds passwords. Proving only who asks wouldn't do either, because an app could listen on
  the port that the service had before. It also keeps web pages out.
- **Only devices where the service is on can send or ask.**
- **Photos and files don't belong here,** but to [file sharing](files.md). This is for text, and
  maybe later for images that were copied.
- **The device where something was copied sends it to all others itself.** Nobody sends on what it
  got, so nothing can go in circles.
- **The newest copy wins, by its age.** Devices say how long ago something was copied, so their
  clocks don't have to agree. The time on the way makes it look younger, usually by less than a
  second.
- **Nothing is stored,** and nothing of it is in logs, only its size.
- **At most 500,000 bytes.** Android passes at most 1 MiB between apps, and up to version 10 each
  letter takes two bytes there. Tried on a phone with Android 10: 510,000 letters worked and 530,000
  didn't. A tablet with Android 11 took 1,030,000. The sender can't know which one it is.

## How it behaves

- **An older copy never replaces a newer one,** also when a device comes back: it asks the others at
  the start, and `meshy clipboard` knows when the desktop's clipboard changed last.
- **Phones are never asked,** only sent to, because each question would wake their modem.
- **Not sent:** what a password manager marks as secret (`x-kde-passwordManagerHint`), files copied in
  a file manager, and everything that isn't text. `meshy copy` refuses these as well.
- Text that is only selected, for the middle mouse button, isn't shared.
- What comes from another device is gone from the desktop's clipboard when `meshy clipboard`
  ends, as with any program on Wayland.
- **Whoever sends or asks gets an answer soon:** 2 s after the first device, the others count as
  missing, although sending to them goes on. Otherwise one that is off would delay each copy.
- A device that can't be reached isn't tried again. It asks when its service starts, but a laptop
  that slept misses what was copied meanwhile, until the next copy or `meshy paste`.

## Android

- **Apps can set the clipboard in the background, but not read it** (since Android 10). Tried on a
  tablet with Android 11: setting works while the app is idle, with the screen off and on the lock
  screen. So copies arrive by themselves, but sending needs a tap.
- **"Send to my devices"** is in the menu for selected text and in the share menu, for text and links
  only. Some text fields don't offer the first one, as Android leaves it out for those without an id.
- **A tile in the Quick Settings gets the newest copy,** for phones that don't receive by themselves.
  It opens an activity without a screen, because only that closes the panel, which would hide
  the notice.
- **Copies can be missed while the phone sleeps,** as Android can block the app's network then
  (see [battery.md](battery.md)), and the sender doesn't try again. The tile gets them.
- **Unlocking asks nobody.** Until 0.5.0 each unlock asked the Linux devices for the newest copy. On
  a real phone that opened a direct connection each time, which stayed for 5 minutes and woke the
  modem every 11 to 25 s, see [battery.md](battery.md#measured). Dropped by the project owner on
  2027-01-01, as copies are sent right away anyway. If too many get lost: the sender could try again
  when the phone is back.
- **In forced deep sleep copies still arrived,** within 2 s, on Android 10 and on Android 17 on
  battery. The VPN is a foreground service, and those are exempt from the block. In a real night the
  processor may sleep as well, which wasn't tested.
- **Notices need a visible activity** from Android 13 on. The app has no permission for notifications,
  and without it Android drops a toast unless the app is in front. So the activity behind "Send to
  my devices" and the tile can't be seen, but stays until its notice is shown, for at most 4 s.
- **Any app on the phone can open "Send to my devices"** with a text of its own, as with every entry in
  the share menu, and so put something on the other clipboards. Accepted, as it can't read
  anything, and the user sees the notice.

## Pitfalls

- **`meshyd` can't reach the desktop itself:** it's root, outside of the session. The socket
  `/run/meshy-clipboard.sock` only belongs to the user chosen on the hub, so the group `meshy` isn't
  needed for it. Without that check, every user of the machine could read the clipboard.
- **Only one copy at a time goes to each device** (`Delivered`), always the newest. Otherwise an older
  one could overtake it and look younger.
- **Whoever asks a program on Wayland for its text has to read all of it.** `wl-copy` ends when it
  can't write everything, and then the user's clipboard is empty (found with the E2E test). So a
  text is only asked for when it's sent, and a text that's too long is still read to its end.
- **We mark what we put on the desktop's clipboard** with a type of our own. Otherwise it would look
  like a new copy and go back to all others.
- **GNOME doesn't have the protocol** that lets a program without a window use the clipboard
  (`wlr-data-control`).

## Rejected

- **Telling the others only that there is something new,** and sending it when somebody pastes: that
  wakes phones just as much, and fails when the device with the text is gone.
- **The newest copy on the hub:** the hub would see it, and has to be reachable.
- **`wl-paste --watch`:** needs another package, and doesn't tell what is marked as secret.

Left for later: images, X11 and GNOME, and copies that a sleeping laptop missed.

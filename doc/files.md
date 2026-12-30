# Sending files

Status: Linux can send and receive, with `meshy send`, the menu of the file manager PCManFM, and
the [service](services.md) "files". So can Android, with the share button of other apps.

| Part | Where | What it does |
|---|---|---|
| Receiving | `files.rs`, `files/receive.rs` in `meshy-services` | The service, a server for tus |
| Sending | `files/send.rs` in `meshy-services` | A client that goes on after a broken connection |
| Names | `files/names.rs` in `meshy-services` | Cleans what the sender says |
| Storage | `downloads.rs` in `meshyd` | A user's folder. Implements the trait `Storage` |
| Command | `cli/send.rs` in `meshyd` | `meshy send photo.jpg notes.txt laptop` |
| Desktop | `cli/desktop.rs` in `meshyd`, `packaging/meshy-send.desktop` | `meshy send --ask`: a window to choose the device, and notifications |
| Android, Rust | `files.rs` in `meshy-android` | Connects the service and `Sender` with Kotlin |
| Android, Kotlin | `PhoneDownloads`, `ShareActivity`, `SendService`, `Outgoing`, `Notifications` | Storage, choosing the device, sending in the background, opening what was shared |

## Decisions

Made with the project owner in December 2026, unless something else is said.

- **A service that the admin turns on per device.** Sending needs nothing, only receiving does.
- **Every device of the network may send, without being asked about.** WireGuard proves which
  device it is. It can't tell which program on it, so any app on a phone could send files to
  the others. Accepted, as they only end up in the folder for downloads and nothing opens them.
- **The protocol is [tus](https://tus.io/protocols/resumable-upload) 1.0.0** with the extensions
  creation, expiration and termination: HTTP that can continue after a broken connection.
- **It's written by us, on top of `hyper`,** which was there already. The crates for tus were
  all young, and storing the files is the larger part anyway. An E2E test uses tuspy, a client
  that isn't ours, to show that we follow the standard.
- **On Linux files belong to one user,** chosen on the hub's page. By default that's the first
  one from `/etc/passwd` that people log in with, or root if there is none. The folder is what
  the desktop uses for downloads, which has another name in some languages.
- **`meshy send` transfers the files itself,** with the rights of whoever runs it. So `meshyd`
  never reads files for somebody else, and only says where the other device is.
- **Refused if less than 1 GB would stay free,** counting what other files still need.

## How it behaves

- An unfinished file is hidden: `.<id>.meshy-part` in the same folder. It's removed when the
  sender stops, after an hour without a request, and when the service starts or stops. Not when its settings change, as files may be arriving.
- A file never replaces another one. It becomes `photo (1).jpg`.
- "Sent" means that the file is on the disk of the other device (`fsync`), under its name.
- The sender tries for 10 minutes after the last progress, or for 1 minute if the device has
  never answered. Progress is what was sent, as the other device only confirms what it has when a
  request ends. Otherwise, sending something for more than 10 minutes would leave no time at all.
- Leaving the Wi-Fi doesn't break a transfer, as the addresses in the mesh stay the same. Tested
  between a direct path and the relay, not on a real phone.
- Names of files aren't logged, as logs go to another device when something goes wrong.

- The person hears once about all files that a device sends in one go. That's until it closes its
  last connection, so `Sender` uses the same one for all files.

## The desktop on Linux

- **An entry in the menu for files,** by the [standard for that](https://www.freedesktop.org/wiki/Specifications/desktop-actions-spec/)
  that PCManFM knows. Not a program for "Open with", which could become the one that opens
  files that have none.
- **`zenity` and `notify-send` do the showing.** The package only suggests them, as recommended
  ones would bring a desktop's libraries to every server.
- `meshyd` runs `notify-send` as the user, on the user's bus in `/run/user`.
- Tried by hand in a container with a virtual screen, PCManFM 1.3.2, dunst and zenity 3.44:
  choosing, progress, stopping, and the notification about received files. No test repeats that.
- PCManFM shows the `Tooltip` of an entry instead of its name if there is one (seen).
- `notify-send` keeps the number of the notification to itself until somebody clicks, unless
  `stdbuf` makes it write at once (seen).

## Android

- **Received files go through Android's `MediaStore`,** marked as pending until they are complete.
  That needs no permission from Android 10 on. Before, the app would need access to all files, so
  Android 9 can only send.
- **Sending is a foreground service** of the type `dataSync`, whose notification has the progress
  and a button to cancel. Android gives it 6 hours a day from Android 15 on (from its docs).
- **The share screen opens on top of the other app,** asks the hub at once whether the devices
  are still right, and can turn little-meshy on.
- Only `content:` addresses are sent. With a path, another app could name one of our own files.
- Some apps hand over a stream instead of a file. It's copied first, because continuing after an
  interruption needs a file. Text becomes a small `.txt` file.
  For text the share menu also has "Send to my devices", which puts it on the
  [clipboards](clipboard.md) of the others instead.
- The permission to read a shared file ends with the screen that got it, so it's handed on to
  `SendService`, which keeps it until `stopSelf` with the id of that share.
- **Sleep doesn't stop a transfer.** Android counts an app with an open VPN as a "bound foreground
  service", which keeps its network and its wake lock. Measured while receiving: at full speed in
  deep and light doze on an emulated Android 16, and on a tablet with Android 11, lying there
  without its cable and with the screen off for 5 minutes.
- **Losing the Wi-Fi does, until it's back.** That tablet lost it then, and its driver can't look for
  networks while the screen is off, so it only came back when somebody turned the screen on. While
  sending, a minute without Wi-Fi was no problem: it went on 40 s after it was back.
- The app asks for the permission for notifications when it needs one the first time: when a file
  is shared, or on its own screen once the phone takes files.

## Pitfalls

- **Requests with an `Origin` header are refused.** Browsers add it to everything that isn't just
  reading. Without that check, any web page open on one device could send files to the others.
- **A request can end at any `await`,** when `hyper` notices that the connection is gone. What
  an upload has got is therefore read from its file each time, in `Upload::take`, and saving
  goes on in a task of its own.
- **The newest request about an upload interrupts the one before.** When a connection dies
  silently, the old request would otherwise hold the file for 2 minutes, while the sender is
  already back.
- **`meshyd` is root, so it takes the user's rights for each step that uses a path** (`as_user`).
  Otherwise a user could make their folder a link to `/etc/cron.d` and send a file to it. Linux
  has these rights per thread, so it's done in a thread that ends right after. Other groups of the
  user don't count.
- Timeouts are 2 minutes, because the network can take 75 s to notice a dead direct path.
- `meshy send` has to be allowed to use `meshyd`'s socket: as root, or in the group `meshy`,
  which the package creates.

## Rejected

- **A protocol of our own,** like that of the log collector: it would have to invent all that tus has.
- **Plain HTTP `PUT`:** can't continue, and devices with different versions would need both later.
- **LocalSend's protocol:** more steps per file, and its way to find devices doesn't work in the
  mesh. It would be the choice for sending to devices without little-meshy.
- **WebDAV:** far more than sending needs. Maybe later, to browse files.
- **SFTP:** needs an SSH server with users on every phone.
- **Checksums and encryption:** WireGuard has both.
- **Sending the date of a file:** new files would be sorted between old ones.

Left for later: folders, devices that are offline, and showing the name a file got.

# little-meshy

A lightweight peer-to-peer mesh VPN for personal use, with access to LANs behind
mesh nodes. Built on [libtelio](https://github.com/NordSecurity/libtelio).

Status: Linux and Android devices join through a hub on your own server, and reach each
other directly or through it. LAN access isn't implemented yet.

## Trying it

One server that everyone can reach runs the hub, see [doc/hub.md](doc/hub.md#on-a-server). Create an invite for each device there, or on its web page:

    meshy-hub invite laptop

Releases have an Android app and Debian packages for amd64, arm64 and armhf, `meshyd` for devices and `meshy-hub` for the server. On a Linux machine, as root:

    apt install ./meshyd_*_$(dpkg --print-architecture).deb
    systemctl enable --now meshyd
    meshy join       # asks for the code of the invite
    meshy status     # who is connected, and how
    meshy send photo.jpg notes.txt laptop

A device takes files once "Receive files" is turned on for it on the hub's page. To use `meshy` without root, also from the menu of the file manager PCManFM, join its group with `usermod -aG meshy <user>` and log in again. The menu needs the packages `zenity` and `libnotify-bin`.

With "Shared clipboard" turned on for some devices there, what is copied on one can be pasted on the others. On sway or KDE, start `meshy clipboard` with the desktop, for example with `exec meshy clipboard` in sway's config. `meshy copy` and `meshy paste` do it by hand, also without a desktop.

On Android, scan the QR code of the invite with the camera, or paste its code in the app. To send files, choose little-meshy behind the share button of any app. If an app doesn't work while little-meshy is on, add it to "Apps without the mesh" in the app. Android Auto is on that list from the start.

Everything else is set at the hub. Devices ask it for changes every 5 minutes, or at once
with `meshy refresh`. Don't run `meshyd` next to the NordVPN app: both use 100.64.0.0/10.

## Developing

Builds and tests run in containers, see `./dev help` and [doc/testing.md](doc/testing.md).

## Getting the source

    git clone --recurse-submodules https://github.com/Jauler/little-meshy.git

or, in an existing checkout:

    git submodule update --init

## Layout

- `crates/`: our Rust code, see [doc/architecture.md](doc/architecture.md)
- `android/`: the Android app
- `tests/e2e/`: several nodes in containers
- `doc/`: decisions and inner workings, written for agents
- `libtelio/`: submodule, [our fork](https://github.com/Jauler/libtelio) with patches on the `meshy` branch, based on v8.1.3

## License

GPL-3.0-only, see [LICENSE](LICENSE). This is the license of libtelio, which our code
links to.

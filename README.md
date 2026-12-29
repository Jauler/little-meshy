# little-meshy

A lightweight peer-to-peer mesh VPN for personal use, with access to LANs behind
mesh nodes. Built on [libtelio](https://github.com/NordSecurity/libtelio).

Status: Linux and Android nodes that share a hand-written network file can reach each
other, directly or through a relay. LAN access isn't implemented yet.

## Trying it

Releases have a Debian package and an Android app. On every Linux machine, as root:

    apt install ./meshyd_*.deb
    meshy init --name laptop --ip 100.64.1.1

This creates its key and prints an entry for the network file. The Android app shows the
same for the phone. Put all entries and a relay into one `/etc/meshy/network.toml`, and copy
that file to every machine:

    [[node]]
    name = "laptop"
    ip = "100.64.1.1"
    key = "..."

    [[relay]]
    host = "relay.example.com"
    ip = "192.0.2.1"
    port = 443

The relay is Tailscale's `derper`. Add `tls = false` if it runs without TLS. Then:

    meshy check      # finds mistakes in the file
    systemctl enable --now meshyd
    meshy status     # who is connected, and how
    meshy reload     # after changing the file

On Android, import the file in the app. Don't run `meshyd` next to the NordVPN app: both
use 100.64.0.0/10.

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

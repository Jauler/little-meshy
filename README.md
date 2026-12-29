# little-meshy

A lightweight peer-to-peer mesh VPN for personal use, with access to LANs behind
mesh nodes. Built on [libtelio](https://github.com/NordSecurity/libtelio).

Status: early setup, nothing usable yet.

## Getting the source

    git clone --recurse-submodules https://github.com/Jauler/little-meshy.git

or, in an existing checkout:

    git submodule update --init

## Layout

- `doc/`: decisions and inner workings, written for agents
- `libtelio/`: submodule, [our fork](https://github.com/Jauler/libtelio) with patches on the `meshy` branch, based on v8.1.3

## License

GPL-3.0-only, see [LICENSE](LICENSE). This is the license of libtelio, which our code
links to.

# little-meshy

A lightweight peer-to-peer mesh VPN for personal use, with access to LANs behind
mesh nodes. Built on [libtelio](https://github.com/NordSecurity/libtelio).

Status: early setup, nothing usable yet.

## Getting the source

    git clone --recurse-submodules <repo>

or, in an existing checkout:

    git submodule update --init

## Layout

- `doc/`: decisions and inner workings, written for agents
- `libtelio/`: submodule with our patches on top of v8.1.3

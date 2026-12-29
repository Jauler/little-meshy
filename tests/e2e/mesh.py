"""Nodes in containers, and what the tests do with them."""

import json
import os
import subprocess
import time
from pathlib import Path

HERE = Path(__file__).parent
RELAY = '[[relay]]\nhost = "10.77.0.2"\nip = "10.77.0.2"\nport = 8765\ntls = false\n'


def run(*command, check=True, timeout=30, **options):
    result = subprocess.run(
        command, capture_output=True, text=True, timeout=timeout, **options)
    if check and result.returncode:
        raise AssertionError(f"{command} failed:\n{result.stdout}{result.stderr}")
    return result


def compose(etc, *arguments):
    environment = os.environ | {"MESHY_ETC": str(etc)}
    command = ["docker", "compose", "-f", HERE / "compose.yaml", *arguments]
    # Long enough to build the images the first time
    return run(*command, env=environment, timeout=900)


def wait_until(condition, seconds, what):
    """Polls, and returns how long it took."""
    start = time.monotonic()
    while not condition():
        if time.monotonic() - start > seconds:
            raise AssertionError(f"not within {seconds} s: {what}")
        time.sleep(0.1)
    return time.monotonic() - start


class Node:
    def __init__(self, name, ip):
        self.name, self.ip = name, ip
        self.container = f"meshy-e2e-{name}-1"
        self.block = None

    def __repr__(self):
        return self.name

    def run(self, command, check=True):
        return run("docker", "exec", self.container, "sh", "-c", command, check=check)

    def init(self):
        self.block = self.run(f"meshy init --name {self.name} --ip {self.ip}").stdout

    def start(self):
        adapter = self.name.rstrip("0123456789")
        self.run(f"echo 'adapter = \"{adapter}\"' > /tmp/meshyd.toml")
        log = "debug,telio=debug,neptun=info"
        self.run(f"meshyd --config /tmp/meshyd.toml --log {log} 2>> /tmp/log & sleep 0.1")
        wait_until(lambda: self.status() is not None, 10, f"meshyd on {self} answers")

    def stop(self, signal="TERM"):
        self.run(f"pkill -{signal} -x meshyd", check=False)
        gone = lambda: self.run("pgrep -x meshyd", check=False).returncode != 0
        wait_until(gone, 10, f"meshyd on {self} stops")

    def status(self):
        result = self.run("meshy status --json", check=False)
        return json.loads(result.stdout) if result.returncode == 0 else None

    def link(self, peer):
        """How this node reaches a peer, or None if the peer isn't in its network."""
        peers = (self.status() or {}).get("peers", [])
        return next((p["link"] for p in peers if p["name"] == peer.name), None)

    def pings(self, peer, count=3):
        command = f"ping -c {count} -i 0.2 -W 2 {peer.ip}"
        return self.run(command, check=False).returncode == 0

    def log(self):
        return self.run("cat /tmp/log", check=False).stdout


class Phone(Node):
    """The Android app in an emulator. Commands run inside the emulated phone."""

    APP = "lt.meshy.app.debug"

    def adb(self, *arguments, check=True):
        return run("docker", "exec", self.container, "adb", *arguments, check=check)

    def run(self, command, check=True):
        return self.adb("shell", command, check=check)

    def app(self, what, **extras):
        extras = "".join(f" --es {k} {v}" for k, v in extras.items())
        self.run(f"am start -n {self.APP}/lt.meshy.app.DebugActivity --es do {what}{extras}")

    def boot(self):
        booted = lambda: "1" in self.run("getprop sys.boot_completed", check=False).stdout
        wait_until(booted, 120, "the phone starts")
        online = lambda: self.run("ip route get 10.77.0.2", check=False).returncode == 0
        wait_until(online, 30, "the phone is online")
        # The app has to work without them
        self.run("pm disable-user --user 0 com.google.android.gms")
        self.adb("install", "/apk/app-debug.apk")
        self.run(f"appops set {self.APP} ACTIVATE_VPN allow")

    def init(self):
        self.app("entry", name=self.name, ip=self.ip)
        read = f"run-as {self.APP} cat files/entry.toml"
        wait_until(lambda: self.run(read, check=False).returncode == 0, 10, "the entry is written")
        self.block = self.run(read).stdout

    def import_network(self):
        self.adb("push", "/etc/meshy/network.toml", "/data/local/tmp/network.toml")
        self.run(f"run-as {self.APP} cp /data/local/tmp/network.toml files/network.toml")

    def start(self):
        self.app("on")
        wait_until(self.has_tunnel, 15, "the tunnel is open")

    def stop(self):
        self.app("off")
        wait_until(lambda: not self.has_tunnel(), 15, "the tunnel is closed")

    def has_tunnel(self):
        return self.ip in self.run("ip -4 addr show", check=False).stdout

    def link(self, peer):
        lines = [l for l in self.log().splitlines() if f"connection changed peer={peer.name} " in l]
        return lines[-1].split("link=")[1].split()[0] if lines else None

    def log(self):
        return self.adb("logcat", "-d", "-s", "meshy:*", "AndroidRuntime:E", check=False).stdout


class Network:
    """The network file all nodes share"""

    def __init__(self, etc):
        self.file = etc / "network.toml"

    def write(self, nodes):
        # In place, because the containers have the folder mounted
        self.file.write_text("".join(n.block for n in nodes) + RELAY)

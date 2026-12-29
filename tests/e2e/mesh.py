"""Nodes in containers, and what the tests do with them."""

import json
import os
import subprocess
import time
from pathlib import Path

HERE = Path(__file__).parent
RELAY = '[[relay]]\nhost = "10.77.0.2"\nip = "10.77.0.2"\nport = 8765\ntls = false\n'


def run(*command, check=True, **options):
    result = subprocess.run(command, capture_output=True, text=True, **options)
    if check and result.returncode:
        raise AssertionError(f"{command} failed:\n{result.stdout}{result.stderr}")
    return result


def compose(etc, *arguments):
    environment = os.environ | {"MESHY_ETC": str(etc)}
    return run("docker", "compose", "-f", HERE / "compose.yaml", *arguments, env=environment)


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


class Network:
    """The network file all nodes share"""

    def __init__(self, etc):
        self.file = etc / "network.toml"

    def write(self, nodes):
        # In place, because the containers have the folder mounted
        self.file.write_text("".join(n.block for n in nodes) + RELAY)

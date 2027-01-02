"""Nodes in containers, and what the tests do with them."""

import json
import subprocess
import time
import xml.etree.ElementTree as ElementTree
from itertools import combinations
from pathlib import Path

HERE = Path(__file__).parent
LOGS = HERE / "logs"

def run(*command, check=True, timeout=30, **options):
    result = subprocess.run(
        command, capture_output=True, text=True, timeout=timeout, **options)
    if check and result.returncode:
        raise AssertionError(f"{command} failed:\n{result.stdout}{result.stderr}")
    return result


def compose(*arguments):
    command = ["docker", "compose", "-f", HERE / "compose.yaml", *arguments]
    # Long enough to build the images the first time
    return run(*command, timeout=900)


def save_logs():
    """All that the containers have logged, before they are removed. Routers have no log."""
    names = run("docker", "ps", "--all", "--filter", "name=^/?meshy-(e2e|nat)-",
                "--format", "{{.Names}}").stdout.split()
    for name in names:
        run("docker", "cp", f"{name}:/tmp/log", LOGS / f"{name}.log", check=False)


def wait_until(condition, seconds, what):
    """Polls, and returns how long it took."""
    start = time.monotonic()
    while not condition():
        if time.monotonic() - start > seconds:
            raise AssertionError(f"not within {seconds} s: {what}")
        time.sleep(0.1)
    return time.monotonic() - start


def one_by_one(nodes):
    """For whatever makes nodes connect to each other. Handshakes can cancel each other for
    a long time when both ends start at once, see doc/past_bugs/nodes-without-a-session.md."""
    for i, node in enumerate(nodes):
        if i:
            time.sleep(2)
        yield node


class Container:
    def __init__(self, name):
        self.name = name
        self.container = f"meshy-e2e-{name}-1"

    def __repr__(self):
        return self.name

    def run(self, command, check=True):
        return run("docker", "exec", self.container, "sh", "-c", command, check=check, timeout=60)

    def log(self):
        return self.run("cat /tmp/log", check=False).stdout

    def ask(self, ip, port, text):
        """One line to the echo service, and its answer. None if it can't be reached."""
        answer = self.run(f"timeout 4 bash -c 'exec 3<>/dev/tcp/{ip}/{port} && echo {text} >&3 "
                          "&& cat <&3'", check=False)
        return answer.stdout.strip() if answer.returncode == 0 else None

    def kill(self, program, signal="TERM"):
        self.run(f"pkill -{signal} -x {program}", check=False)
        gone = lambda: self.run(f"pgrep -x {program}", check=False).returncode != 0
        wait_until(gone, 10, f"{program} on {self} stops")


class Hub(Container):
    """Hands out the network and relays. It also has two DNS servers, in place of the internet."""

    # By address, what each answers for all names
    DNS = {"10.77.0.2": "192.0.2.2", "10.77.0.3": "192.0.2.3"}

    CONFIG = r"""
url = \"http://10.77.0.2:8080\"
public_ip = \"10.77.0.2\"
listen = \"0.0.0.0:8080\"
allow_http = true
log = \"debug\"
"""
    # Quick to notice a dead path
    SETTINGS = {"providers": ["local"], "endpoint_interval_secs": 5,
                "keepalive_direct_secs": 5, "keepalive_relayed_secs": 5, "poll_minutes": 1,
                "dns_servers": ["10.77.0.2"],
                # The hub wants more than what the checks of a direct path need
                "upgrade_bytes_per_sec": 200, "idle_bytes_per_sec": 150}
    # What phones need, see doc/battery.md, but going back to the relay sooner
    BATTERY = {"keepalive_direct_secs": 25, "keepalive_relayed_secs": 0,
               "upgrade_bytes_per_sec": 120, "idle_bytes_per_sec": 100, "idle_timeout_secs": 15}

    def start(self):
        self.run(f'printf "{self.CONFIG}" > /tmp/hub.toml')
        self.run("meshy-hub run --config /tmp/hub.toml 2>> /tmp/log & sleep 0.1")
        answers = lambda: self.run("meshy-hub list", check=False).returncode == 0
        wait_until(answers, 10, "the hub answers")

    def start_dns(self):
        self.run("ip addr replace 10.77.0.3/24 dev eth0")
        for server, answer in self.DNS.items():
            self.run(f"python3 /dns.py {server} {answer} > /tmp/dns-{server} 2>&1 & sleep 0.1")

    def asked_for(self, name, server="10.77.0.2"):
        """How often one of the DNS servers was asked for a name or something below it"""
        asked = [line.split()[0] for line in self.run(f"cat /tmp/dns-{server}").stdout.splitlines()]
        return sum(f".{a}".endswith(f".{name}") for a in asked)

    def stop(self):
        self.kill("meshy-hub")

    def invite(self, name):
        return self.run(f"meshy-hub invite {name}").stdout.strip()

    def remove(self, node):
        self.run(f"meshy-hub remove {node.name}")

    def member(self, node):
        return next((m for m in self.members() if m["name"] == node.name), None)

    def members(self):
        return json.loads(self.run("meshy-hub list --json").stdout)["members"]

    def key(self, node):
        """As in addresses"""
        return self.member(node)["key"].translate({43: "-", 47: "_", 61: None})

    def put(self, path, value, method="PUT"):
        answer = self.run(
            f"curl -sS --fail-with-body --unix-socket /run/meshy-hub.sock -X {method} "
            f"-H 'content-type: application/json' -d '{json.dumps(value)}' http://hub/v1/{path}")
        return json.loads(answer.stdout or "null")

    def routes(self):
        return self.put("routes", None, "GET")

    def route(self, network, gateway, *devices, id=None):
        """A network behind a node, for these nodes or for all. With an id, it changes that one."""
        keys = [self.member(d)["key"] for d in devices] or None
        value = {"network": network, "gateway": self.member(gateway)["key"], "devices": keys}
        if id:
            self.put(f"routes/{id}", value)
            return id
        return self.put("routes", value, "POST")["id"]

    def remove_routes(self):
        for route in self.routes():
            self.put(f"routes/{route['id']}", None, "DELETE")

    def set(self, **values):
        """Settings for all"""
        self.put("settings", self.SETTINGS | values)

    def set_for(self, node, **values):
        """What a node does differently"""
        self.put(f"members/{self.key(node)}/settings", values)

    def direct(self, mode, *nodes):
        """When each pair of these nodes uses a direct path"""
        for a, b in combinations(nodes, 2):
            self.put(f"members/{self.key(a)}/direct/{self.key(b)}", {"direct": mode})

    def choose(self, node, enabled=True, service="echo", rules={}, **config):
        """What a node does with a service"""
        self.put(f"members/{self.key(node)}/services/{service}",
                 {"enabled": enabled, "config": config, "rules": rules})
        node.refresh()

    def service(self, node, name="echo"):
        """What the web page shows about a service of a node, or None if it has none"""
        return next((s for s in self.member(node)["services"] if s["name"] == name), None)

    def usage(self, node, name="echo"):
        return (self.service(node, name) or {}).get("usage", {}).get("state")

    def applied(self, node):
        return self.member(node)["applied"]

    def traffic(self, node, peer):
        """What a node has reported up to now, by path and direction"""
        # Times are in seconds, so a new report has to be from a later one
        time.sleep(1.1)
        now = int(self.run("date +%s").stdout)
        node.refresh()
        reported = lambda: (self.member(node)["links"] or {}).get("reported_at", 0) >= now
        wait_until(reported, 20, f"{node} reports its traffic")
        keys = [self.member(n)["key"] for n in (node, peer)]
        whose = self.key(node)
        answer = self.run("curl -sS --fail-with-body --unix-socket /run/meshy-hub.sock "
                          f"'http://hub/v1/traffic?hours=2&member={whose}'").stdout
        found = [d for d in json.loads(answer)["devices"] if d["key"] == keys[1]]
        return {(path, way): sum(d[path][way] for d in found)
                for path in ("direct", "relayed") for way in ("sent", "received")}


class Node(Container):
    ip = None

    def start_resolved(self):
        """As systemd would do it. Everything that this node looks up goes there."""
        self.run("mkdir -p /run/dbus /run/systemd/resolve /etc/systemd/resolved.conf.d && "
                 "chown systemd-resolve: /run/systemd/resolve && "
                 "printf '[Resolve]\\nDNS=10.77.0.2\\n' > /etc/systemd/resolved.conf.d/test.conf && "
                 # Docker has mounted it, so it can't be replaced
                 "echo nameserver 127.0.0.53 > /etc/resolv.conf && "
                 "{ pgrep -x dbus-daemon || dbus-daemon --system --fork; } && "
                 "{ /lib/systemd/systemd-resolved 2>> /tmp/log & } ; sleep 0.1")
        wait_until(lambda: self.looks_up("ready.test"), 10, f"{self} can look up names")

    def looks_up(self, name):
        """The address, or None if there is no such name"""
        found = self.run(f"timeout 10 getent ahostsv4 {name}", check=False).stdout.split()
        return found[0] if found else None

    def start(self):
        adapter = self.name.rstrip("0123456789")
        self.run(f"printf 'adapter = \"{adapter}\"\ntest_services = true\n' > /tmp/meshyd.toml")
        log = "debug,telio=debug,neptun=info"
        self.run(f"meshyd --config /tmp/meshyd.toml --log {log} 2>> /tmp/log & sleep 0.1")
        answers = lambda: "isn't running" not in self.run("meshy status", check=False).stderr
        wait_until(answers, 10, f"meshyd on {self} answers")

    def stop(self, signal="TERM"):
        self.kill("meshyd", signal)

    def join(self, hub):
        self.run(f"echo {hub.invite(self.name)} | meshy join")
        self.joined(hub)

    def joined(self, hub):
        """Most tests want direct paths without traffic. All nodes have to ask the hub for it."""
        self.ip = hub.member(self)["ip"]
        for other in hub.members():
            if other["name"] != self.name:
                hub.direct("always", self, Node(other["name"]))

    def refresh(self):
        self.run("meshy refresh")

    def status(self):
        result = self.run("meshy status --json", check=False)
        return json.loads(result.stdout) if result.returncode == 0 else None

    def link(self, peer):
        """How this node reaches a peer, or None if the peer isn't in its network."""
        peers = (self.status() or {}).get("peers", [])
        return next((p["link"] for p in peers if p["name"] == peer.name), None)

    def pings(self, peer, count=3):
        return self.pings_ip(peer.ip, count)

    def pings_ip(self, ip, count=3):
        command = f"ping -c {count} -i 0.2 -W 2 {ip}"
        return self.run(command, check=False).returncode == 0

    def tunnel(self):
        """The number of its interface, a new one for each tunnel. None without one."""
        lines = self.run("ip -o -4 addr show", check=False).stdout.splitlines()
        return next((line.split(":")[0] for line in lines if f" {self.ip}/" in line), None)

    def break_libtelio(self):
        """Ends its relay task with an error. Only debug builds can do it."""
        self.run("pkill -USR1 -x meshyd")

    def echo_contacts(self):
        """Where the echo service runs, as this node knows it: name of the node and port"""
        providers = (self.status() or {}).get("providers", [])
        return {p["member"]["name"]: p["contact"]["port"] for p in providers if p["name"] == "echo"}


class Phone(Node):
    """The Android app in an emulator. Commands run inside the emulated phone."""

    APP = "lt.meshy.app.debug"
    asked = 0

    def adb(self, *arguments, check=True):
        return run("docker", "exec", self.container, "adb", *arguments, check=check)

    def run(self, command, check=True):
        return self.adb("shell", command, check=check)

    def app(self, what, **extras):
        extras = "".join(f" --es {k} {v}" for k, v in extras.items())
        self.run(f"am start -n {self.APP}/lt.meshy.app.DebugActivity --es do {what}{extras}")

    def private(self, command):
        """In the app's own folder"""
        return self.run(f"run-as {self.APP} {command}", check=False).stdout

    def wait_until_booted(self):
        booted = lambda: "1" in self.run("getprop sys.boot_completed", check=False).stdout
        wait_until(booted, 120, "the phone starts")
        online = lambda: self.run("ip route get 10.77.0.2", check=False).returncode == 0
        wait_until(online, 30, "the phone is online")

    def reboot(self):
        """Only the phone, as its container and the emulator keep running"""
        this = lambda: self.run("cat /proc/sys/kernel/random/boot_id", check=False).stdout.strip()
        before = this()
        self.adb("reboot")
        wait_until(lambda: this() not in ("", before), 120, "the phone starts again")
        self.wait_until_booted()

    def update(self):
        """To the same version, which stops the app like any other update"""
        self.adb("install", "-r", "/apk/app-debug.apk")

    def asked_to_start(self):
        """What the app logged when Android last asked it. Empty after a reboot, until then."""
        lines = self.run("logcat -d -v epoch -s meshy:I", check=False).stdout.splitlines()
        return next((line for line in reversed(lines) if ", next=" in line), "")

    def boot(self):
        self.wait_until_booted()
        # The app has to work without them. Some versions of Android come without.
        services = "com.google.android.gms"
        if self.has_app(services):
            self.run(f"pm disable-user --user 0 {services}")
        # Other apps don't, and their complaints would cover ours
        self.run("settings put global hide_error_dialogs 1")
        self.adb("install", "/apk/app-debug.apk")
        self.run(f"appops set {self.APP} ACTIVATE_VPN allow")
        # Older versions don't have it
        self.run(f"pm grant {self.APP} android.permission.POST_NOTIFICATIONS", check=False)

    def join(self, hub):
        self.app("join", invite=hub.invite(self.name))
        wait_until(lambda: hub.member(self), 20, "the phone joins")
        # By name from now on, which it has to find also when the mesh doesn't work
        saved = "files/hub.json"
        wait_until(lambda: "10.77" in self.private(f"cat {saved}"), 10, "the phone saved it")
        self.private(f"sed -i s/10.77.0.2:/hub.test:/ {saved}")
        assert "//hub.test:8080" in self.private(f"cat {saved}")
        self.joined(hub)

    def refresh(self):
        self.app("on")

    def start(self):
        self.app("on")
        wait_until(self.has_tunnel, 15, "the tunnel is open")

    def stop(self):
        self.app("off")
        wait_until(lambda: not self.has_tunnel(), 15, "the tunnel is closed")

    def break_libtelio(self):
        self.app("break")

    def looks_up(self, name):
        """Like an app. Ping says the address before it gets an answer."""
        said = self.run(f"ping -c 1 -W 1 {name}", check=False).stdout
        return said.split("(")[1].split(")")[0] if said.startswith("PING") else None

    def has_tunnel(self):
        return self.ip in self.run("ip -4 addr show", check=False).stdout

    def tunnel(self):
        """A higher number for each new tunnel, or None. The first one stays until the end."""
        lines = self.run("ip -o -4 addr show", check=False).stdout.splitlines()
        return max((int(line.split(":")[0]) for line in lines if f" {self.ip}/" in line),
                   default=None)

    def has_app(self, package):
        return f"package:{package}\n" in self.run("pm list packages").stdout.replace("\r", "")

    def app_pings(self, package, ip):
        """As if this app did it, since Android decides by the uid who uses the tunnel"""
        listed = self.run(f"pm list packages -U {package}").stdout.split("\n")
        uid = next(line.split("uid:")[1] for line in listed if line.startswith(f"package:{package} "))
        return self.run(f"su {uid.strip()} ping -c 1 -W 2 {ip}", check=False).returncode == 0

    def link(self, peer):
        """Its own view, like Node.link"""
        self.asked += 1
        self.app("status", id=self.asked)
        read = lambda: self.run(f"run-as {self.APP} cat files/status", check=False).stdout.split("\n")
        wait_until(lambda: read()[0].strip() == str(self.asked), 10, "the app tells its status")
        links = dict(line.split() for line in read()[1:] if line.strip())
        return links[peer.name].lower() if peer.name in links else None

    def ask(self, ip, port, text):
        answer = self.run(f"echo {text} | nc -w 4 {ip} {port}", check=False)
        return answer.stdout.strip() if answer.returncode == 0 else None

    def paste(self):
        """What is on the clipboard"""
        self.asked += 1
        self.run(f"am start -n {self.APP}/lt.meshy.app.DebugPasteActivity --es id {self.asked}")
        read = lambda: self.run(f"run-as {self.APP} cat files/pasted", check=False).stdout
        wait_until(lambda: read().split("\n")[0].strip() == str(self.asked), 10, "the app pastes")
        return read().split("\n", 1)[1]

    def open_screen(self):
        self.run(f"am start -n {self.APP}/lt.meshy.app.MainActivity")
        wait_until(lambda: self.view("word") is not None, 20, "the screen is there")

    def view(self, name):
        """Something on the screen by its id, or None"""
        dumped = self.run("uiautomator dump /data/local/tmp/ui.xml >/dev/null 2>&1"
                          " && cat /data/local/tmp/ui.xml", check=False)
        if dumped.returncode or not dumped.stdout.startswith("<"):
            return None
        for node in ElementTree.fromstring(dumped.stdout).iter("node"):
            if node.get("resource-id") == f"{self.APP}:id/{name}":
                return node
        return None

    def shows(self, name, text):
        wait_until(lambda: self.says(name, text), 40, f"the screen says {text}")

    def says(self, name, text):
        view = self.view(name)
        return view is not None and text in view.get("text")

    def tap(self, name):
        bounds = self.view(name).get("bounds")
        left, top, right, bottom = map(int, bounds.strip("[]").replace("][", ",").split(","))
        self.run(f"input tap {(left + right) // 2} {(top + bottom) // 2}")

    def log(self):
        return self.adb("logcat", "-d", "-s", "meshy:*", "AndroidRuntime:E", check=False).stdout

"""Reports of problems, and the service that collects them. See doc/reports.md"""

import json
import time

import pytest

from mesh import wait_until

COLLECTED = "/var/lib/meshy/collected"
WAITING = "/var/lib/meshy/logs/reports"
LIMITS = "/var/lib/meshy/logs/limits.json"


@pytest.fixture(scope="module")
def collector(mesh, hub):
    """The node that collects the reports. What earlier tests have caused goes there first."""
    node = mesh[2]
    wait_until(lambda: hub.service(node, "logs"), 20, "the node offers the service")
    hub.choose(node, service="logs")
    wait_until(lambda: hub.usage(node, "logs") == "running", 20, "the service runs")
    for other in mesh:
        other.refresh()
        wait_until(lambda: not waiting(other), 40, f"{other} has sent what was waiting")
    yield node
    hub.choose(node, enabled=False, service="logs")
    wait_until(lambda: not node.status()["services"], 20, "the service has stopped")


def files(node, folder):
    return node.run(f"ls {folder} 2>/dev/null", check=False).stdout.split()


def waiting(node):
    return files(node, WAITING)


def collected(collector, sender, kind):
    """All reports of a node for this reason: what they say about it, and the logs"""
    found = []
    for name in files(collector, COLLECTED):
        if name.endswith(f"_{sender.name}.log.gz"):
            text = collector.run(f"zcat {COLLECTED}/{name}").stdout
            header, _, log = text.partition("\n\n")
            header = json.loads(header)
            if header["reason"]["kind"] == kind:
                found.append((header, log))
    return found


def test_a_problem_can_be_reported_without_a_collector(mesh):
    """Runs before there is one, but the phone's tests had one, which the node may still know"""
    mesh[1].refresh()
    known = lambda: [p for p in mesh[1].status()["providers"] if p["name"] == "logs"]
    wait_until(lambda: not known(), 20, "the node knows no collector")
    said = mesh[1].run("meshy report it is slow").stdout
    assert "saved" in said and "no device collects logs" in said
    assert waiting(mesh[1])


def test_reports_arrive_at_the_collector(collector, mesh, hub):
    [(header, log)] = collected(collector, mesh[1], "asked")
    assert header["reason"]["text"] == "it is slow"
    assert header["status"]["name"] == mesh[1].name
    assert "eth0" in header["system"]["network_cards"]
    assert "DEBUG telio" in log and "DEBUG meshy" in log
    # Neither as text nor as a list of bytes
    assert mesh[1].run("cat /var/lib/meshy/key").stdout.strip() not in log
    assert "SecretKey([" not in log

    said = mesh[1].run("meshy report").stdout
    assert said.strip() == f"the report was sent to {collector.name}"
    assert len(collected(collector, mesh[1], "asked")) == 2
    assert not waiting(mesh[1])
    # Also from the collector itself
    assert "was sent to" in collector.run("meshy report").stdout
    collector.refresh()
    wait_until(lambda: "report" in hub.service(collector, "logs")["status"], 10, "the page says it")


def test_the_hub_chooses_how_detailed_the_logs_are(collector, mesh, hub):
    node = mesh[1]
    hub.set_for(node, log_level="info")
    node.refresh()
    wait_until(lambda: hub.applied(node)["state"] == "applied", 20, "the node uses it")
    before = len(collected(collector, node, "asked"))
    # Asks others and the hub, which writes many lines at debug level
    node.refresh()
    time.sleep(3)
    node.run("meshy report")
    reports = collected(collector, node, "asked")
    assert len(reports) == before + 1
    _, _, log = reports[-1][1].rpartition("changing the level of the log")
    assert "to=Info" in log
    assert "DEBUG" not in log
    hub.set_for(node)
    node.refresh()
    wait_until(lambda: hub.applied(node)["state"] == "applied", 20, "the node uses it")


def test_a_crash_is_reported(collector, mesh):
    node = mesh[1]
    # Earlier tests may have caused enough for a day
    node.run(f"rm -f {LIMITS}")
    node.stop("KILL")
    node.start()
    arrived = lambda: collected(collector, node, "crash")
    wait_until(arrived, 40, "the report arrives")
    [(header, log)] = arrived()
    assert "killed" in header["reason"]["how"]
    assert log.count("starting state=") >= 2, "it has the run before and this one"

    node.stop("KILL")
    node.start()
    wait_until(lambda: node.status(), 10, "it runs again")
    assert "not reporting it" in node.log()
    assert len(arrived()) == 1


def test_a_device_that_is_turned_off_causes_no_report(collector, mesh):
    others = [n for n in mesh if n is not mesh[3]]
    # Not from the phone, whose path to a node that an earlier test killed may have flapped
    ends = tuple(f"_{n.name}.log.gz" for n in others)
    reports = lambda: [f for f in files(collector, COLLECTED) if f.endswith(ends)]
    before = reports()
    limits = [n.run(f"cat {LIMITS}", check=False).stdout for n in others]
    mesh[3].stop()
    time.sleep(20)
    mesh[3].start()
    wait_until(lambda: mesh[3].link(mesh[0]) == "direct", 60, "it's back")
    assert reports() == before
    assert limits == [n.run(f"cat {LIMITS}", check=False).stdout for n in others]


def test_a_flapping_path_is_reported_by_both_ends(collector, mesh):
    a, b = mesh[1], mesh[3]
    for node in (a, b):
        node.run(f"rm -f {LIMITS}")
    address = b.run("ip -4 -o addr show eth0 | awk '{print $4}' | cut -d/ -f1").stdout.strip()
    rules = [f"OUTPUT -d {address}", f"INPUT -s {address}"]
    block = lambda how: a.run("; ".join(f"iptables -{how} {r} -p udp -j DROP" for r in rules))
    links = lambda link: a.link(b) == link == b.link(a)
    wait_until(lambda: links("direct"), 60, "they begin with a direct path")
    took = []
    for _ in range(3):
        block("A")
        try:
            took.append(wait_until(lambda: links("relay"), 60, "the relay is used"))
        finally:
            block("D")
        took.append(wait_until(lambda: links("direct"), 60, "a direct path is found"))
    print("each switch took", [round(t, 1) for t in took])
    for node, peer in ((a, b), (b, a)):
        reported = lambda: [h["reason"]["peer"] for h, _ in collected(collector, node, "path")]
        wait_until(lambda: peer.name in reported(), 40, f"{node} reports it, {took}")


def test_the_end_of_a_task_in_libtelio_is_reported(collector, mesh):
    """Otherwise the restart would hide it. The last one, as paths may flap after a restart."""
    node = mesh[0]
    node.run(f"rm -f {LIMITS}")
    errors = lambda: [h["reason"]["message"] for h, _ in collected(collector, node, "error")]
    ended = lambda: [e for e in errors() if e.startswith("Task DerpRelay ended with an error")]
    before = len(ended())  # from when an earlier test did the same
    node.break_libtelio()
    # The restart removes the tunnel while the report is being sent. If that attempt fails, it
    # takes 10 s, and the next one comes 60 s later.
    wait_until(lambda: len(ended()) > before, 100, "the report arrives")
    wait_until(lambda: node.link(mesh[1]) == "direct" == mesh[1].link(node), 60, "it's back")

"""Nodes that can't be reached from outside until they have asked the hub where they are."""

import time
from itertools import permutations

import pytest

from mesh import HERE, Hub, Node, one_by_one, run, save_logs, wait_until

ROUTERS = {"kernel": "10.88.0.11", "neptun1": "10.88.0.12", "neptun2": "10.88.0.13"}


class NatHub(Hub):
    CONFIG = Hub.CONFIG.replace("10.77.0.2", "10.88.0.2") + "stun_ports = [3479, 3480]\n"
    SETTINGS = Hub.SETTINGS | {"providers": ["stun"]}


def compose(*arguments):
    return run("docker", "compose", "-f", HERE / "compose-nat.yaml", *arguments, timeout=900)


@pytest.fixture(scope="module")
def nat(containers, request):
    compose("up", "--detach")
    hub, nodes = NatHub("hub"), [Node(name) for name in ROUTERS]
    for container in [hub, *nodes]:
        container.container = f"meshy-nat-{container.name}-1"
    hub.start()
    hub.set()
    for number, node in enumerate(nodes, 1):
        node.run(f"ip route replace default via 10.88.{number}.254")
        node.start()
        node.join(hub)
    for node in one_by_one(nodes):
        node.refresh()
    yield hub, nodes
    save_logs()
    if not request.config.getoption("--keep"):
        compose("down")


def log(hub, nodes):
    """For a failed test"""
    return "\n".join(f"== {c}\n" + "\n".join(c.log().splitlines()[-60:]) for c in [hub, *nodes])


def direct(nodes):
    return all(a.link(b) == "direct" for a, b in permutations(nodes, 2))


def test_nodes_behind_nat_connect_directly(nat):
    hub, nodes = nat
    try:
        wait_until(lambda: direct(nodes), 60, "all are direct")
    except AssertionError as e:
        raise AssertionError(f"{e}\n{[n.status() for n in nodes]}\n{log(hub, nodes)}")
    for a, b in permutations(nodes, 2):
        assert a.pings(b)
        # And not through some way around the router
        endpoints = {p["name"]: p["endpoint"] for p in a.status()["peers"]}
        assert endpoints[b.name].split(":")[0] == ROUTERS[b.name]


def test_the_nodes_own_connections_stay_outside(nat):
    """The route leads to the hub and to the addresses the nodes have from outside. Only here is it
    used on Linux, as a node in that network has a route of its own."""
    hub, nodes = nat
    kernel, neptun1, neptun2 = nodes
    hub.route("10.88.0.0/24", kernel, neptun1)
    for node in (kernel, neptun1):
        node.refresh()
    has_it = lambda: "meshy0" in neptun1.run("ip route get 10.88.0.2").stdout
    wait_until(has_it, 20, "the route is there")
    wait_until(lambda: neptun1.pings_ip("10.88.0.2", 1), 20, "it works")
    # Longer than it takes to notice a dead path
    for _ in range(20):
        time.sleep(1)
        assert neptun1.link(kernel) == neptun1.link(neptun2) == "direct"
    # Its gateway goes, but the news about that still arrive
    kernel.stop()
    try:
        assert not neptun1.pings_ip("10.88.0.2", 1)
        hub.remove_routes()
        neptun1.refresh()
        wait_until(lambda: not has_it(), 10, "the route is gone")
        assert hub.applied(neptun1) == {"state": "applied"}
    finally:
        hub.remove_routes()
        kernel.start()
    wait_until(lambda: direct(nodes), 60, "all are direct again")


def test_only_a_busy_pair_goes_direct(nat):
    """With the settings that phones need, see doc/battery.md"""
    hub, nodes = nat
    kernel, neptun1, neptun2 = nodes
    hub.direct("busy", *nodes)
    hub.set(**hub.BATTERY)
    for node in one_by_one(nodes):
        node.refresh()
    wait_until(lambda: kernel.link(neptun1) == "idle", 30, "nobody talks")
    # Light use is enough, less than typing over ssh
    kernel.run(f"ping {neptun1.ip} > /dev/null & sleep 0.1")
    both = lambda: kernel.link(neptun1) == "direct" == neptun1.link(kernel)
    wait_until(both, 60, "the busy pair goes direct")
    assert kernel.link(neptun2) == "idle"
    kernel.run("pkill ping")


def test_a_chosen_pair_is_direct_without_traffic(nat):
    """After the test above, so with the same settings"""
    hub, nodes = nat
    kernel, neptun1, neptun2 = nodes
    hub.direct("always", kernel, neptun2)
    for node in one_by_one((kernel, neptun2)):
        node.refresh()
    both = lambda: kernel.link(neptun2) == "direct" == neptun2.link(kernel)
    wait_until(both, 60, "the chosen pair goes direct")
    assert neptun1.link(neptun2) == "idle"

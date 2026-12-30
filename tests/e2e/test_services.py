"""With the echo service, see crates/meshy-services/src/echo.rs"""

import json
import time

import pytest

from mesh import wait_until


@pytest.fixture
def server(mesh, hub):
    """A node where the echo service runs"""
    node = mesh[0]
    wait_until(lambda: hub.service(node), 20, "the node offers the service")
    hub.choose(node)
    wait_until(lambda: hub.usage(node) == "running", 20, "the service runs")
    yield node
    for other in mesh:
        if (hub.service(other) or {}).get("enabled"):
            hub.choose(other, enabled=False)
            running = lambda: [s["name"] for s in other.status()["services"]]
            wait_until(lambda: "echo" not in running(), 20, "it has stopped")


def contact(node, server):
    """Where this node finds the service of the other one"""
    node.refresh()
    wait_until(lambda: server.name in node.echo_contacts(), 10, f"{node} knows where it is")
    return node.echo_contacts()[server.name]


def answers(node, server, port, prefix="echo"):
    return node.ask(server.ip, port, "hi") == f"{prefix} {node.name}: hi"


def test_the_others_find_and_use_a_service(server, mesh, hub):
    for node in mesh[1:]:
        assert answers(node, server, contact(node, server))
    port = contact(mesh[1], server)
    contact(server, server)
    assert answers(server, server, port), "it works on the same device"
    found = json.loads(mesh[1].ask(server.ip, port, "find"))
    assert found == [{"name": server.name, "contact": {"port": port}}]
    [service] = server.status()["services"]
    assert (service["state"], service["status"]) == ("running", "5 answered")
    server.refresh()
    wait_until(lambda: hub.service(server)["status"] == "5 answered", 10, "the page shows it")

    hub.choose(server, enabled=False)
    wait_until(lambda: not server.status()["services"], 20, "it's off")
    assert mesh[1].ask(server.ip, port, "hi") is None
    mesh[1].refresh()
    wait_until(lambda: not mesh[1].echo_contacts(), 10, "it's off the list")


def test_new_values_arrive_without_a_restart(server, mesh, hub):
    port = contact(mesh[2], server)
    hub.choose(server, prefix="new")
    wait_until(lambda: answers(mesh[2], server, port, "new"), 20, "it uses the new values")

    hub.choose(server, prefix="far too long")
    wait_until(lambda: hub.usage(server) == "refused", 20, "the page says that it doesn't work")
    assert "longer than" in hub.service(server)["usage"]["problem"]
    assert answers(mesh[2], server, port, "new"), "the values from before stay in use"

    hub.choose(server, prefix="new", rules={"restart_every_hours": 24})
    wait_until(lambda: hub.usage(server) == "running", 20, "all is well again")
    assert answers(mesh[2], server, port, "new")
    assert hub.service(server)["restarts"] == 0


def test_a_crashed_service_comes_back(server, mesh, hub):
    port = contact(mesh[3], server)
    # Its own rule says 1 s
    hub.choose(server, rules={"wait_secs": 5})
    wait_until(lambda: hub.applied(server) == {"state": "applied"}, 10, "the rule arrived")
    time.sleep(1)
    mesh[3].ask(server.ip, port, "crash")
    # Without being asked for it
    wait_until(lambda: hub.usage(server) == "failed", 4, "the page says so")
    assert "asked it to crash" in hub.service(server)["usage"]["problem"]
    took = wait_until(lambda: answers(mesh[3], server, port), 20, "it's back on the same port")
    assert took > 2
    wait_until(lambda: hub.usage(server) == "running", 10, "the page shows that, too")
    assert hub.service(server)["restarts"] == 1
    assert "service{name=echo}" in server.log()


def test_it_runs_on_one_device_at_a_time(server, mesh, hub):
    before, after = server, mesh[3]
    hub.choose(after)
    before.refresh()
    wait_until(lambda: hub.usage(after) == "running", 20, "it runs on the new one")
    wait_until(lambda: not before.status()["services"], 20, "and not on the old one")
    port = contact(mesh[1], after)
    assert list(mesh[1].echo_contacts()) == [after.name]
    assert answers(mesh[1], after, port)


def test_services_start_without_the_hub(server, mesh, hub):
    port = contact(mesh[1], server)
    hub.stop()
    try:
        server.stop()
        server.start()
        # Others can't connect to it before the hub is back, which tells them the new endpoint
        wait_until(lambda: answers(server, server, port), 10, "it's back on the same port")
    finally:
        hub.start()
    server.refresh()
    wait_until(lambda: hub.usage(server) == "running", 20, "the hub knows")
    wait_until(lambda: answers(mesh[1], server, port), 60, "the others reach it again")


def test_a_service_survives_a_new_tunnel(server, mesh, hub):
    port = contact(mesh[1], server)
    hub.set_for(server, extra={"direct": None})
    server.refresh()
    wait_until(lambda: hub.applied(server) == {"state": "applied"}, 20, "it has a new tunnel")
    wait_until(lambda: answers(mesh[1], server, port), 40, "the service still answers")
    hub.set_for(server)
    server.refresh()
    wait_until(lambda: hub.applied(server) == {"state": "applied"}, 20, "and another one")
    wait_until(lambda: answers(mesh[1], server, port), 40, "it still answers")
    assert hub.service(server)["restarts"] == 0


def test_the_home_network_gets_no_answer(server, mesh, hub):
    """Linux takes packets for its mesh address on any interface"""
    port = contact(mesh[1], server)
    lan = server.run("ip -4 -o addr show eth0 | awk '{print $4}' | cut -d/ -f1").stdout.strip()
    assert hub.ask(lan, port, "hi") is None, "it only listens on the mesh address"
    hub.run(f"ip route add {server.ip} via {lan}")
    try:
        assert not hub.ask(server.ip, port, "hi")
        assert "not from a member" in server.log()
    finally:
        hub.run(f"ip route del {server.ip}")

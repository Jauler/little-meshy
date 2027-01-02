"""Devices are found by their names. See doc/dns.md"""

import pytest

from mesh import one_by_one, wait_until

HUB_DNS, OTHER_DNS = "10.77.0.2", "10.77.0.3"
# What they say about every name
ELSEWHERE, CHANGED = "192.0.2.2", "192.0.2.3"


def forget(node):
    """systemd-resolved remembers for as long as an answer says"""
    node.run("resolvectl flush-caches")


def assert_all_found(nodes, domain="meshy"):
    for node in nodes:
        for other in nodes:
            assert node.looks_up(f"{other.name}.{domain}") == other.ip, f"{node} finds {other}"


def test_all_nodes_find_each_other_by_name(mesh):
    assert_all_found(mesh)
    for node in mesh:
        other = mesh[0]
        assert node.looks_up(f"photos.{other.name}.meshy") == other.ip
        assert node.looks_up(f"a.photos.{other.name}.meshy") is None
        assert node.looks_up("nobody.meshy") is None
        assert f"such as {node.name}.meshy" in node.run("meshy status").stdout
        assert node.status()["problems"] == []
    assert mesh[0].run(f"ping -c 1 -W 2 {mesh[1].name}.meshy").returncode == 0


def test_other_names_go_where_they_went_before(mesh, hub):
    for node in mesh:
        name = f"{node.name}.example.com"
        assert node.looks_up(name) == ELSEWHERE
        assert hub.asked_for(name) > 0
        assert name not in node.log(), "meshyd heard of it"
        # Not even a name without a dot is taken for one of ours
        assert node.looks_up(mesh[0].name) != mesh[0].ip
    assert hub.asked_for("meshy") == 0, "our names stay in the mesh"


def test_names_follow_the_list_of_devices(mesh, hub):
    gone = mesh[3]
    old = gone.ip
    gone.run("meshy leave")
    mesh[0].refresh()
    forget(mesh[0])
    assert mesh[0].looks_up(f"{gone.name}.meshy") is None
    # It still looks up everything else, and nothing is left of our setting
    assert gone.looks_up("left.example.com") == ELSEWHERE
    assert gone.looks_up(f"{mesh[0].name}.meshy") in (None, ELSEWHERE)

    gone.join(hub)
    for node in one_by_one(mesh):
        node.refresh()
        forget(node)
    assert gone.ip != old
    assert_all_found(mesh)


def test_names_can_be_turned_off(mesh, hub):
    node = mesh[1]
    tunnel = node.tunnel()
    hub.set_for(node, names=False)
    node.refresh()
    forget(node)
    assert node.looks_up(f"{mesh[0].name}.meshy") in (None, ELSEWHERE)
    assert node.looks_up("off.example.com") == ELSEWHERE
    assert mesh[0].looks_up(f"{node.name}.meshy") == node.ip, "others still find it"
    assert node.status()["top_level_domain"] is None
    hub.set_for(node)
    node.refresh()
    forget(node)
    assert node.looks_up(f"{mesh[0].name}.meshy") == mesh[0].ip
    assert node.tunnel() == tunnel, "that needs no new one"


def test_another_top_level_domain(mesh, hub):
    hub.set(top_level_domain="home")
    try:
        for node in one_by_one(mesh):
            node.refresh()
        wait_until(lambda: all(hub.applied(n) == {"state": "applied"} for n in mesh), 20, "all use it")
        for node in mesh:
            forget(node)
        assert_all_found(mesh, "home")
        assert all(n.looks_up(f"{mesh[0].name}.meshy") in (None, ELSEWHERE) for n in mesh)
    finally:
        hub.set()
        for node in one_by_one(mesh):
            node.refresh()
    for node in mesh:
        forget(node)
    assert_all_found(mesh)
    wait_until(lambda: all(a.pings(b, 1) for a in mesh for b in mesh), 60, "all are connected again")


def test_without_systemd_resolved_the_mesh_still_works(mesh):
    for node in (mesh[0], mesh[2]):
        node.kill("systemd-resolve")
        # It isn't checked all the time, but a new tunnel does it at once
        node.run("ip link del meshy0")
        problem = lambda: any("by name" in p for p in (node.status() or {}).get("problems", []))
        wait_until(problem, 20, "the status tells it")
        wait_until(lambda: node.pings(mesh[3], 1), 20, "the mesh works")
        node.start_resolved()
        wait_until(lambda: node.status()["problems"] == [], 40, "it's noticed again")
        assert node.looks_up(f"{mesh[3].name}.meshy") == mesh[3].ip


def test_a_setting_that_got_lost_returns(mesh):
    node = mesh[0]
    node.run("resolvectl revert meshy0")
    forget(node)
    found = lambda: node.looks_up(f"{mesh[1].name}.meshy") == mesh[1].ip
    wait_until(found, 45, "the name is found again")


def test_other_names_work_after_a_crash(mesh):
    """Kernel WireGuard stays, and with it what systemd-resolved was told"""
    for node in (mesh[0], mesh[2]):
        node.stop("KILL")
        assert node.looks_up(f"crash-{node.name}.example.com") == ELSEWHERE
        node.start()
        wait_until(lambda: node.status() and node.pings(mesh[3], 1), 30, f"{node} is back")
        forget(node)
        assert node.looks_up(f"{mesh[3].name}.meshy") == mesh[3].ip

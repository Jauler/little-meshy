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


def test_the_status_tells_when_nobody_asks_systemd_resolved(mesh):
    node = mesh[1]
    node.run("echo nameserver 10.77.0.2 > /etc/resolv.conf")
    problem = lambda: any("doesn't ask" in p for p in node.status()["problems"])
    wait_until(problem, 45, "the status tells it")
    assert node.looks_up(f"{mesh[3].name}.meshy") == ELSEWHERE
    node.run("echo nameserver 127.0.0.53 > /etc/resolv.conf")
    wait_until(lambda: node.status()["problems"] == [], 45, "it's noticed")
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


def refreshed(phone, hub):
    phone.refresh()
    wait_until(lambda: hub.applied(phone) == {"state": "applied"}, 30, "the phone has the settings")


@pytest.fixture
def own_settings(phone, hub):
    """Takes back what a test sets for the phone"""
    yield lambda **values: (hub.set_for(phone, **values), refreshed(phone, hub))
    hub.set_for(phone)
    refreshed(phone, hub)
    wait_until(lambda: phone.looks_up("own.example.com") == ELSEWHERE, 20, "names work as before")


def test_apps_on_the_phone_find_all_by_name(phone, mesh, hub):
    for node in mesh:
        assert phone.looks_up(f"{node.name}.meshy") == node.ip
        forget(node)
        assert node.looks_up(f"{phone.name}.meshy") == phone.ip
    assert phone.looks_up(f"photos.{mesh[0].name}.meshy") == mesh[0].ip
    assert phone.looks_up(f"a.photos.{mesh[0].name}.meshy") is None
    assert phone.looks_up("nobody.meshy") is None
    assert phone.looks_up("phone.example.com") == ELSEWHERE
    assert hub.asked_for("phone.example.com") > 0


def test_long_answers_reach_apps(phone, hub):
    """The longest that fits, 1486 bytes. The tunnel's MTU is only 1420. See doc/dns.md"""
    assert phone.looks_up("91.many.test") is not None
    assert "91.many.test 1 over TCP" in hub.run("cat /tmp/dns-10.77.0.2").stdout


def test_the_phone_finds_names_after_a_network_change(phone, mesh):
    def finds_all(when):
        found = lambda: phone.looks_up(f"{when}.example.com") == ELSEWHERE
        print(when, "other names after", wait_until(found, 30, f"other names work {when}"))
        assert phone.looks_up(f"{mesh[1].name}.meshy") == mesh[1].ip

    phone.run("svc wifi disable")
    finds_all("without-wifi")
    phone.run("svc wifi enable")
    finds_all("with-wifi")
    phone.run("svc wifi disable; svc data disable")
    wait_until(lambda: phone.looks_up("offline.example.com") is None, 30, "it's offline")
    assert phone.looks_up(f"{mesh[1].name}.meshy") == mesh[1].ip
    phone.run("svc wifi enable; svc data enable")
    finds_all("online-again")


def test_names_can_be_turned_off_for_the_phone(phone, mesh, own_settings):
    own_settings(names=False)
    wait_until(lambda: phone.looks_up("phone-off.example.com") == ELSEWHERE, 20, "others work")
    assert phone.looks_up(f"{mesh[0].name}.meshy") in (None, ELSEWHERE)
    assert phone.pings(mesh[0])


def test_the_phone_asks_the_servers_from_the_hub(phone, hub, own_settings):
    own_settings(dns_servers=["10.77.0.3"])
    assert phone.looks_up("changed.example.com") == CHANGED
    assert hub.asked_for("changed.example.com") == 0


def test_lookups_work_when_their_server_is_behind_a_node(phone, mesh, hub, own_settings):
    """They go through the tunnel then, and must not come back to our own server"""
    hub.route("10.77.0.3/32", mesh[0], phone)
    try:
        own_settings(dns_servers=["10.77.0.3"])
        for node in one_by_one(mesh[:1]):
            node.refresh()
        found = lambda: phone.looks_up("behind.example.com") == CHANGED
        wait_until(found, 20, "the server behind the node answers")
        assert hub.asked_for("behind.example.com", "10.77.0.3") < 10
    finally:
        hub.remove_routes()
        mesh[0].refresh()


def test_the_phone_finds_the_hub_when_lookups_fail(phone, mesh, own_settings):
    own_settings(dns_servers=["10.77.0.99"])
    assert phone.looks_up("nowhere.example.com") is None
    phone.stop()
    phone.start()
    for node in mesh:
        wait_until(lambda: node.pings(phone, 1), 30, f"{node} reaches the phone")
    assert phone.looks_up("nowhere.example.com") is None
    # Ends by asking the hub for the usual settings

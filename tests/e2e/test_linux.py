import time
from itertools import permutations

from mesh import one_by_one, wait_until

ROUTES = "ip route show table 1000"
BLOCK = "iptables -{} OUTPUT -o eth0 -p udp -j DROP"
CUT = "iptables -{0} OUTPUT -p tcp --sport {1} -j DROP; iptables -{0} INPUT -p tcp --dport {1} -j DROP"


def all_linked(nodes, link):
    return all(a.link(b) == link for a, b in permutations(nodes, 2))


def assert_all_ping(nodes):
    failed = [(a, b) for a, b in permutations(nodes, 2) if not a.pings(b)]
    assert not failed


def test_all_nodes_reach_each_other_directly(mesh, hub):
    wait_until(lambda: all_linked(mesh, "direct"), 30, "all nodes are connected directly")
    assert_all_ping(mesh)
    for node in mesh:
        status = node.status()
        assert status["relay_connected"]
        assert status["problems"] == []
        wanted = "kernel WireGuard" if node.name.startswith("kernel") else "neptun"
        assert status["tunnel"] == wanted
        version = node.run("meshy --version").stdout.split()[-1]
        assert hub.member(node)["version"] == version


def assert_traffic_is_reported(hub, pair, path):
    """Sends 1 MB each way, and expects both ends to tell the hub"""
    before = [hub.traffic(a, b) for a, b in permutations(pair)]
    pair[0].run(f"ping -q -s 1000 -c 1000 -i 0.002 {pair[1].ip}")
    after = [hub.traffic(a, b) for a, b in permutations(pair)]
    for old, new in zip(before, after):
        added = {k: new[k] - old[k] for k in new}
        for (used, way), size in added.items():
            # WireGuard adds about 7 %, keepalives a little
            low, high = (1_000_000, 1_200_000) if used == path else (0, 50_000)
            assert low <= size <= high, f"{used} {way}: {added}"


def test_nodes_report_their_traffic(mesh, hub):
    # A neptun and a kernel node
    assert_traffic_is_reported(hub, (mesh[1], mesh[2]), "direct")


def test_a_deleted_route_returns_within_a_second(mesh):
    for node in (mesh[0], mesh[2]):
        node.run("ip route del 100.64.0.0/10 table 1000")
        wait_until(lambda: "100.64.0.0/10" in node.run(ROUTES).stdout, 1, "the route is back")
        assert node.pings(mesh[1])


def test_a_deleted_interface_returns(mesh):
    for node in (mesh[0], mesh[2]):
        node.run("ip link del meshy0")
        wait_until(lambda: node.pings(mesh[3], 1), 20, f"{node} is connected again")


def test_a_node_leaves_and_joins_again(mesh, hub):
    pid = mesh[0].run("pgrep -x meshyd").stdout
    mesh[3].run("meshy leave")
    assert hub.member(mesh[3]) is None
    assert "isn't in a network" in mesh[3].run("meshy status", check=False).stderr
    assert "meshy0" not in mesh[3].run("ip link").stdout
    mesh[0].refresh()
    wait_until(lambda: mesh[0].link(mesh[3]) is None, 5, "the others notice")
    assert mesh[0].pings(mesh[1])

    old = mesh[3].ip
    mesh[3].join(hub)
    assert mesh[3].ip != old
    for node in one_by_one(mesh):
        node.refresh()
    wait_until(lambda: mesh[0].pings(mesh[3], 1), 30, "the node is back")
    assert mesh[0].run("pgrep -x meshyd").stdout == pid


def test_a_removed_node_is_told(mesh, hub):
    hub.remove(mesh[2])
    mesh[2].refresh()
    told = lambda: any("isn't a member" in p for p in mesh[2].status()["problems"])
    wait_until(told, 5, "the node knows that it was removed")
    mesh[2].run("meshy leave")
    mesh[2].join(hub)
    for node in one_by_one(mesh):
        node.refresh()
    wait_until(lambda: all_linked(mesh, "direct"), 60, "the node is back")


def test_settings_from_the_hub_are_used(mesh, hub):
    """With new features, meshyd has to start a new tunnel"""
    for node, others in ((mesh[0], mesh[1:]), (mesh[3], mesh[:3])):
        hub.set_for(node, extra={"direct": None})
        node.refresh()
        wait_until(lambda: hub.applied(node) == {"state": "applied"}, 20, "the hub knows")
        relayed = lambda: all(node.link(o) == "relay" == o.link(node) for o in others)
        wait_until(relayed, 40, f"{node} only uses the relay")
        assert node.pings(others[0])
        hub.set_for(node)
        assert hub.applied(node) == {"state": "waiting"}
        node.refresh()
        direct = lambda: all(node.link(o) == "direct" == o.link(node) for o in others)
        wait_until(direct, 60, f"{node} connects directly again")


def test_settings_that_do_not_work_change_nothing(mesh, hub):
    hub.set_for(mesh[1], extra={"wireguard": "fast"})
    mesh[1].refresh()
    wait_until(lambda: hub.applied(mesh[1])["state"] == "refused", 20, "the hub knows")
    assert "wireguard" in mesh[1].log().lower()
    wait_until(lambda: mesh[1].pings(mesh[0], 1), 30, "the node still works")
    hub.set_for(mesh[1])
    mesh[1].refresh()
    wait_until(lambda: hub.applied(mesh[1])["state"] == "applied", 20, "the hub knows")
    assert mesh[1].status()["problems"] == []
    # Or it connects to nodes that the next test has already restarted
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")


def test_direct_paths_only_while_busy(mesh, hub):
    """What phones need, see doc/battery.md"""
    # In this order, as nodes also ask the hub by themselves. With the settings alone, one would
    # start a new tunnel, go direct to all others, and count as connected for 3 more minutes.
    hub.direct("busy", *mesh)
    hub.set(**hub.BATTERY)
    try:
        for node in one_by_one(mesh):
            node.refresh()
        wait_until(lambda: all_linked(mesh, "idle"), 60, "nobody talks")
        # Kernel and neptun report a keepalive of 0 differently, and one neptun end is enough
        for a, b in ((mesh[1], mesh[2]), (mesh[0], mesh[1])):
            a.run(f"ping -i 0.1 -s 1000 {b.ip} > /dev/null & sleep 0.1")
            wait_until(lambda: a.link(b) == "direct" == b.link(a), 60, "a busy pair goes direct")
            assert a.link(mesh[3]) == "idle"
            a.run("pkill ping")
            wait_until(lambda: a.link(b) == "relay" == b.link(a), 60, "and back when it's quiet")
            assert_all_ping((a, b))
    finally:
        hub.set()
        hub.direct("always", *mesh)
        for node in one_by_one(mesh):
            node.refresh()
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")


def test_both_ends_of_a_quiet_path_return_to_the_relay(mesh, hub):
    """Although one end would stay direct for much longer. A phone does that when it sleeps."""
    # One of each adapter, so every combination is there
    hasty, patient = (mesh[0], mesh[2]), (mesh[1], mesh[3])
    pairs = [(a, b) for a in hasty for b in patient]
    moves = lambda node: int(
        node.run("grep -c 'Moving peer .* to the relay' /tmp/log", check=False).stdout)
    # In this order for the same reason as in test_direct_paths_only_while_busy
    hub.direct("busy", *mesh)
    # Each check of a direct path, every 5 s, is a chance to pull the other end back. Three of them
    # can fall into the 10 s over which speed is averaged, up to 1.8 KB.
    hub.set(keepalive_relayed_secs=0, idle_timeout_secs=120,
            upgrade_bytes_per_sec=300, idle_bytes_per_sec=300)
    for node in hasty:
        hub.set_for(node, idle_timeout_secs=15)
    try:
        for node in one_by_one(mesh):
            node.refresh()
        wait_until(lambda: all_linked(mesh, "idle"), 60, "nobody talks")
        for a, b in pairs:
            a.run(f"ping -i 0.1 -s 1000 {b.ip} > /dev/null & sleep 0.1")
        wait_until(lambda: all(all_linked(p, "direct") for p in pairs), 60, "busy pairs go direct")
        before = {node: moves(node) for node in mesh}
        for node in hasty:
            node.run("pkill ping")
        wait_until(lambda: all(moves(n) > before[n] for n in hasty), 40, "the hasty ones leave")
        # The other one of their two peers may have been busy a moment longer
        relayed = lambda: all(all_linked(p, "relay") for p in pairs)
        wait_until(relayed, 15, "the patient ones follow")
        # Long enough for five checks
        for _ in range(25):
            time.sleep(1)
            assert relayed()
        # One per peer, and one more in case packets of both ends cross
        assert all(moves(n) - before[n] <= 3 for n in hasty)
        assert all(moves(n) == before[n] for n in patient)
    finally:
        for node in hasty:
            node.run("pkill ping", check=False)
            hub.set_for(node)
        hub.set()
        hub.direct("always", *mesh)
        for node in one_by_one(mesh):
            node.refresh()
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")


def test_pairs_can_differ(mesh, hub):
    """One is always direct and one never, while all others only are when busy"""
    kernel1, kernel2, neptun1, neptun2 = mesh
    # In this order for the same reason as above
    hub.direct("busy", *mesh)
    hub.set(**hub.BATTERY)
    try:
        for node in one_by_one(mesh):
            node.refresh()
        wait_until(lambda: all_linked(mesh, "idle"), 60, "nobody talks")
        interfaces = lambda: [n.run("cat /sys/class/net/meshy0/ifindex").stdout for n in mesh]
        before = interfaces()
        # A connection that has nothing to do with it
        kernel1.run(f"ping -i 0.2 -c 100 {neptun2.ip} > /tmp/ping & sleep 0.1")

        # Two of the kernel, where nothing comes up without a keepalive, and one of each
        always = (kernel1, kernel2), (kernel2, neptun1)
        for pair in always:
            hub.direct("always", *pair)
        hub.direct("never", neptun1, neptun2)
        assert hub.applied(kernel1) == hub.applied(neptun2) == {"state": "waiting"}
        for node in one_by_one(mesh):
            node.refresh()
        wait_until(lambda: all(all_linked(p, "direct") for p in always), 60, "without traffic")
        assert all(hub.applied(n) == {"state": "applied"} for n in mesh)

        neptun1.run(f"ping -i 0.1 -s 1000 {neptun2.ip} > /dev/null & sleep 0.1")
        neptun2.run(f"ping -i 0.1 -s 1000 {neptun1.ip} > /dev/null & sleep 0.1")
        # Longer than it takes to go direct when busy, and to go back when quiet
        for _ in range(30):
            time.sleep(1)
            assert all(all_linked(p, "direct") for p in always)
            assert all_linked((neptun1, neptun2), "relay")
        assert kernel1.link(neptun1) == "idle"
        assert ", 0% packet loss" in kernel1.run("cat /tmp/ping").stdout
        assert interfaces() == before
        assert_all_ping(mesh)

        # And back, again without a new tunnel
        hub.direct("busy", *mesh)
        for node in one_by_one(mesh):
            node.refresh()
        busy = lambda: all_linked((neptun1, neptun2), "direct")
        wait_until(busy, 60, "a pair may go direct again")
        quiet = lambda: all(all_linked(p, "relay") for p in always)
        wait_until(quiet, 60, "quiet pairs are back on the relay")
        assert interfaces() == before
    finally:
        for node in (neptun1, neptun2):
            node.run("pkill ping", check=False)
        hub.set()
        hub.direct("always", *mesh)
        for node in one_by_one(mesh):
            node.refresh()
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")


def test_nodes_work_without_the_hub(mesh, hub):
    hub.stop()
    try:
        assert_all_ping(mesh[:3])
        mesh[3].stop()
        mesh[3].start()
        wait_until(lambda: mesh[3].status(), 10, "it uses the network from last time")
        unreachable = lambda: any("can't reach the hub" in p for p in mesh[3].status()["problems"])
        wait_until(unreachable, 10, "it says what's missing")
    finally:
        hub.start()
    wait_until(lambda: mesh[3].pings(mesh[0], 1), 60, "all is well again")
    mesh[3].refresh()
    wait_until(lambda: mesh[3].status()["problems"] == [], 10, "the hub is back")
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")


def test_a_killed_daemon_recovers(mesh):
    for node in (mesh[0], mesh[2]):
        node.stop("KILL")
        node.start()
        wait_until(lambda: node.pings(mesh[1], 1), 30, f"{node} is connected again")
    assert "removing the interface that a crash left behind" in mesh[0].log()


def test_libtelio_is_started_again_when_a_task_ends(mesh):
    """The relay's, as nothing else would bring that back. Without WireGuard's, the interface is
    gone, which meshyd notices anyway."""
    for node in (mesh[0], mesh[2]):
        before = node.tunnel()
        assert before
        node.break_libtelio()
        wait_until(lambda: node.tunnel() not in (None, before), 20, f"{node} has a new tunnel")
        wait_until(lambda: node.pings(mesh[1], 1), 30, f"{node} is connected again")
        assert mesh[1].pings(node)
        wait_until(lambda: node.status()["relay_connected"], 20, f"{node} is on the relay again")
        assert node.status()["problems"] == []
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")


def test_stopping_leaves_nothing_behind(mesh):
    for node in (mesh[0], mesh[2]):
        node.stop()
        left = node.run("ip link; ip rule; ls /run/meshy.sock", check=False).stdout
        assert "meshy" not in left and "lookup 1000" not in left
        node.start()


def test_the_relay_is_used_while_udp_is_blocked(mesh, hub):
    pair = mesh[0], mesh[3]
    for node in pair:
        node.stop()
        node.run(BLOCK.format("A"))
    for node in one_by_one(pair):
        node.start()
    wait_until(lambda: all_linked(pair, "relay"), 30, "the relay is used")
    assert_all_ping(pair)
    assert_traffic_is_reported(hub, pair, "relayed")
    for node in pair:
        node.run(BLOCK.format("D"))
    # All, as one still connecting would connect to a node that the next test has restarted
    wait_until(lambda: all_linked(mesh, "direct"), 60, "a direct path is found")
    assert_all_ping(pair)


def test_a_dead_relay_connection_is_replaced(mesh, hub):
    """Nothing is sent and nobody closes it, as when a router has forgotten it"""
    pair = mesh[1], mesh[2]
    # In this order for the same reason as in test_direct_paths_only_while_busy
    hub.direct("busy", *mesh)
    hub.set(**hub.BATTERY, relay_ping_secs=15)
    ports = lambda node: node.run(
        "ss -Htn state established dst 10.77.0.2:8080 | awk '{print $3}' | sed 's/.*://'"
    ).stdout.split()
    cut = {}
    try:
        for node in one_by_one(mesh):
            node.refresh()
        wait_until(lambda: all_linked(mesh, "idle"), 60, "nobody talks")
        for node in pair:
            cut[node] = ports(node)
            assert cut[node]
            for port in cut[node]:
                node.run(CUT.format("A", port))
        # 15 s until the ping and 15 s for the answer, while TCP alone would take over 2 minutes
        new = lambda: all(n.status()["relay_connected"] and set(ports(n)) - set(cut[n]) for n in pair)
        wait_until(new, 45, "they are on the relay again")
        assert_all_ping(pair)
    finally:
        for node, old in cut.items():
            for port in old:
                node.run(CUT.format("D", port))
        hub.set()
        hub.direct("always", *mesh)
        for node in one_by_one(mesh):
            node.refresh()
    wait_until(lambda: all_linked(mesh, "direct"), 60, "all are direct again")

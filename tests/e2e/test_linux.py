from itertools import combinations, permutations

from mesh import wait_until

ROUTES = "ip route show table 1000"
BLOCK = "iptables -{} OUTPUT -o eth0 -p udp -j DROP"


def all_linked(nodes, link):
    return all(a.link(b) == link for a, b in permutations(nodes, 2))


def assert_all_ping(nodes):
    failed = [(a, b) for a, b in permutations(nodes, 2) if not a.pings(b)]
    assert not failed


def test_all_nodes_reach_each_other_directly(mesh):
    wait_until(lambda: all_linked(mesh, "direct"), 30, "all nodes are connected directly")
    assert_all_ping(mesh)
    for node in mesh:
        status = node.status()
        assert status["relay_connected"]
        assert status["problems"] == []
        wanted = "kernel WireGuard" if node.name.startswith("kernel") else "neptun"
        assert status["tunnel"] == wanted


def test_a_deleted_route_returns_within_a_second(mesh):
    for node in (mesh[0], mesh[2]):
        node.run("ip route del 100.64.0.0/10 table 1000")
        wait_until(lambda: "100.64.0.0/10" in node.run(ROUTES).stdout, 1, "the route is back")
        assert node.pings(mesh[1])


def test_a_deleted_interface_returns(mesh):
    for node in (mesh[0], mesh[2]):
        node.run("ip link del meshy0")
        wait_until(lambda: node.pings(mesh[3], 1), 20, f"{node} is connected again")


def test_nodes_are_removed_and_added_by_a_reload(mesh, network):
    pid = mesh[0].run("pgrep -x meshyd").stdout
    network.write(mesh[:3])
    try:
        assert "nodes: 3" in mesh[0].run("meshy check").stdout
        mesh[0].run("meshy reload")
        assert mesh[0].link(mesh[3]) is None
        assert not mesh[0].pings(mesh[3], 1)
        assert mesh[0].pings(mesh[1])
    finally:
        network.write(mesh)
    mesh[0].run("meshy reload")
    wait_until(lambda: mesh[0].pings(mesh[3], 1), 30, "the node is back")
    assert mesh[0].run("pgrep -x meshyd").stdout == pid


def test_an_invalid_file_changes_nothing(mesh, network):
    good = network.file.read_text()
    network.file.write_text(good.replace("100.64.1.2", "10.0.0.1"))
    try:
        for command in ("meshy check", "meshy reload"):
            result = mesh[0].run(command, check=False)
            assert result.returncode == 1
            assert "network.toml: line 7: 10.0.0.1 is outside" in result.stderr
        assert mesh[0].pings(mesh[1])
    finally:
        network.file.write_text(good)


def test_a_killed_daemon_recovers(mesh):
    for node in (mesh[0], mesh[2]):
        node.stop("KILL")
        node.start()
        wait_until(lambda: node.pings(mesh[1], 1), 30, f"{node} is connected again")
    assert "removing the interface that a crash left behind" in mesh[0].log()


def test_stopping_leaves_nothing_behind(mesh):
    for node in (mesh[0], mesh[2]):
        node.stop()
        left = node.run("ip link; ip rule; ls /run/meshy.sock", check=False).stdout
        assert "meshy" not in left and "lookup 1000" not in left
        node.start()


def test_the_relay_is_used_while_udp_is_blocked(mesh):
    pair = mesh[0], mesh[3]
    for node in pair:
        node.stop()
        node.run(BLOCK.format("A"))
    for node in pair:
        node.start()
    wait_until(lambda: all_linked(pair, "relay"), 30, "the relay is used")
    assert_all_ping(pair)
    for node in pair:
        node.run(BLOCK.format("D"))
    wait_until(lambda: all_linked(pair, "direct"), 60, "a direct path is found")
    assert_all_ping(pair)

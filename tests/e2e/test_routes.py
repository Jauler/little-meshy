"""Networks behind nodes: two homes that both use 192.168.50.0/24, each with a printer that
knows nothing about the mesh and has no way out."""

import re
import time

import pytest

from mesh import Container, one_by_one, run, wait_until

HOME = "192.168.50.0/24"
PRINTER = "192.168.50.7"
SECOND = "192.168.50.8"
SERVE = {
    # They answer with their name and who asked
    "TCP": "socat TCP-LISTEN:80,fork,reuseaddr SYSTEM:'echo {} $SOCAT_PEERADDR'",
    "UDP": "socat UDP-RECVFROM:80,fork,reuseaddr SYSTEM:'echo {} $SOCAT_PEERADDR'",
}


def sets(node, name, value):
    node.run(f"echo {value} > /proc/sys/net/ipv4/{name}")


def interface(container, address):
    """Named by Docker, in no particular order"""
    show = f"ip -o -4 addr show | grep ' {address}' | awk '{{print $2}}'"
    return container.run(show).stdout.strip()


@pytest.fixture(scope="module")
def homes(mesh):
    """A gateway of each kind, kernel1 and neptun1, and the printers"""
    printers = Container("printer1"), Container("printer2")
    gateways = mesh[0], mesh[2]
    for n, (printer, gateway) in enumerate(zip(printers, gateways), 1):
        run("docker", "network", "connect", f"meshy-e2e_home{n}", gateway.container)
        for container, address in ((printer, f"{PRINTER}/24"), (printer, f"{SECOND}/24"),
                                   (gateway, "192.168.50.1/24")):
            container.run(f"ip addr add {address} dev {interface(container, f'10.79.{n}.')}")
        printer.run("ip route del default")
        for serve in SERVE.values():
            printer.run(f"{serve.format(printer.name)} > /dev/null 2>&1 & sleep 0.1")
        # Docker turns it on for all containers, but a machine without it has it off
        sets(gateway, "ip_forward", 0)
    yield printers
    for n, gateway in enumerate(gateways, 1):
        run("docker", "network", "disconnect", f"meshy-e2e_home{n}", gateway.container)


@pytest.fixture
def routes(homes, mesh, hub):
    """Waits until each gateway has told the hub that it is one, and removes all routes at the end"""
    for node in mesh:
        node.refresh()
    can = lambda: all(hub.member(n)["can_route"] for n in mesh)
    wait_until(can, 20, "all nodes say that they can be gateways")
    yield
    hub.remove_routes()
    arrive(hub, *mesh)
    for node in mesh:
        assert "meshyd" not in node.run("nft list ruleset").stdout
        assert "1001" not in node.run("ip rule; ip route show table all").stdout
    for gateway in (mesh[0], mesh[2]):
        assert forwarding(gateway) == set()


def forwarding(node):
    """Where it's on"""
    switches = node.run("grep -l 1 /proc/sys/net/ipv4/conf/*/forwarding", check=False).stdout
    return {path.split("/")[-2] for path in switches.split()}


def arrive(hub, *nodes):
    """Lets these nodes ask the hub"""
    for node in one_by_one(nodes) if len(nodes) < 3 else nodes:
        node.refresh()
    applied = lambda: all(hub.applied(n) == {"state": "applied"} for n in nodes)
    wait_until(applied, 20, f"{nodes} have the routes")


def asks(node, ip=PRINTER, protocol="TCP"):
    """The name of the printer that answers, and whom it saw. None if nobody does."""
    # UDP needs something to send, and is over when nothing comes for a while
    command = f"echo hi | timeout 5 socat -t3 -T3 - {protocol}:{ip}:80"
    answer = node.run(command + (",connect-timeout=3" if protocol == "TCP" else ""), check=False)
    return answer.stdout.split() or None


def reaches(node, printer):
    """In every way, and as if it was the gateway"""
    expected = [printer.name, "192.168.50.1"]
    wait_until(lambda: asks(node) == expected, 20, f"{node} reaches {printer}")
    assert asks(node, protocol="UDP") == expected
    assert node.pings_ip(PRINTER)


def test_a_network_is_reached_through_a_node(routes, homes, mesh, hub):
    kernel1, kernel2, neptun1, neptun2 = mesh
    assert asks(kernel2) is None
    id = hub.route(HOME, kernel1)
    arrive(hub, *mesh)
    for node in (kernel2, neptun2):
        reaches(node, homes[0])
        assert f"network {HOME}: through kernel1\n" in node.run("meshy status").stdout
    # It's in a network with the same addresses, which wins
    assert asks(neptun1) == ["printer2", "192.168.50.1"]
    key = hub.member(neptun1)["key"]
    assert hub.routes()[0]["hidden"] == {key: [HOME]}
    assert "its own route to" in neptun1.run("meshy status").stdout

    # With neptun as the gateway, and over the relay
    hub.route(HOME, neptun1, id=id)
    hub.direct("never", *mesh)
    try:
        arrive(hub, *mesh)
        relayed = lambda: neptun1.link(kernel2) == neptun1.link(neptun2) == "relay"
        wait_until(relayed, 60, "the gateway only uses the relay")
        for node in (kernel2, neptun2):
            reaches(node, homes[1])
        assert neptun1.link(kernel2) == "relay"
    finally:
        hub.direct("always", *mesh)
        for node in one_by_one(mesh):
            node.refresh()
    direct = lambda: neptun1.link(kernel2) == neptun1.link(neptun2) == "direct"
    wait_until(direct, 60, "it connects directly again")
    reaches(kernel2, homes[1])


def test_the_same_network_can_be_in_two_places(routes, homes, mesh, hub):
    kernel1, kernel2, neptun1, neptun2 = mesh
    hub.route(HOME, kernel1, kernel2)
    hub.route(HOME, neptun1, neptun2)
    arrive(hub, *mesh)
    reaches(kernel2, homes[0])
    reaches(neptun2, homes[1])
    with pytest.raises(AssertionError, match="also applies to kernel2"):
        hub.route(HOME, neptun2, kernel2)


def test_a_gateway_keeps_others_out(routes, homes, mesh, hub):
    kernel1, kernel2, neptun1, neptun2 = mesh
    id = hub.route(HOME, kernel1, kernel2, neptun2)
    arrive(hub, *mesh)
    reaches(kernel2, homes[0])
    reaches(neptun2, homes[0])
    # Both still have the route, as they don't ask the hub, but only one may use it. That ends
    # what is open already.
    kernel2.run(f"ping -i 0.2 {PRINTER} > /tmp/ping & sleep 1")
    hub.route(HOME, kernel1, neptun2, id=id)
    try:
        arrive(hub, kernel1)
        replies = lambda: kernel2.run("grep -c 'bytes from' /tmp/ping", check=False).stdout
        before = replies()
        assert int(before) > 0
        time.sleep(2)
        assert replies() == before
        assert HOME in kernel2.run("ip route show table 1001").stdout
        assert asks(kernel2) is None
        reaches(neptun2, homes[0])
    finally:
        kernel2.run("pkill ping")
    # Nor does anyone get out of that network. Both targets would find the way back.
    printer = homes[0]
    lan = kernel1.run("hostname -I | tr ' ' '\\n' | grep 10.77.0.").stdout.strip()
    gateway = kernel1.run("hostname -I | tr ' ' '\\n' | grep 10.79.1.").stdout.strip()
    printer.run(f"ip route add default via {gateway}")
    hub.run(f"ip route add {HOME} via {lan}")
    # For the answers of the hub. No route needs it, so meshyd leaves it off.
    outside = interface(kernel1, "10.77.0.")
    sets(kernel1, f"conf/{outside}/forwarding", 1)
    try:
        targets = (neptun2.ip, "10.77.0.2")
        ping = lambda: printer.run(f"ping -c 1 -W 1 -I {PRINTER} {target}", check=False)
        for target in targets:
            assert ping().returncode
        # It is the firewall that stops them. meshyd may repair it at any moment.
        for target in targets:
            unlocked = lambda: (kernel1.run("nft flush chain ip meshyd forward"), ping())[1]
            wait_until(lambda: unlocked().returncode == 0, 10, f"{target} answers without the firewall")
    finally:
        printer.run("ip route del default")
        hub.run(f"ip route del {HOME}")
        sets(kernel1, f"conf/{outside}/forwarding", 0)


def test_the_most_specific_route_counts_even_while_its_gateway_is_off(routes, homes, mesh, hub):
    kernel1, kernel2, neptun1, neptun2 = mesh
    hub.route("192.168.0.0/16", kernel1)
    hub.route(PRINTER, neptun1)
    arrive(hub, *mesh)
    for node in (kernel2, neptun2):
        reaches(node, homes[1])
        assert asks(node, SECOND) == ["printer1", "192.168.50.1"]
    neptun1.stop()
    try:
        assert asks(kernel2) is None
        assert asks(kernel2, SECOND) == ["printer1", "192.168.50.1"]
    finally:
        neptun1.start()
    wait_until(lambda: asks(kernel2) == ["printer2", "192.168.50.1"], 60, "it's back")


def test_a_gateway_works_next_to_docker(routes, homes, mesh, hub):
    """With the firewall that Docker sets up, and one of its published ports"""
    kernel1, kernel2, _, neptun2 = mesh
    printer = homes[0]
    inside = printer.run("hostname -i").stdout.split()[0]
    gateway = kernel1.run("hostname -I | tr ' ' '\\n' | grep 10.79.1.").stdout.strip()
    rules = """
        iptables -N DOCKER-USER; iptables -A DOCKER-USER -j RETURN
        iptables -P FORWARD DROP; iptables -A FORWARD -j DOCKER-USER
        iptables -A FORWARD -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
        iptables -A FORWARD -d {0} -p tcp --dport 80 -j ACCEPT
        iptables -t nat -A PREROUTING -p tcp --dport 8099 -m addrtype --dst-type LOCAL \
            -j DNAT --to-destination {0}:80
        """.format(inside)
    kernel1.run("iptables -t nat -L > /dev/null; iptables-save > /tmp/before")
    kernel1.run(rules)
    sets(kernel1, "ip_forward", 1)
    printer.run(f"ip route add 100.64.0.0/10 via {gateway}")
    published = lambda node: node.run(f"echo hi | timeout 5 socat -t3 - TCP:{kernel1.ip}:8099",
                                      check=False).stdout.split()
    try:
        chain = kernel1.run("iptables -S DOCKER-USER").stdout
        assert published(kernel2) == ["printer1", kernel2.ip]
        id = hub.route(HOME, kernel1, kernel2)
        arrive(hub, *mesh)
        reaches(kernel2, homes[0])
        # What worked before still does, also for those who may not use the route
        assert published(kernel2) == ["printer1", kernel2.ip]
        assert published(neptun2) == ["printer1", neptun2.ip]
        assert asks(neptun2) is None
        # Docker starts again
        kernel1.run("iptables -F DOCKER-USER; iptables -A DOCKER-USER -j RETURN")
        wait_until(lambda: asks(kernel2), 15, "the rules are back")
        hub.put(f"routes/{id}", None, "DELETE")
        arrive(hub, *mesh)
        assert kernel1.run("iptables -S DOCKER-USER").stdout == chain
        assert {"all", "meshy0"} <= forwarding(kernel1), "Docker needs it"
    finally:
        printer.run("ip route del 100.64.0.0/10")
        kernel1.run("iptables -P FORWARD ACCEPT; iptables -F; iptables -t nat -F; iptables -X")
        sets(kernel1, "ip_forward", 0)


def test_a_gateway_recovers(routes, homes, mesh, hub):
    kernel1, kernel2, *_ = mesh
    hub.route(HOME, kernel1)
    arrive(hub, *mesh)
    reaches(kernel2, homes[0])
    # As when nftables.service starts again
    kernel1.run("nft flush ruleset")
    wait_until(lambda: asks(kernel2), 15, "the rules are back")
    kernel1.stop("KILL")
    assert "meshyd" in kernel1.run("nft list ruleset").stdout
    kernel1.start()
    wait_until(lambda: asks(kernel2), 60, "it works again")
    kernel1.stop()
    assert "meshyd" not in kernel1.run("nft list ruleset").stdout
    assert forwarding(kernel1) == set()
    kernel1.start()
    wait_until(lambda: asks(kernel2), 60, "it works again")


def test_gateways_are_only_reached_where_they_can_be(homes, mesh):
    """They have addresses in a home as well, which the others have no way to. See
    doc/past_bugs/unreachable-addresses.md"""
    kernel1, kernel2, neptun1, neptun2 = mesh
    gateways, others = (kernel1, neptun1), (kernel2, neptun2)
    before = {node: len(node.log()) for node in others}
    for gateway in one_by_one(gateways):
        gateway.stop()
        gateway.start()
    # Not the state from before the restart, which the others notice late
    new = lambda node: node.log()[before[node]:]
    paths = lambda node, gateway: set(re.findall(
        rf"connection changed peer={gateway} link=direct endpoint=Some\((.*):", new(node)))
    pairs = [(node, gateway) for node in others for gateway in gateways]
    wait_until(lambda: all(paths(*pair) for pair in pairs), 60, "all are direct again")
    # The others can still show the path to the process that is gone, and are out of reach until they
    # notice. The next tests need them.
    both = lambda node, gateway: node.link(gateway) == "direct" == gateway.link(node)
    wait_until(lambda: all(both(*pair) for pair in pairs), 60, "in both directions")
    found = {f"{node} to {gateway}": paths(node, gateway) for node, gateway in pairs}
    assert all(ip.startswith("10.77.") for ips in found.values() for ip in ips), found


def test_a_network_the_gateway_does_not_know_is_told(routes, mesh, hub):
    hub.route("172.29.0.0/16", mesh[0])
    arrive(hub, *mesh)
    assert hub.routes()[0]["unknown"]
    assert "the one to the internet" in mesh[0].run("meshy status").stdout


def phone_asks(phone, ip):
    """TCP, as the phone's own tools have no better way"""
    return phone.run(f"echo hi | nc -w 4 {ip} 80", check=False).stdout.split() or None


def test_a_phone_reaches_a_network(routes, homes, mesh, hub, phone):
    kernel1, _, neptun1, _ = mesh
    id = hub.route(HOME, kernel1)
    arrive(hub, *mesh, phone)
    for gateway, printer in ((kernel1, homes[0]), (neptun1, homes[1])):
        hub.route(HOME, gateway, id=id)
        arrive(hub, *mesh, phone)
        expected = [printer.name, "192.168.50.1"]
        wait_until(lambda: phone_asks(phone, PRINTER) == expected, 30, f"it reaches {printer}")
        assert phone.pings_ip(PRINTER)
    hub.remove_routes()
    arrive(hub, *mesh, phone)
    assert phone_asks(phone, PRINTER) is None
    wait_until(lambda: phone.pings(kernel1, 1), 30, "the rest still works")


def test_a_phone_connects_outside_of_its_tunnel(routes, mesh, hub, phone):
    """The route leads to the addresses that the nodes themselves have. If libtelio's packets
    took it, they would go through the tunnel that they are supposed to carry."""
    kernel1 = mesh[0]
    hub.route("10.77.0.0/24", kernel1, phone)
    arrive(hub, *mesh, phone)
    # The hub sees the gateway instead of the phone
    port = lambda: phone.run("echo hi | nc -w 4 10.77.0.2 8080", check=False)
    wait_until(lambda: "400" in port().stdout, 30, "the phone uses the route")
    assert "10.77.0.0/24" in phone.run("ip route show table all").stdout
    direct = lambda: all(phone.link(n) == "direct" == n.link(phone) for n in mesh)
    wait_until(direct, 60, "it's connected directly")
    # And stays so, for longer than it takes to notice a dead path
    for _ in range(30):
        time.sleep(1)
        assert kernel1.link(phone) == "direct"
    assert direct()
    for node in mesh:
        assert phone.pings(node)

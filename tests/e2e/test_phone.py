from mesh import wait_until


def assert_reachable(phone, mesh):
    """Both ways, with every adapter"""
    for node in mesh:
        wait_until(lambda: node.pings(phone, 1), 30, f"{node} reaches the phone")
        assert phone.pings(node), f"the phone doesn't reach {node}"


def test_the_phone_and_all_nodes_reach_each_other(phone, mesh):
    assert_reachable(phone, mesh)


def test_the_phone_connects_directly(phone, mesh):
    direct = lambda: all(phone.link(n) == "direct" == n.link(phone) for n in mesh)
    wait_until(direct, 60, "both sides report direct connections")
    assert_reachable(phone, mesh)


def test_turning_it_off_and_on(phone, mesh):
    phone.stop()
    assert not mesh[0].pings(phone, 1)
    phone.start()
    assert_reachable(phone, mesh)


def test_it_recovers_when_the_network_was_gone(phone, mesh):
    phone.run("svc wifi disable; svc data disable")
    wait_until(lambda: not mesh[0].pings(phone, 1), 30, "the phone is offline")
    phone.run("svc wifi enable; svc data enable")
    assert_reachable(phone, mesh)


def test_a_new_network_file_is_used(phone, mesh, network):
    network.write([*mesh[:3], phone])
    phone.import_network()
    phone.start()
    wait_until(lambda: not phone.pings(mesh[3], 1), 10, "the removed node is gone")
    assert phone.pings(mesh[0])
    network.write([*mesh, phone])
    phone.import_network()
    phone.start()
    assert_reachable(phone, mesh)

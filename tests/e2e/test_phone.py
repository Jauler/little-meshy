import time

import pytest

from mesh import one_by_one, wait_until


def assert_reachable(phone, mesh):
    """Both ways, with every adapter"""
    for node in mesh:
        wait_until(lambda: node.pings(phone, 1), 30, f"{node} reaches the phone")
        assert phone.pings(node), f"the phone doesn't reach {node}"


def wait_until_direct(phone, mesh):
    direct = lambda: all(phone.link(n) == "direct" == n.link(phone) for n in mesh)
    wait_until(direct, 60, "the phone and all nodes report direct connections")


def test_the_phone_and_all_nodes_reach_each_other(phone, mesh):
    assert_reachable(phone, mesh)


def test_the_phone_connects_directly(phone, mesh):
    wait_until_direct(phone, mesh)
    assert_reachable(phone, mesh)


def test_the_phone_reports_its_paths_and_traffic(phone, mesh, hub):
    traffic = hub.traffic(phone, mesh[0])
    assert traffic["direct", "sent"] > 0 and traffic["direct", "received"] > 0
    assert hub.member(phone)["version"] == hub.member(mesh[0])["version"]
    links = {p["key"]: p["link"] for p in hub.member(phone)["links"]["peers"]}
    assert links[hub.member(mesh[0])["key"]] == "direct"


def test_turning_it_off_and_on(phone, mesh):
    phone.stop()
    assert not mesh[0].pings(phone, 1)
    phone.start()
    assert_reachable(phone, mesh)


def test_turning_it_on_right_after_off_wins(phone, mesh):
    phone.app("off")
    phone.app("on")
    time.sleep(3)  # it used to stop once everything was closed
    assert phone.has_tunnel()
    assert_reachable(phone, mesh)


def test_the_screen_shows_and_controls_it(phone, mesh):
    phone.open_screen()
    wait_until(lambda: phone.says("word", "Connected"), 20, "it says that it's connected")
    assert phone.says("detail", phone.ip)
    phone.tap("refresh")
    wait_until(lambda: phone.says("settings", "just now"), 20, "the hub was asked")
    phone.tap("power")
    wait_until(lambda: phone.says("word", "Off"), 20, "it says that it's off")
    assert not phone.has_tunnel()
    phone.tap("power")
    wait_until(lambda: phone.says("word", "Connected"), 20, "it's connected again")
    assert_reachable(phone, mesh)


AUTO = "com.google.android.projection.gearhead"
CONTACTS = "com.android.contacts"
HUB = "10.77.0.2"  # reached without the mesh


def test_android_auto_is_left_out_from_the_start(phone, mesh):
    if not phone.has_app(AUTO):
        pytest.skip("this version of Android comes without it")
    assert phone.app_pings(AUTO, HUB)
    assert not phone.app_pings(AUTO, mesh[0].ip)
    assert phone.pings(mesh[0])


def open_apps(phone):
    phone.open_screen()
    phone.tap("left_out")
    wait_until(lambda: phone.view("app_name") is not None, 20, "the list of apps is there")


def switch_contacts(phone, expected):
    open_apps(phone)
    phone.tap("search")
    phone.run("input text contacts")
    phone.shows("app_name", "Contacts")
    phone.tap("app_switch")
    wait_until(lambda: phone.view("app_switch").get("checked") == expected, 10, "it's switched")


def test_an_app_can_be_left_out(phone, mesh):
    """Always the same app, as others may not reach the node for reasons of their own"""
    in_mesh = lambda: phone.app_pings(CONTACTS, mesh[0].ip)
    assert in_mesh() and phone.app_pings(CONTACTS, HUB)
    first = phone.tunnel()
    switch_contacts(phone, "true")
    assert phone.tunnel() == first, "changes wait until the list is left"
    phone.run("input keyevent KEYCODE_HOME")
    wait_until(lambda: phone.tunnel() not in (None, first), 10, "there is a new tunnel")
    assert not in_mesh() and phone.app_pings(CONTACTS, HUB)
    assert_reachable(phone, mesh)
    assert not in_mesh()

    second = phone.tunnel()
    open_apps(phone)
    phone.run("input keyevent KEYCODE_HOME")
    time.sleep(6)  # the engine also compares by itself every 5 s
    assert phone.tunnel() == second, "nothing was switched"

    switch_contacts(phone, "false")
    phone.run("input keyevent KEYCODE_HOME")
    wait_until(lambda: phone.tunnel() not in (None, second), 10, "there is a new tunnel")
    wait_until(in_mesh, 30, "the app is back in the mesh")
    assert_reachable(phone, mesh)


def test_it_recovers_when_the_network_was_gone(phone, mesh):
    phone.run("svc wifi disable; svc data disable")
    wait_until(lambda: not mesh[0].pings(phone, 1), 30, "the phone is offline")
    phone.run("svc wifi enable; svc data enable")
    assert_reachable(phone, mesh)


def test_libtelio_is_started_again_when_a_task_ends(phone, mesh):
    before = phone.tunnel()
    assert before
    phone.break_libtelio()
    wait_until(lambda: phone.tunnel() not in (None, before), 20, "the phone has a new tunnel")
    assert_reachable(phone, mesh)


def test_changes_at_the_hub_arrive(phone, mesh, hub):
    mesh[3].run("meshy leave")
    phone.refresh()
    wait_until(lambda: phone.link(mesh[3]) is None, 10,
               "the node that left is gone")
    assert phone.pings(mesh[0])
    mesh[3].join(hub)
    phone.refresh()
    for node in one_by_one(mesh[:3]):
        node.refresh()
    assert_reachable(phone, mesh)


def test_the_phone_uses_settings_from_the_hub(phone, mesh, hub):
    hub.set_for(phone, extra={"direct": None})
    phone.refresh()
    wait_until(lambda: hub.applied(phone) == {"state": "applied"}, 30, "the hub knows")
    wait_until(lambda: mesh[0].link(phone) == "relay", 40, "it only uses the relay")
    assert_reachable(phone, mesh)
    hub.set_for(phone)
    phone.refresh()
    wait_until_direct(phone, mesh)


def test_the_phone_treats_nodes_differently(phone, mesh, hub):
    hub.direct("never", phone, mesh[0])
    for node in one_by_one((phone, mesh[0])):
        node.refresh()
    relayed = lambda: phone.link(mesh[0]) == "relay" == mesh[0].link(phone)
    wait_until(relayed, 40, "this pair only uses the relay")
    assert phone.link(mesh[1]) == "direct" == mesh[1].link(phone)
    assert_reachable(phone, mesh)
    hub.direct("always", phone, mesh[0])
    for node in one_by_one((phone, mesh[0])):
        node.refresh()
    wait_until_direct(phone, mesh)


def test_the_phone_runs_and_uses_a_service(phone, mesh, hub):
    node = mesh[2]
    hub.choose(phone, prefix="hello")
    wait_until(lambda: hub.usage(phone) == "running", 20, "it runs on the phone")
    node.refresh()
    wait_until(lambda: phone.name in node.echo_contacts(), 10, "the node knows where")
    port = node.echo_contacts()[phone.name]
    assert node.ask(phone.ip, port, "hi") == f"hello {node.name}: hi"

    phone.stop()
    phone.start()
    again = lambda: node.ask(phone.ip, port, "hi") == f"hello {node.name}: hi"
    wait_until(again, 30, "it's back on the same port")

    hub.choose(node)
    phone.refresh()
    wait_until(lambda: hub.usage(node) == "running", 20, "it moved to the node")
    wait_until(lambda: hub.usage(phone) == "off", 20, "and is off on the phone")
    port = node.echo_contacts()[node.name]
    assert phone.ask(node.ip, port, "hi") == f"echo {phone.name}: hi"
    hub.choose(node, enabled=False)


def test_a_problem_can_be_reported_on_the_phone(phone, mesh, hub):
    collector = mesh[2]
    hub.choose(collector, service="logs")
    wait_until(lambda: hub.usage(collector, "logs") == "running", 20, "the collector runs")
    phone.refresh()
    assert phone.looks_up("private.example.com")
    phone.open_screen()
    phone.tap("report")
    phone.shows("question", "Report a problem")
    phone.tap("text")
    phone.run("input text slow")
    # The keyboard may cover the button
    phone.run("input keyevent KEYCODE_BACK")
    phone.tap("confirm")
    phone.shows("question", "Report sent")
    name = collector.run("ls /var/lib/meshy/collected | grep _phone").stdout.split()[-1]
    text = collector.run(f"zcat /var/lib/meshy/collected/{name}").stdout
    assert '"text": "slow"' in text and "Android 11" in text
    assert "DEBUG telio" in text and "SecretKey([" not in text
    assert "private.example" not in text, "what apps look up is private"
    phone.tap("confirm")
    hub.choose(collector, enabled=False, service="logs")


def test_without_the_permission_it_is_off_and_says_why(phone, mesh):
    phone.stop()
    phone.run(f"appops set {phone.APP} ACTIVATE_VPN ignore")
    phone.app("on")
    phone.open_screen()
    phone.shows("detail", "permission is missing")
    assert phone.says("word", "Off") and not phone.has_tunnel()
    phone.run(f"appops set {phone.APP} ACTIVATE_VPN allow")
    phone.start()
    assert_reachable(phone, mesh)


@pytest.mark.parametrize("what", ["update", "reboot"])
def test_it_comes_back_only_if_it_was_on(phone, mesh, what):
    def interrupt():
        before = phone.asked_to_start()
        getattr(phone, what)()
        asked = lambda: phone.asked_to_start() not in ("", before)
        wait_until(asked, 60, "the app was asked to start")

    interrupt()
    wait_until(phone.has_tunnel, 15, "it turned itself on")
    assert_reachable(phone, mesh)

    phone.stop()
    interrupt()
    assert phone.asked_to_start().endswith("next=STAY_OFF")
    assert not phone.has_tunnel()
    phone.start()
    assert_reachable(phone, mesh)

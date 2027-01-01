"""Copying on one device and pasting on another. See doc/clipboard.md"""

import time

import pytest

from mesh import wait_until

ENV = "env XDG_RUNTIME_DIR=/tmp/kai WAYLAND_DISPLAY=wayland-1"


class Desktop:
    """The session of a user on a node, with sway but without a screen"""

    def __init__(self, node):
        self.node = node

    def __repr__(self):
        return f"the desktop on {self.node}"

    def run(self, command, check=True):
        return self.node.run(f"runuser -u kai -- {ENV} {command}", check)

    def start(self):
        self.node.run("useradd kai && install -d -o kai -m 700 /tmp/kai && "
                      "echo 'exec RUST_BACKTRACE=1 MESHY_LOG=debug meshy clipboard > /tmp/kai/log 2>&1' > /tmp/sway")
        # It doesn't use the graphics card here, but refuses to start if the host has one by Nvidia
        self.run("env -u WAYLAND_DISPLAY WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 "
                 "WLR_RENDERER=pixman sway --unsupported-gpu -c /tmp/sway > /tmp/kai/sway 2>&1 &")
        runs = lambda: self.node.run("pgrep -fx 'meshy clipboard'", check=False).returncode == 0
        wait_until(runs, 15, f"{self} runs our program")

    def copy(self, text, options=""):
        # It stays in the background to hand the text over
        self.run(f"wl-copy {options} '{text}' > /dev/null 2>&1")

    def paste(self):
        return self.run("wl-paste --no-newline", check=False).stdout

    def gets(self, text):
        wait_until(lambda: self.paste() == text, 10, f"{self} has {text!r}")


def enable(hub, mesh, *nodes, **config):
    for node in nodes:
        hub.choose(node, service="clipboard", user="kai", **config)
    for node in nodes:
        wait_until(lambda: hub.usage(node, "clipboard") == "running", 20, f"it runs on {node}")
    for node in mesh:
        node.refresh()
        known = lambda: {p["member"]["name"] for p in (node.status() or {}).get("providers", [])
                         if p["name"] == "clipboard"}
        wait_until(lambda: {n.name for n in nodes} <= known(), 10, f"{node} knows them")


@pytest.fixture(scope="module")
def desktops(mesh, hub):
    """Two of them, where only the first one sends by itself. The third node has none."""
    desktops = [Desktop(node) for node in mesh[:2]]
    for desktop in desktops:
        desktop.start()
    mesh[2].run("useradd kai")
    for node in mesh[:3]:
        wait_until(lambda: hub.service(node, "clipboard"), 20, "the node offers the service")
    enable(hub, mesh, *mesh[:3])
    hub.choose(mesh[0], service="clipboard", user="kai", send=True)
    # It connects again by itself
    wait_until(lambda: sends(mesh[0]), 20, "the new setting is in use")
    yield desktops
    for node in mesh[:3]:
        hub.choose(node, enabled=False, service="clipboard")
    for node in mesh[:3]:
        wait_until(lambda: not node.status()["services"], 20, "the service has stopped")
        node.run("pkill -u kai", check=False)


def sends(node):
    return "watching send=true" in node.log().replace("\x1b[0m", "")


def paste(node):
    return node.run("runuser -u kai -- meshy paste", check=False).stdout


def test_a_copy_gets_to_the_other_desktop(desktops, mesh):
    first, second = desktops
    # Until the program is connected, copies are only noted
    def arrives():
        first.copy("ąčę 1")
        return second.paste() == "ąčę 1"
    wait_until(arrives, 20, "the copy is there")
    long = "x" * 100_000
    first.copy(long)
    second.gets(long)
    assert paste(mesh[2]) == long, "it's there without a desktop"
    assert first.paste() == long


def test_the_second_desktop_only_sends_when_asked(desktops, mesh):
    first, second = desktops
    first.copy("before")
    second.gets("before")
    second.copy("private")
    time.sleep(0.5)
    # Our program looked at it, which mustn't end the one that has it
    assert second.paste() == "private"
    assert paste(mesh[2]) == "before"
    assert first.paste() == "before"
    said = second.run("meshy copy").stdout
    assert said == f"sent to {mesh[0]}, {mesh[2]}\n" or said == f"sent to {mesh[2]}, {mesh[0]}\n"
    first.gets("private")
    # What came from another device isn't sent on
    assert second.paste() == "private"


def test_only_text_is_sent(desktops, mesh):
    first, second = desktops
    first.copy("text")
    second.gets("text")
    first.copy("secret", "--type x-kde-passwordManagerHint")
    first.copy("picture", "--type image/png")
    refused = first.run("meshy copy", check=False)
    assert refused.returncode == 1 and "it isn't text" in refused.stderr
    # More than we send, but it has to stay on this desktop
    first.node.run(f"head -c 1500000 /dev/zero | tr '\\0' a | "
                   f"runuser -u kai -- {ENV} wl-copy > /dev/null 2>&1")
    refused = first.run("meshy copy", check=False)
    assert refused.returncode == 1 and "longer than 500 KB" in refused.stderr
    assert len(first.paste()) == 1500000
    assert paste(mesh[2]) == "text"


def test_a_device_without_a_desktop_can_send(desktops, mesh):
    mesh[2].run("printf 'from\nthe server' | runuser -u kai -- meshy copy -")
    for desktop in desktops:
        desktop.gets("from\nthe server")


def test_what_was_missed_comes_after_a_restart(desktops, mesh):
    first, second = desktops
    mesh[1].stop()
    first.copy("missed")
    wait_until(lambda: paste(mesh[2]) == "missed", 10, "the others have it")
    mesh[1].start()
    wait_until(lambda: second.paste() == "missed", 30, f"{second} has it as well")


def test_a_device_can_only_want_copies_when_it_asks(desktops, mesh, hub):
    enable(hub, mesh, mesh[2], receive=False)
    wait_until(lambda: not receives(mesh[0], mesh[2]), 20, "the others know about that")
    said = desktops[0].run("meshy copy 'to one'").stdout
    assert said == f"sent to {mesh[1]}\n"
    assert paste(mesh[2]) == "to one"


def provider(node, other):
    found = node.status()["providers"]
    return next(p for p in found
                if p["name"] == "clipboard" and p["member"]["name"] == other.name)


def receives(node, other):
    node.refresh()
    return provider(node, other)["contact"]["receive"]


def test_nobody_else_can_use_it(desktops, mesh):
    desktops[0].copy("confidential")
    desktops[1].gets("confidential")
    refused = mesh[0].run("useradd eve; runuser -u eve -- meshy paste", check=False)
    assert refused.returncode == 1 and "belongs to another user" in refused.stderr
    # Not even root's own programs on another member, or one that takes part
    to = provider(mesh[3], mesh[0])
    url = f"http://{to['member']['ip']}:{to['contact']['port']}"
    status = "curl -s -o /dev/null -w '%{http_code}'"
    assert mesh[3].run(f"{status} -X POST -H 'meshy-nonce: a' {url}/hello").stdout == "403"
    assert mesh[1].run(f"{status} {url}/clipboard").stdout == "401"
    for node in mesh:
        assert "confidential" not in node.log()


@pytest.fixture(scope="module")
def handset(desktops, phone, mesh, hub):
    """The phone, which takes part as well"""
    wait_until(lambda: hub.service(phone, "clipboard"), 20, "the phone offers the service")
    hub.choose(phone, service="clipboard")
    wait_until(lambda: hub.usage(phone, "clipboard") == "running", 30, "it runs on the phone")
    for node in mesh:
        node.refresh()
        wait_until(lambda: provider(node, phone), 10, f"{node} knows the phone")
    yield phone
    hub.choose(phone, enabled=False, service="clipboard")


SEND = "lt.meshy.app.SendActivity"


def test_a_copy_gets_to_the_phone(desktops, handset):
    handset.run("input keyevent HOME")
    desktops[0].copy("for the phone")
    wait_until(lambda: handset.paste() == "for the phone", 20, "it's there")
    # With the screen off as well
    handset.run("input keyevent SLEEP")
    desktops[0].copy("while it sleeps")
    desktops[1].gets("while it sleeps")
    handset.run("input keyevent WAKEUP && wm dismiss-keyguard")
    wait_until(lambda: handset.paste() == "while it sleeps", 20, "it's there")


def test_the_phone_sends_what_is_shared_or_selected(desktops, handset):
    for action, extra in [("SEND", "TEXT"), ("PROCESS_TEXT", "PROCESS_TEXT")]:
        handset.run(f"am start -n {handset.APP}/{SEND} -a android.intent.action.{action} "
                    f"-t text/plain --es android.intent.extra.{extra} 'from {action}'")
        for desktop in desktops:
            desktop.gets(f"from {action}")


def tap_tile(handset):
    tile = f"{handset.APP}/lt.meshy.app.ClipboardTile"
    handset.run(f"cmd statusbar add-tile {tile}")
    # Android starts it first
    time.sleep(2)
    handset.run(f"cmd statusbar click-tile {tile}")


def test_the_tile_gets_what_the_phone_missed(desktops, handset, mesh):
    handset.run("input keyevent SLEEP")
    time.sleep(1)
    # As in deep sleep, when Android blocks its network
    block = f"OUTPUT -d {handset.ip} -p tcp -j DROP"
    mesh[0].run(f"iptables -I {block}")
    failed = lambda: mesh[0].log().count("a copy didn't get there")
    before = failed()
    desktops[0].copy("missed")
    desktops[1].gets("missed")
    wait_until(lambda: failed() > before, 60, "the sender gives up")
    mesh[0].run(f"iptables -D {block}")
    handset.run("input keyevent WAKEUP && wm dismiss-keyguard")
    # Unlocking doesn't ask for it, as that would cost battery each time
    time.sleep(5)
    assert handset.paste() != "missed"
    tap_tile(handset)
    wait_until(lambda: handset.paste() == "missed", 40, "the tile gets it")


def test_the_tile_gets_what_does_not_come_by_itself(desktops, handset, mesh, hub):
    hub.choose(handset, service="clipboard", receive=False)
    wait_until(lambda: not receives(mesh[0], handset), 30, "the phone only wants to ask now")
    desktops[0].copy("by hand")
    desktops[1].gets("by hand")
    assert handset.paste() != "by hand"
    tap_tile(handset)
    wait_until(lambda: handset.paste() == "by hand", 40, "the tile gets it")

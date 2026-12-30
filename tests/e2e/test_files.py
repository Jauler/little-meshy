"""Sending files from one device to another. See doc/files.md"""

import time

import pytest

from mesh import run, wait_until

FOLDER = "/home/anna/Atsisiuntimai"
MB = 1 << 20


@pytest.fixture(scope="module")
def receiver(mesh, hub):
    """A node that takes files for a user whose folder for downloads has a name of its own"""
    node = mesh[0]
    node.run("useradd -m anna && mkdir ~anna/.config && "
             """echo 'XDG_DOWNLOAD_DIR="$HOME/Atsisiuntimai"' > ~anna/.config/user-dirs.dirs""")
    wait_until(lambda: hub.service(node, "files"), 20, "the node offers the service")
    hub.choose(node, service="files", user="anna")
    wait_until(lambda: hub.usage(node, "files") == "running", 20, "the service runs")
    for other in mesh:
        other.refresh()
        wait_until(lambda: port(other, node), 10, f"{other} knows where it is")
    yield node
    hub.choose(node, enabled=False, service="files")
    wait_until(lambda: not node.status()["services"], 20, "the service has stopped")


@pytest.fixture(scope="module")
def sender(mesh):
    """With a file that takes some seconds to send"""
    mesh[2].run(f"head -c {300 * MB} /dev/urandom > /tmp/large.bin")
    return mesh[2]


def port(node, receiver):
    found = (node.status() or {}).get("providers", [])
    return next((p["contact"]["port"] for p in found
                 if p["name"] == "files" and p["member"]["name"] == receiver.name), None)


def files(receiver):
    return receiver.run(f"ls -A {FOLDER}").stdout.split("\n")[:-1]


def checksum(node, path):
    # The commands of other tests end sooner
    command = ["docker", "exec", node.container, "sha256sum", path]
    return run(*command, timeout=120).stdout.split()[0]


def part(receiver):
    """How much of an unfinished file is there"""
    size = receiver.run(f"stat -c %s {FOLDER}/.*.meshy-part 2>/dev/null", check=False).stdout
    return int(size or 0)


class Sending:
    """`meshy send` in the background, once a part of the large file has arrived"""

    def __init__(self, sender, receiver, name):
        self.sender = sender
        sender.run(f"rm -f /tmp/sent; ln -sf large.bin /tmp/{name}; "
                   f"(meshy send /tmp/{name} {receiver.name} > /tmp/sent 2>&1; "
                   "echo exit $? >> /tmp/sent) > /dev/null 2>&1 &")
        wait_until(lambda: part(receiver) > 10 * MB, 20, "a part has arrived")

    def said(self):
        return self.sender.run("cat /tmp/sent", check=False).stdout

    def ended(self, seconds=90):
        wait_until(lambda: "exit" in self.said(), seconds, "sending ends")
        return self.said()


def test_files_arrive_and_belong_to_the_user(receiver, sender):
    sender.run("mkdir -p /tmp/a && echo one > /tmp/a/ą.txt && echo two > '/tmp/a/b c.txt'")
    said = sender.run(f"meshy send /tmp/a/ą.txt '/tmp/a/b c.txt' {receiver.name}").stdout
    assert said == f"ą.txt was sent to {receiver.name}\nb c.txt was sent to {receiver.name}\n"
    sender.run(f"meshy send /tmp/a/ą.txt {receiver.name}")
    assert files(receiver) == ["b c.txt", "ą (1).txt", "ą.txt"]
    assert receiver.run(f"cat '{FOLDER}/b c.txt' '{FOLDER}/ą (1).txt'").stdout == "two\none\n"
    owners = receiver.run(f"stat -c '%U %G %a' {FOLDER} {FOLDER}/*").stdout.split("\n")[:-1]
    assert owners == ["anna anna 755"] + ["anna anna 644"] * 3


def test_a_link_does_not_give_the_rights_of_root(receiver, sender, hub):
    """Whoever owns the folder could otherwise put files anywhere"""
    receiver.run("ln -s /etc/cron.d ~anna/link && chown -h anna ~anna/link")
    hub.choose(receiver, service="files", user="anna", folder="/home/anna/link")
    wait_until(lambda: hub.usage(receiver, "files") == "refused", 20, "it's refused")
    assert "ermission denied" in hub.service(receiver, "files")["usage"]["problem"]
    assert "meshy" not in receiver.run("ls -A /etc/cron.d").stdout
    hub.choose(receiver, service="files", user="anna")
    wait_until(lambda: hub.usage(receiver, "files") == "running", 20, "all is well again")


def test_mistakes_are_explained(receiver, sender, mesh):
    assert sender.run("meshy send").stdout == f"these take files: {receiver.name}\n"
    for arguments, problem in [
        (f"/tmp/none {receiver.name}", "/tmp/none: No such file"),
        (f"/tmp {receiver.name}", "folders can't be sent yet"),
        (f"/tmp/large.bin {mesh[1].name}", f"{mesh[1].name} doesn't take files"),
        ("/tmp/large.bin nobody", "there is no device nobody"),
        ("/tmp/large.bin", "say what to send"),
    ]:
        result = sender.run(f"meshy send {arguments}", check=False)
        assert result.returncode == 1 and problem in result.stderr, result


def test_a_broken_connection_is_continued(receiver, sender):
    sending = Sending(sender, receiver, "broken.bin")
    # The kernel ends the connection, and no new one works for a while
    rule = (f"OUTPUT -o meshy0 -p tcp --dport {port(sender, receiver)} "
            "-j REJECT --reject-with tcp-reset")
    sender.run(f"iptables -I {rule}")
    try:
        wait_until(lambda: f"waiting for {receiver.name}" in sending.said(), 20, "it says so")
        there = part(receiver)
        assert 10 * MB < there < 300 * MB, "it broke in the middle"
    finally:
        sender.run(f"iptables -D {rule}")
    assert f"broken.bin was sent to {receiver.name}\nexit 0" in sending.ended()
    assert checksum(receiver, f"{FOLDER}/broken.bin") == checksum(sender, "/tmp/large.bin")
    # It went on from there instead of starting again
    lines = [l for l in receiver.log().split("\n") if f"length={300 * MB}" in l and "from=" in l]
    assert f"from={there} " in lines[-1], lines


def test_a_transfer_survives_a_change_of_the_path(receiver, sender):
    """As when a phone leaves the Wi-Fi: the addresses inside of the mesh stay the same"""
    wait_until(lambda: sender.link(receiver) == "direct", 60, "a direct path")
    sending = Sending(sender, receiver, "path.bin")
    # Only the relay is left, which uses TCP
    sender.run("iptables -I INPUT -i eth0 -p udp -j DROP && "
               "iptables -I OUTPUT -o eth0 -p udp -j DROP")
    try:
        assert part(receiver) < 300 * MB, "it was still sending"
        assert "path.bin was sent" in sending.ended(200)
        assert sender.link(receiver) == "relay"
    finally:
        sender.run("iptables -D INPUT -i eth0 -p udp -j DROP; "
                   "iptables -D OUTPUT -o eth0 -p udp -j DROP")
    assert "waiting" not in sending.said(), "the connection never broke"
    assert checksum(receiver, f"{FOLDER}/path.bin") == checksum(sender, "/tmp/large.bin")
    wait_until(lambda: sender.link(receiver) == "direct", 60, "a direct path again")


def test_stopping_removes_the_unfinished_file(receiver, sender):
    before = files(receiver)
    sending = Sending(sender, receiver, "stopped.bin")
    sender.kill("meshy", "INT")
    said = sending.ended(10)
    assert "stopped" in said and "exit 1" in said
    wait_until(lambda: files(receiver) == before, 5, "nothing of it is left")


def test_changing_the_folder_does_not_disturb_a_transfer(receiver, sender, hub):
    sending = Sending(sender, receiver, "moved.bin")
    hub.choose(receiver, service="files", user="anna", folder="/home/anna/other")
    wait_until(lambda: receiver.run("ls -d ~anna/other", check=False).returncode == 0, 20, "it's used")
    assert "moved.bin was sent" in sending.ended()
    assert checksum(receiver, f"{FOLDER}/moved.bin") == checksum(sender, "/tmp/large.bin")
    sender.run(f"meshy send /tmp/a/ą.txt {receiver.name}")
    assert receiver.run("cat ~anna/other/ą.txt").stdout == "one\n"
    hub.choose(receiver, service="files", user="anna")
    wait_until(lambda: hub.usage(receiver, "files") == "running", 20, "all is as before")


def test_another_program_that_knows_the_protocol_works(receiver, sender):
    sender.run(f"""python3 -c '
from tusclient.client import TusClient
client = TusClient("http://{receiver.ip}:{port(sender, receiver)}/files/")
client.uploader("/tmp/large.bin", metadata={{"filename": "tus.bin"}}, chunk_size=50000000).upload()
'""")
    assert checksum(receiver, f"{FOLDER}/tus.bin") == checksum(sender, "/tmp/large.bin")


def test_the_page_shows_how_many_have_arrived(receiver, hub):
    time.sleep(1)
    receiver.refresh()
    wait_until(lambda: hub.service(receiver, "files")["status"] == "8 received", 10, "it does")


DOWNLOADS = "/sdcard/Download"


@pytest.fixture(scope="module")
def taking_phone(phone, hub, mesh):
    """The phone takes files too"""
    wait_until(lambda: hub.service(phone, "files"), 20, "the phone offers the service")
    hub.choose(phone, service="files")
    phone.refresh()
    wait_until(lambda: hub.usage(phone, "files") == "running", 20, "the service runs")
    mesh[2].refresh()
    wait_until(lambda: port(mesh[2], phone), 10, "the sender knows where it is")
    yield phone
    hub.choose(phone, enabled=False, service="files")


def notifications(phone):
    """The titles and texts of ours"""
    dumped = phone.run("dumpsys notification --noredact").stdout
    ours = [part for part in dumped.split("NotificationRecord(")[1:] if f"pkg={phone.APP}" in part]
    lines = [line.strip() for part in ours for line in part.split("\n")]
    return [line for line in lines if line.startswith(("android.title=", "android.text="))]


def told(phone, text):
    wait_until(lambda: any(text in line for line in notifications(phone)), 20, f"it tells {text}")


def share(phone, device, *arguments):
    """As if another app did it, up to the choice of the device"""
    phone.run(f"am start -a android.intent.action.SEND -n {phone.APP}/lt.meshy.app.ShareActivity "
              + " ".join(arguments))
    choose(phone, device)


def choose(phone, device):
    wait_until(lambda: phone.says("device_name", device.name), 30, "the devices are listed")
    phone.tap("device_name")


def media(phone, name, size):
    """A file of another app, and its address"""
    phone.run(f"head -c {size} /dev/urandom > {DOWNLOADS}/{name}")
    query = ("content query --uri content://media/external/file --projection _id "
             f"--where \"_display_name='{name}'\"")
    found = lambda: "_id=" in phone.run(query, check=False).stdout
    wait_until(found, 20, "Android knows the file")
    return "content://media/external/file/" + phone.run(query).stdout.strip().split("_id=")[1]


def test_the_phone_receives_files(taking_phone, sender):
    phone = taking_phone
    sender.run("mkdir -p /tmp/p && echo one > '/tmp/p/a b.txt' && head -c 30000000 /tmp/large.bin > /tmp/p/x.mkv")
    for _ in range(2):
        sender.run(f"meshy send '/tmp/p/a b.txt' {phone.name}")
    assert phone.run(f"cat '{DOWNLOADS}/a b.txt' '{DOWNLOADS}/a b (1).txt'").stdout == "one\none\n"
    told(phone, f"A file from {sender.name}")
    sender.run(f"meshy send /tmp/p/x.mkv '/tmp/p/a b.txt' {phone.name}")
    told(phone, f"2 files from {sender.name}")
    there = phone.run(f"sha256sum {DOWNLOADS}/x.mkv").stdout.split()[0]
    assert there == checksum(sender, "/tmp/p/x.mkv")


def test_nothing_is_left_when_sending_to_the_phone_stops(taking_phone, sender):
    phone = taking_phone
    unfinished = lambda: phone.run(f"ls -A {DOWNLOADS}").stdout.count(".pending-")
    sender.run(f"(meshy send /tmp/large.bin {phone.name}; true) > /dev/null 2>&1 &")
    wait_until(unfinished, 20, "a part has arrived")
    sender.kill("meshy", "INT")
    wait_until(lambda: not unfinished(), 10, "it's gone")


def test_a_file_shared_on_the_phone_arrives(receiver, phone):
    file = media(phone, "photo.jpg", 20 * MB)
    share(phone, receiver, "-t image/jpeg --grant-read-uri-permission",
          f"-d {file} --eu android.intent.extra.STREAM {file}")
    told(phone, f"Sent to {receiver.name}")
    there = phone.run(f"sha256sum {DOWNLOADS}/photo.jpg").stdout.split()[0]
    assert checksum(receiver, f"{FOLDER}/photo.jpg") == there


def test_cancelling_in_the_notification(receiver, phone):
    file = media(phone, "film.bin", 600 * MB)
    before = files(receiver)
    share(phone, receiver, "-t video/mp4 --grant-read-uri-permission",
          f"-d {file} --eu android.intent.extra.STREAM {file}")
    try:
        wait_until(lambda: part(receiver) > 10 * MB, 20, "a part has arrived")
        phone.app("cancel")
        wait_until(lambda: files(receiver) == before, 10, "nothing of it is left")
        wait_until(lambda: "film.bin" not in str(notifications(phone)), 10, "the notification too")
    finally:
        phone.run(f"rm {DOWNLOADS}/film.bin")


def test_a_shared_text_and_several_files_arrive(receiver, phone):
    share(phone, receiver, "-t text/plain --es android.intent.extra.TEXT https://example.org/a")
    text = lambda: receiver.run(f"cat {FOLDER}/Text*.txt", check=False).stdout
    wait_until(lambda: text() == "https://example.org/a", 20, "the text arrives")
    phone.app("share")
    choose(phone, receiver)
    both = lambda: receiver.run(f"cat {FOLDER}/one.txt {FOLDER}/two.txt", check=False).stdout
    wait_until(lambda: both() == "one.txttwo.txt", 20, "both files arrive")
    told(phone, "2 files")


def test_sharing_turns_little_meshy_on(receiver, phone):
    phone.stop()
    phone.run(f"am start -a android.intent.action.SEND -n {phone.APP}/lt.meshy.app.ShareActivity "
              "-t text/plain --es android.intent.extra.TEXT later")
    phone.shows("share_text", "little-meshy is off")
    phone.tap("share_action")
    choose(phone, receiver)
    text = lambda: receiver.run(f"cat {FOLDER}/Text*.txt", check=False).stdout
    wait_until(lambda: "later" in text(), 30, "the text arrives")


def test_the_screen_never_shares_our_own_files(phone):
    """Another app could ask for the path of our key"""
    phone.run(f"am start -a android.intent.action.SEND -n {phone.APP}/lt.meshy.app.ShareActivity "
              f"-t text/plain --eu android.intent.extra.STREAM file:///data/data/{phone.APP}/files/key")
    wait_until(lambda: "nothing to send" in phone.log(), 10, "it's refused")

import shutil
import subprocess
from datetime import datetime, timezone

import pytest

from mesh import HERE, LOGS, Hub, Node, Phone, compose, one_by_one, save_logs

NAMES = ["kernel1", "kernel2", "neptun1", "neptun2"]


@pytest.fixture(scope="session")
def containers(request):
    subprocess.run([HERE / "../../dev", "run", "cargo", "build", "--locked", "-qp", "meshyd",
                    "-p", "meshy-hub"], check=True)
    # The phone boots while the Linux tests run
    android = ["--profile", "android"] if request.config.getoption("--android") else []
    compose(*android, "up", "--build", "--detach", "--quiet-pull")
    yield
    save_logs()
    if not request.config.getoption("--keep"):
        compose(*android, "down", "--volumes")


@pytest.fixture(scope="session")
def hub(containers):
    hub = Hub("hub")
    hub.start()
    hub.start_dns()
    hub.set()
    return hub


@pytest.fixture(scope="session")
def mesh(hub):
    """All nodes, running. Tests leave them like this for the next one."""
    nodes = [Node(name) for name in NAMES]
    for node in nodes:
        node.start_resolved()
        node.start()
        node.join(hub)
    for node in one_by_one(nodes):
        node.refresh()
    return nodes


@pytest.fixture(scope="session")
def phone(mesh, hub, request):
    """Joins while the other nodes are running"""
    if not request.config.getoption("--android"):
        pytest.skip("needs --android")
    phone = Phone("phone")
    phone.boot()
    phone.join(hub)
    for node in one_by_one(mesh):
        node.refresh()
    phone.start()
    return phone


def pytest_addoption(parser):
    parser.addoption("--android", action="store_true", help="add an emulated phone")
    parser.addoption("--keep", action="store_true", help="leave the containers running")


def pytest_sessionstart():
    shutil.rmtree(LOGS, ignore_errors=True)
    LOGS.mkdir()


def pytest_runtest_logreport(report):
    """Shows which part of the logs belongs to which test"""
    ended = datetime.now(timezone.utc).isoformat(timespec="milliseconds")
    with open(LOGS / "tests.log", "a") as file:
        file.write(f"{ended} {report.outcome} {report.when} of {report.nodeid}, "
                   f"took {report.duration:.1f} s\n")
        if report.failed:
            file.write(f"{report.longreprtext}\n")


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    """Adds the daemons' logs to failures"""
    outcome = yield
    report = outcome.get_result()
    nodes = item.funcargs.get("mesh")
    if report.failed and nodes:
        phone = item.funcargs.get("phone")
        for node in [Hub("hub"), *nodes, *([phone] if phone else [])]:
            tail = "\n".join(node.log().splitlines()[-60:])
            report.sections.append((f"log of {node}", tail))

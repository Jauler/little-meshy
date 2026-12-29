import subprocess

import pytest

from mesh import HERE, Hub, Node, Phone, compose, one_by_one

NAMES = ["kernel1", "kernel2", "neptun1", "neptun2"]


@pytest.fixture(scope="session")
def containers(request):
    subprocess.run([HERE / "../../dev", "run", "cargo", "build", "--locked", "-qp", "meshyd",
                    "-p", "meshy-hub"], check=True)
    # The phone boots while the Linux tests run
    android = ["--profile", "android"] if request.config.getoption("--android") else []
    compose(*android, "up", "--build", "--detach", "--quiet-pull")
    yield
    if not request.config.getoption("--keep"):
        compose(*android, "down", "--volumes")


@pytest.fixture(scope="session")
def hub(containers):
    hub = Hub("hub")
    hub.start()
    hub.set()
    return hub


@pytest.fixture(scope="session")
def mesh(hub):
    """All nodes, running. Tests leave them like this for the next one."""
    nodes = [Node(name) for name in NAMES]
    for node in nodes:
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

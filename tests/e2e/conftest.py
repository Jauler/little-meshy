import subprocess

import pytest

from mesh import HERE, Network, Node, Phone, compose

NAMES = ["kernel1", "kernel2", "neptun1", "neptun2"]


@pytest.fixture(scope="session")
def etc(tmp_path_factory):
    folder = tmp_path_factory.mktemp("etc")
    folder.chmod(0o755)
    return folder


@pytest.fixture(scope="session")
def containers(etc, request):
    subprocess.run([HERE / "../../dev", "run", "cargo", "build", "--locked", "-qp", "meshyd"],
                   check=True)
    # The phone boots while the Linux tests run
    android = ["--profile", "android"] if request.config.getoption("--android") else []
    compose(etc, *android, "up", "--detach", "--quiet-pull")
    yield
    if not request.config.getoption("--keep"):
        compose(etc, *android, "down", "--volumes")


@pytest.fixture(scope="session")
def network(etc, containers):
    return Network(etc)


@pytest.fixture(scope="session")
def mesh(network):
    """All nodes, running. Tests leave them like this for the next one."""
    nodes = [Node(name, f"100.64.1.{n}") for n, name in enumerate(NAMES, 1)]
    for node in nodes:
        node.init()
    network.write(nodes)
    for node in nodes:
        node.start()
    return nodes


@pytest.fixture(scope="session")
def phone(mesh, network, request):
    """Added to the network while the other nodes are running"""
    if not request.config.getoption("--android"):
        pytest.skip("needs --android")
    phone = Phone("phone", "100.64.1.9")
    phone.boot()
    phone.init()
    network.write([*mesh, phone])
    for node in mesh:
        node.run("meshy reload")
    phone.import_network()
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
        for node in [*nodes, *([phone] if phone else [])]:
            tail = "\n".join(node.log().splitlines()[-60:])
            report.sections.append((f"log of {node}", tail))

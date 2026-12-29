import subprocess

import pytest

from mesh import HERE, Network, Node, compose, run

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
    compose(etc, "up", "--detach", "--quiet-pull")
    yield
    if not request.config.getoption("--keep"):
        compose(etc, "down", "--volumes")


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


def pytest_addoption(parser):
    parser.addoption("--keep", action="store_true", help="leave the containers running")


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    """Adds the daemons' logs to failures"""
    outcome = yield
    report = outcome.get_result()
    nodes = item.funcargs.get("mesh")
    if report.failed and nodes:
        for node in nodes:
            tail = "\n".join(node.log().splitlines()[-60:])
            report.sections.append((f"log of {node}", tail))

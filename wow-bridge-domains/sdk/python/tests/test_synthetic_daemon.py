from __future__ import annotations

import subprocess
import sys
import time
from pathlib import Path

import pytest

from wow_domains import WowDomainsClient, interactive_session

ROOT = Path(__file__).resolve().parents[3]
DAEMON = ROOT / "daemon" / "target" / "release" / (
    "wow-domains-daemon.exe" if sys.platform == "win32" else "wow-domains-daemon"
)


def wait_for(predicate, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() >= deadline:
            pytest.fail("Condition not reached on the synthetic domains daemon")
        time.sleep(0.02)


@pytest.fixture(scope="module")
def daemon_discovery(tmp_path_factory: pytest.TempPathFactory) -> Path:
    if not DAEMON.is_file():
        pytest.skip("Build the release wow-domains-daemon binary to run the synthetic IPC tests")
    work = tmp_path_factory.mktemp("domains-daemon")
    discovery = work / "daemon.json"
    log_path = work / "daemon.log"
    with log_path.open("wb") as log:
        proc = subprocess.Popen(
            [str(DAEMON), "--no-tray", "--synthetic", "--port", "0", "--discovery-file", str(discovery)],
            stdout=log, stderr=subprocess.STDOUT,
        )
        try:
            wait_for(lambda: discovery.is_file() or proc.poll() is not None)
            assert proc.poll() is None, log_path.read_text(encoding="utf-8", errors="replace")
            yield discovery
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)


def test_synthetic_daemon_accepts_dual_layer_connections(daemon_discovery: Path) -> None:
    def clients(client: WowDomainsClient) -> dict:
        return {entry["client_name"]: entry for entry in client.core.registry.external_clients}

    with WowDomainsClient(client_name="wp3-mixed", domains=["core"], low_level=True,
                          discovery_path=daemon_discovery) as mixed:
        assert mixed.bridge.ping() >= 0
        wait_for(lambda: bool(mixed.bridge.manifest()))
        with WowDomainsClient(client_name="wp3-pure", domains=["core"], role="overlay",
                              discovery_path=daemon_discovery) as pure:
            wait_for(lambda: set(clients(pure)) == set(clients(mixed)) == {"wp3-mixed", "wp3-pure"})
            assert clients(pure)["wp3-pure"]["role"] == "overlay"
            assert pure.bridge.ping() >= 0
            assert not pure.bridge.manifest() and not pure.bridge.glyph_available
            with interactive_session(pure):
                wait_for(lambda: mixed.core.registry.write_lock["interactive_refs"] == 1)
                echoed = mixed.bridge.app("demo").query("ping", "wp3-synthetic")
                assert echoed.ok and echoed.data["echo"] == "wp3-synthetic"
                assert mixed.info()["uplink_mode"] == "interactive"
            wait_for(lambda: mixed.core.registry.write_lock["interactive_refs"] == 0)
            assert mixed.info()["uplink_mode"] == "readonly"
            assert pure.get("core", "external_clients", "state").from_cache
        wait_for(lambda: set(clients(mixed)) == {"wp3-mixed"})


@pytest.mark.parametrize(("args", "success"), [
    (["--duration", "0"], "Layer 1 ping="),
    (["--test-errors"], "CACHE_MISS maps to DomainCallError"),
])
def test_verify_live_can_target_the_synthetic_daemon(daemon_discovery: Path, args: list[str], success: str) -> None:
    proc = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "verify_live.py"), "--discovery", str(daemon_discovery), *args],
        capture_output=True, text=True, timeout=10,
    )
    assert proc.returncode == 0, (proc.stdout, proc.stderr)
    assert success in proc.stdout

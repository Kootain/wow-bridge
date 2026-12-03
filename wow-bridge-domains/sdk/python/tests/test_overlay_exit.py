"""Regression coverage for process exit with a native Qt loop and blocked RPC."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys

import pytest


pytest.importorskip("PySide6")


@pytest.mark.parametrize(
    ("case", "returncode"),
    [("close_idle", 0), ("close_active", 0), ("interrupt_active", 130)],
)
def test_overlay_process_exits(case: str, returncode: int) -> None:
    path = Path(__file__).resolve()
    workspace = path.parents[4]
    env = {
        **os.environ,
        "QT_QPA_PLATFORM": "offscreen",
        "PYTHONPATH": os.pathsep.join((
            str(path.parent.parent / "src"),
            str(workspace / "wow-bridge" / "sdk" / "python" / "src"),
            os.environ.get("PYTHONPATH", ""),
        )),
    }
    try:
        proc = subprocess.run(
            [sys.executable, str(path), case], env=env, capture_output=True, text=True, timeout=8,
        )
    except subprocess.TimeoutExpired as exc:
        pytest.fail(
            f"Overlay process stayed alive after {case}. stdout={exc.stdout!r} stderr={exc.stderr!r}",
            pytrace=False,
        )

    assert proc.returncode == returncode, (proc.stdout, proc.stderr)
    expected = ["bridge-closed", "main-returned"]
    if case != "close_idle":
        expected[:0] = ["session:acquire_interactive", "rpc-started"]
    assert proc.stdout.splitlines() == expected, proc.stderr


def _run_overlay_child(case: str) -> int:
    import signal
    from threading import Event, Thread

    from PySide6.QtCore import QTimer
    from PySide6.QtWidgets import QPushButton
    from helpers import FakeExtBridgeClient
    from wow_bridge.types import DaemonStatus

    from wow_domains import client
    from wow_domains.tools import overlay

    rpc_started = Event()
    never_complete = Event()

    class Bridge(FakeExtBridgeClient):
        def __init__(self, **kwargs):
            assert kwargs["client_name"] == "domain-inspector"
            assert kwargs["include_status"]
            assert not any(kwargs[f"include_{flag}"] for flag in ("state", "events", "streams", "glyph", "aux_roi"))
            super().__init__(
                include_state=kwargs["include_state"], include_events=kwargs["include_events"],
                include_streams=kwargs["include_streams"], include_glyph=kwargs["include_glyph"],
            )
            self.connected = False
            self.set_hub(loaded_domains=["auction"], active_caps=["auction.read"])
            self.set_state("domain.auction", "status", {"open": True, "implemented": True})
            self.app("domain.auction").call_stream = self.blocked_call_stream

        def status(self):
            return DaemonStatus(lock_state="locked", foreground_ok=True, uplink_mode="readonly")

        def ext_request(self, channel, payload=None, **kwargs):
            if channel == "domain.session" and payload["op"] == "acquire_interactive":
                print("session:acquire_interactive", flush=True)
            return super().ext_request(channel, payload, **kwargs)

        def close(self):
            assert self.recorded_ext_requests[:2] == [
                ("domain.session", {"op": "register", "role": "overlay"}),
                ("domain.subscribe", {"domains": ["*"], "include_events": True, "push_min_interval_ms": 50}),
            ]
            super().close()
            print("bridge-closed", flush=True)

        def blocked_call_stream(self, *args, **kwargs):
            print("rpc-started", flush=True)
            rpc_started.set()
            never_complete.wait()
            return iter(())

    class Foreground:
        def observe(self, _foreground_ok):
            pass

        def is_foreground(self):
            return True

        def restore(self, _overlay_hwnd):
            pass

    class Window(overlay.DomainOverlayWindow):
        def show(self):
            super().show()
            close_button = self.findChild(QPushButton, "closeBtn")
            if case == "close_idle":
                QTimer.singleShot(0, close_button.click)
                return

            poll = QTimer(self)

            def exit_while_blocked():
                if not rpc_started.is_set():
                    return
                poll.stop()
                if case == "close_active":
                    close_button.click()
                else:
                    Thread(target=signal.raise_signal, args=(signal.SIGINT,), daemon=True).start()

            poll.timeout.connect(exit_while_blocked)
            poll.start(5)
            QTimer.singleShot(0, lambda: self._submit_auction_query("scan_commodity", {"item_id": 2447}))

    client.WowBridgeClient = Bridge
    overlay.WowForeground = Foreground
    overlay.DomainOverlayWindow = Window
    status = overlay.main(["--tab", "auction"])
    print("main-returned", flush=True)
    return status


if __name__ == "__main__":
    raise SystemExit(_run_overlay_child(sys.argv[1]))

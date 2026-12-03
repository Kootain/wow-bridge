"""In-process Mock TCP + MessagePack Daemon for deterministic SDK & CLI testing."""

from __future__ import annotations

import json
import os
import secrets
import socket
import threading
from pathlib import Path
from typing import Any, Callable

from wow_bridge.ipc import read_ipc_frame_sync, write_ipc_frame_sync


class MockDaemon:
    """Implements the exact `docs/IPC_SPEC.md` wire protocol for tests."""

    def __init__(self, discovery_path: Path) -> None:
        self.discovery_path = discovery_path
        self.token = secrets.token_hex(16)
        self._srv: socket.socket | None = None
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._clients: list[socket.socket] = []
        self._lock = threading.Lock()
        self.received_hellos: list[dict[str, Any]] = []
        self.received_controls: list[str] = []
        self.received_subscribes: list[dict[str, Any]] = []
        self.query_handler: Callable[[socket.socket, dict[str, Any]], None] | None = None
        self.call_handler: Callable[[socket.socket, dict[str, Any]], None] | None = None
        self.press_key_handler: Callable[[socket.socket, dict[str, Any]], None] | None = None
        self.ext_handler: Callable[[socket.socket, dict[str, Any]], None] | None = None
        self.received_keys: list[dict[str, Any]] = []
        self.status_payload: dict[str, Any] = {
            "lock_state": "locked",
            "uplink_mode": "interactive",
            "foreground_ok": True,
            "fps": 60.0,
            "crc_pass_rate": 0.999,
            "kbps": 12.5,
            "frames_dropped": 0,
            "connected_clients": 1,
            "active_lanes": [
                {"lane_id": 0, "lane_type": "fast", "cols": 20, "rows": 4, "cell_px": 4, "levels": 4},
                {"lane_id": 1, "lane_type": "data", "cols": 48, "rows": 16, "cell_px": 4, "levels": 4},
            ],
            "last_error": None,
        }

    def start(self) -> None:
        self._stop.clear()
        self.token = secrets.token_hex(16)
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(("127.0.0.1", 0))
        srv.listen(16)
        srv.settimeout(0.1)
        self._srv = srv
        host, port = srv.getsockname()
        self.endpoint = f"{host}:{port}"

        self.discovery_path.parent.mkdir(parents=True, exist_ok=True)
        self.discovery_path.write_text(
            json.dumps(
                {
                    "pid": os.getpid(),
                    "version": "0.1.0-mock",
                    "endpoint": self.endpoint,
                    "token": self.token,
                    "started_at_unix": 1764583200,
                }
            ),
            encoding="utf-8",
        )
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        with self._lock:
            clients = list(self._clients)
            self._clients.clear()
        for c in clients:
            try:
                c.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                c.close()
            except OSError:
                pass
        if self._srv is not None:
            try:
                self._srv.close()
            except OSError:
                pass
            self._srv = None
        if self._thread is not None:
            self._thread.join(timeout=2.0)
            self._thread = None

    def broadcast(self, msg: dict[str, Any]) -> None:
        with self._lock:
            clients = list(self._clients)
        for c in clients:
            try:
                write_ipc_frame_sync(c, msg)
            except Exception:
                pass

    def _accept_loop(self) -> None:
        assert self._srv is not None
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            threading.Thread(target=self._handle_client, args=(conn,), daemon=True).start()

    def _handle_client(self, conn: socket.socket) -> None:
        try:
            hello = read_ipc_frame_sync(conn)
            if isinstance(hello, dict):
                self.received_hellos.append(hello)
            if not hello or hello.get("type") != "hello" or hello.get("token") != self.token:
                write_ipc_frame_sync(
                    conn,
                    {
                        "type": "hello_ack",
                        "ok": False,
                        "daemon_version": "0.1.0-mock",
                        "error": "invalid token",
                        "status": None,
                    },
                )
                return
            write_ipc_frame_sync(
                conn,
                {
                    "type": "hello_ack",
                    "ok": True,
                    "daemon_version": "0.1.0-mock",
                    "error": None,
                    "status": self.status_payload,
                },
            )
            with self._lock:
                self._clients.append(conn)

            while not self._stop.is_set():
                msg = read_ipc_frame_sync(conn)
                if msg is None:
                    break
                mtype = msg.get("type")
                if mtype == "ping":
                    write_ipc_frame_sync(conn, {"type": "pong", "seq": msg["seq"]})
                elif mtype == "subscribe":
                    self.received_subscribes.append(msg)
                elif mtype == "control":
                    self.received_controls.append(str(msg["action"]))
                elif mtype == "query" and self.query_handler:
                    self.query_handler(conn, msg)
                elif mtype == "call" and self.call_handler:
                    self.call_handler(conn, msg)
                elif mtype == "ext" and self.ext_handler:
                    self.ext_handler(conn, msg)
                elif mtype == "press_key":
                    self.received_keys.append(msg)
                    if self.press_key_handler:
                        self.press_key_handler(conn, msg)
                    else:
                        write_ipc_frame_sync(
                            conn,
                            {
                                "type": "press_key_result",
                                "client_req_id": msg["client_req_id"],
                                "status": "ok",
                                "error": None,
                                "rtt_ms": 38.0,
                            },
                        )
        except Exception:
            pass
        finally:
            with self._lock:
                if conn in self._clients:
                    self._clients.remove(conn)
            try:
                conn.close()
            except OSError:
                pass

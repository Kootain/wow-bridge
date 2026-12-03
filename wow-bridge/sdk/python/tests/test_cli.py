"""CLI unit tests against MockDaemon."""

from __future__ import annotations

import json
from pathlib import Path

from mock_daemon import MockDaemon
from wow_bridge import cli, minipack
from wow_bridge.ipc import write_ipc_frame_sync


def test_cli_status_query_call_control(tmp_path: Path, capsys) -> None:
    disc = tmp_path / "daemon.json"
    daemon = MockDaemon(disc)

    def handle_query(conn, req):
        write_ipc_frame_sync(
            conn,
            {
                "type": "query_result",
                "client_req_id": req["client_req_id"],
                "results": [
                    {
                        "ns": "wow.kit",
                        "method": "bag.free",
                        "status": "ok",
                        "codec": "minipack",
                        "payload": minipack.encode({"free": 31}),
                        "error": None,
                    }
                ],
                "rtt_ms": 10.0,
                "retries": 0,
            },
        )

    daemon.query_handler = handle_query
    daemon.start()
    try:
        rc = cli.main(["--discovery", str(disc), "status"])
        assert rc == 0
        out = capsys.readouterr().out
        assert "Lock State" in out and "locked" in out and "60.0 FPS" in out

        rc_q = cli.main(["--discovery", str(disc), "query", "wow.kit", "bag.free"])
        assert rc_q == 0
        parsed = json.loads(capsys.readouterr().out)
        assert parsed["status"] == "ok" and parsed["data"] == {"free": 31}

        rc_c = cli.main(["--discovery", str(disc), "control", "relocate"])
        assert rc_c == 0
        assert "relocate" in daemon.received_controls

        rc_s = cli.main(["--discovery", str(disc), "stats"])
        assert rc_s == 0
        stats_out = capsys.readouterr().out
        assert "Channel Observability" in stats_out and "Glyph Canvas" in stats_out

        rc_g = cli.main(["--discovery", str(disc), "glyph", "--json"])
        assert rc_g == 0
        glyph_parsed = json.loads(capsys.readouterr().out)
        assert "available" in glyph_parsed and "modules" in glyph_parsed

        rc_k = cli.main(["--discovery", str(disc), "key", "1", "--mod", "shift", "--hold-ms", "40"])
        assert rc_k == 0
        key_parsed = json.loads(capsys.readouterr().out)
        assert key_parsed["status"] == "ok"
        assert daemon.received_keys[-1]["key"] == "1"
        assert daemon.received_keys[-1]["modifiers"] == ["shift"]
        assert daemon.received_keys[-1]["hold_ms"] == 40
    finally:
        daemon.stop()

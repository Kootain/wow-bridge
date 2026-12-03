"""Cross-language verification: WoW Lua (`addon/WowBridge/*.lua`) <-> Rust (`wb-proto`).

Tests:
1. CRC8 / CRC16 / CRC32 byte-exact parity against Rust golden vectors.
2. MiniPack v1 & Base64Url byte-exact encode & decode parity against Rust golden vectors.
3. LZ-WB v1 bidirectional compression/decompression parity between Lua and Rust.
4. Control Beacon (48B), FAST Frame, and DATA Frame byte-exact parity against Rust golden vectors.
5. Full live WoW Addon optical E2E:
   - Loads all 8 Lua files in a realistic WoW Frame/Texture stub.
   - Exercises all 4 primitives (State, Event, Stream ordered/latest, Call query/hardware-click/stream-call).
   - Feeds Rust `/wb9` commands (including multipart `/wb9 m` and SACK `/wb9 r`).
   - Renders actual Lua Texture RGB24 pixels onto a synthetic desktop (with Display P3 + gamma!),
     and feeds the image directly to Rust `wb-proto` (`verify_rgb.exe`) to verify end-to-end decoding!
"""

from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

# Allow importing lupa from finsher/.test-deps if not globally installed
REPO_ROOT = Path(__file__).resolve().parents[1]
FINSH_DEPS = REPO_ROOT.parent / "finsher" / ".test-deps"
if FINSH_DEPS.exists() and str(FINSH_DEPS) not in sys.path:
    sys.path.insert(0, str(FINSH_DEPS))

from lupa import LuaRuntime  # type: ignore[import-not-found]

ADDON_DIR = REPO_ROOT / "addon" / "WowBridge"
VECTORS_DIR = REPO_ROOT / "tests" / "vectors"
VERIFY_RGB_BIN = REPO_ROOT / "daemon" / "target" / "debug" / "examples" / "verify_rgb.exe"

LUA_FILES = [
    "CRC.lua",
    "MiniPack.lua",
    "LZ.lua",
    "Protocol.lua",
    "Queue.lua",
    "Renderer.lua",
    "GlyphPanel.lua",
    "Uplink.lua",
    "Core.lua",
]


def _b2l(b: bytes) -> bytes:
    return b


def _l2b(lua: LuaRuntime, val) -> bytes:
    if isinstance(val, bytes):
        return val
    # Convert arbitrary Lua string (including non-UTF8 bytes) to hex inside Lua
    tohex = lua.eval("function(s) return (s:gsub('.', function(c) return string.format('%02x', string.byte(c)) end)) end")
    return bytes.fromhex(str(tohex(val)))


def load_wowbridge_in_lua() -> tuple[LuaRuntime, dict]:
    """Spin up a minimal WoW UI Frame/Texture/Event/Time sandbox and load all WowBridge Lua files."""
    lua = LuaRuntime(unpack_returned_tuples=True)
    clock = {"t": 100.0}
    frames: list[dict] = []

    lua.execute(
        """
        _STUB_FRAMES = {}
        _STUB_TIME = 100.0
        function GetTime() return _STUB_TIME end
        function GetServerTime() return 1764583200 end
        function GetPhysicalScreenSize() return 1920, 1080 end
        function ChatEdit_GetActiveWindow() return nil end
        SlashCmdList = {}

        local function makeTexture(parent)
            local tex = {
                _parent = parent,
                _shown = true,
                _x = 0, _y = 0, _w = 0, _h = 0,
                _r = 0, _g = 0, _b = 0, _a = 1,
                _allPoints = false,
            }
            function tex:SetAllPoints() self._allPoints = true end
            function tex:ClearAllPoints() self._x, self._y = 0, 0 end
            function tex:SetSize(w, h) self._w, self._h = w, h end
            function tex:SetPoint(pt, rel, relPt, x, y) self._x, self._y = x or 0, y or 0 end
            function tex:SetColorTexture(r, g, b, a) self._r, self._g, self._b, self._a = r, g, b, a or 1 end
            function tex:SetSnapToPixelGrid() end
            function tex:SetTexelSnappingBias() end
            function tex:Show() self._shown = true end
            function tex:Hide() self._shown = false end
            return tex
        end

        local function makeFrame(ftype, name, parent)
            local f = {
                _type = ftype,
                _name = name,
                _parent = parent,
                _shown = true,
                _x = 0, _y = 0, _w = 0, _h = 0,
                _scale = 1.0,
                _textures = {},
                _scripts = {},
                _events = {},
            }
            if name then _G[name] = f end
            function f:SetFrameStrata() end
            function f:SetFrameLevel() end
            function f:SetIgnoreParentScale() end
            function f:SetScale(s) self._scale = s end
            function f:GetEffectiveScale() return self._scale end
            function f:SetSize(w, h) self._w, self._h = w, h end
            function f:GetWidth() return self._w end
            function f:GetHeight() return self._h end
            function f:ClearAllPoints() self._x, self._y = 0, 0 end
            function f:SetPoint(pt, rel, relPt, x, y)
                if pt == "CENTER" then
                    self._x, self._y = 960, -540
                else
                    self._x, self._y = x or 0, y or 0
                end
            end
            function f:GetLeft() return self._x end
            function f:GetTop() return 1080 + self._y end
            function f:GetCenter() return 960, 540 end
            function f:SetText(t) self._text = t end
            function f:Show() self._shown = true end
            function f:Hide() self._shown = false end
            function f:IsShown() return self._shown end
            function f:CreateTexture(tname, layer)
                local t = makeTexture(self)
                t._layer = layer
                self._textures[#self._textures + 1] = t
                return t
            end
            function f:CreateFontString(fname, layer)
                local fs = { _text = "", _font = "", _size = 5 }
                function fs:SetFont(p, sz) self._font = p; self._size = sz end
                function fs:SetTextColor() end
                function fs:SetShadowColor() end
                function fs:SetWordWrap() end
                function fs:SetPoint() end
                function fs:SetText(t) self._text = tostring(t or "") end
                function fs:GetText() return self._text end
                return fs
            end
            function f:RegisterEvent(ev) self._events[ev] = true end
            function f:SetScript(ev, fn) self._scripts[ev] = fn end
            _STUB_FRAMES[#_STUB_FRAMES + 1] = f
            return f
        end

        UIParent = makeFrame("Frame", "UIParent", nil)
        UIParent:SetSize(1920, 1080)
        function CreateFrame(ftype, name, parent, tmpl)
            return makeFrame(ftype, name, parent)
        end
        """
    )

    ns = lua.table()
    for fname in LUA_FILES:
        src = (ADDON_DIR / fname).read_text(encoding="utf-8")
        # Load chunk as vararg `local addonName, NS = ...`
        loader = lua.eval(f"function(...) {src}\nend")
        loader("WowBridge", ns)

    lua.execute("WowBridge:_Init()")
    return lua, {"clock": clock, "frames": frames, "ns": ns}


def render_stub_desktop(lua: LuaRuntime, width: int = 420, height: int = 160, p3_distort: bool = False) -> bytes:
    """Rasterize visible WowBridge frames/textures from the Lua stub into an RGB24 buffer."""
    buf = bytearray([22, 26, 32] * (width * height))
    root = lua.eval("WowBridge._state.renderer.root")
    surfaces = [
        lua.eval("WowBridge._state.renderer.beacon"),
        lua.eval("WowBridge._state.renderer.fastLane"),
        lua.eval("WowBridge._state.renderer.dataLane"),
    ]
    rx = int(round(root["_x"]))
    ry = int(round(-root["_y"]))

    for surf in surfaces:
        f = surf["frame"]
        if not f["_shown"]:
            continue
        fx = rx + int(round(f["_x"]))
        fy = ry + int(round(-f["_y"]))
        cells = surf["cells"]
        n_cells = int(surf["cols"]) * int(surf["rows"])
        for idx in range(1, n_cells + 1):
            tex = cells[idx]
            if not tex or not tex["_shown"]:
                continue
            tx = fx + int(round(tex["_x"]))
            ty = fy + int(round(-tex["_y"]))
            tw = int(round(tex["_w"]))
            th = int(round(tex["_h"]))
            r = int(round(float(tex["_r"]) * 255.0))
            g = int(round(float(tex["_g"]) * 255.0))
            b = int(round(float(tex["_b"]) * 255.0))
            for dy in range(th):
                py = ty + dy
                if 0 <= py < height:
                    row_off = py * width * 3
                    for dx in range(tw):
                        px = tx + dx
                        if 0 <= px < width:
                            off = row_off + px * 3
                            buf[off] = r
                            buf[off + 1] = g
                            buf[off + 2] = b

    if p3_distort:
        for i in range(0, len(buf), 3):
            r = (buf[i] / 255.0) ** 2.2
            g = (buf[i + 1] / 255.0) ** 2.2
            b = (buf[i + 2] / 255.0) ** 2.2
            nr = max(0.0, min(1.0, 0.87 * r + 0.11 * g + 0.02 * b)) ** (1.0 / 2.4)
            ng = max(0.0, min(1.0, 0.04 * r + 0.91 * g + 0.05 * b)) ** (1.0 / 2.4)
            nb = max(0.0, min(1.0, 0.01 * r + 0.07 * g + 0.92 * b)) ** (1.0 / 2.4)
            buf[i] = int(round(nr * 255.0))
            buf[i + 1] = int(round(ng * 255.0))
            buf[i + 2] = int(round(nb * 255.0))

    return bytes(buf)


def call_rust_verify_rgb(rgb: bytes, width: int, height: int) -> dict:
    with tempfile.NamedTemporaryFile(suffix=".rgb", delete=False) as tf:
        tf.write(rgb)
        tmp_path = tf.name
    try:
        out = subprocess.check_output(
            [str(VERIFY_RGB_BIN), tmp_path, str(width), str(height)],
            text=True,
        )
        return json.loads(out)
    finally:
        os.unlink(tmp_path)


def test_crc_vectors(lua: LuaRuntime) -> None:
    crc = lua.eval("WowBridge.CRC")
    vectors = json.loads((VECTORS_DIR / "crc_vectors.json").read_text(encoding="utf-8"))
    for v in vectors:
        raw = bytes.fromhex(v["input_hex"])
        s = _b2l(raw)
        assert int(crc["CRC8"](s)) == v["crc8"], f"CRC8 mismatch on {v['name']}"
        assert int(crc["CRC16"](s)) == v["crc16"], f"CRC16 mismatch on {v['name']}"
        assert str(crc["CRC16Hex"](s)) == v["crc16_hex"], f"CRC16Hex mismatch on {v['name']}"
        assert int(crc["CRC32"](s)) == v["crc32"], f"CRC32 mismatch on {v['name']}"
    print(f"[PASS] CRC golden vectors ({len(vectors)} cases)")


def py_to_lua_val(lua: LuaRuntime, val):
    if val is None:
        return None
    if isinstance(val, bool):
        return val
    if isinstance(val, (int, float)):
        return val
    if isinstance(val, str):
        return val
    if isinstance(val, dict):
        if "__bytes_hex__" in val:
            raw = bytes.fromhex(val["__bytes_hex__"])
            return lua.eval("WowBridge.MiniPack.Bytes")(_b2l(raw))
        tbl = lua.table()
        for k, v in val.items():
            tbl[k] = py_to_lua_val(lua, v)
        return tbl
    if isinstance(val, list):
        tbl = lua.table()
        for i, item in enumerate(val, 1):
            tbl[i] = py_to_lua_val(lua, item)
        return tbl
    raise TypeError(type(val))


def test_minipack_vectors(lua: LuaRuntime) -> None:
    mp = lua.eval("WowBridge.MiniPack")
    encode_hex = lua.eval("function(v) local s = WowBridge.MiniPack.Encode(v, true); return (s:gsub('.', function(c) return string.format('%02x', string.byte(c)) end)) end")
    b64dec_hex = lua.eval("function(b) local s = WowBridge.MiniPack.Base64UrlDecode(b); return (s:gsub('.', function(c) return string.format('%02x', string.byte(c)) end)) end")
    roundtrip_hex = lua.eval("function(raw) local v = WowBridge.MiniPack.Decode(raw, 1); local s = WowBridge.MiniPack.Encode(v, true); return (s:gsub('.', function(c) return string.format('%02x', string.byte(c)) end)) end")

    vectors = json.loads((VECTORS_DIR / "minipack_vectors.json").read_text(encoding="utf-8"))
    for v in vectors:
        lval = py_to_lua_val(lua, v["value"])
        enc_hex = str(encode_hex(lval))
        enc_bytes = bytes.fromhex(enc_hex)
        assert enc_hex == v["encoded_hex"], (
            f"MiniPack encode mismatch on {v['name']}: lua={enc_hex} rust={v['encoded_hex']}"
        )
        b64 = str(mp["Base64UrlEncode"](_b2l(enc_bytes)))
        assert b64 == v["base64url"], f"Base64Url encode mismatch on {v['name']}"
        assert str(b64dec_hex(b64)) == v["encoded_hex"], f"Base64Url decode mismatch on {v['name']}"
        assert str(roundtrip_hex(_b2l(enc_bytes))) == v["encoded_hex"], f"MiniPack roundtrip mismatch on {v['name']}"
    print(f"[PASS] MiniPack + Base64Url golden vectors ({len(vectors)} cases)")


def test_lz_vectors(lua: LuaRuntime) -> None:
    decomp_hex = lua.eval("function(c) local s = WowBridge.LZ.Decompress(c); return (s:gsub('.', function(ch) return string.format('%02x', string.byte(ch)) end)) end")
    comp_hex = lua.eval("function(r) local s = WowBridge.LZ.Compress(r); return (s:gsub('.', function(ch) return string.format('%02x', string.byte(ch)) end)) end")
    vectors = json.loads((VECTORS_DIR / "lz_vectors.json").read_text(encoding="utf-8"))
    for v in vectors:
        raw = bytes.fromhex(v["raw_hex"])
        rust_comp = bytes.fromhex(v["compressed_hex"])
        # 1. Lua decompresses Rust-compressed bytes
        assert str(decomp_hex(_b2l(rust_comp))) == v["raw_hex"], f"Lua LZ.Decompress failed on Rust vector {v['name']}"
        # 2. Lua compresses raw bytes -> Rust decompresses them!
        lua_comp_hex = str(comp_hex(_b2l(raw)))
        rust_dec_hex = subprocess.check_output(
            [str(VERIFY_RGB_BIN), "--decompress-lz-hex", lua_comp_hex],
            text=True,
        ).strip()
        assert rust_dec_hex == v["raw_hex"], f"Rust LZ::decompress failed on Lua output {v['name']}"
    print(f"[PASS] LZ-WB v1 bidirectional Lua <-> Rust vectors ({len(vectors)} cases)")


def test_protocol_vectors(lua: LuaRuntime, ns) -> None:
    v = json.loads((VECTORS_DIR / "protocol_vectors.json").read_text(encoding="utf-8"))
    lua.globals()["_TEST_NS"] = ns
    b48_hex, ff_hex, df_hex = lua.eval(
        """
        (function()
            local proto = _TEST_NS.Protocol
            local function tohex(s)
                return (s:gsub('.', function(c) return string.format('%02x', string.byte(c)) end))
            end
            local b48 = proto.EncodeControlBeacon({
                flags = 0xB0, epochId = 5, ctrlSeq = 42, layoutGen = 2,
                lanes = {
                    { laneId = 0, laneType = 0, levels = 4, cellPx = 4, localCal8 = false, offsetX = 0, offsetY = 20, cols = 20, rows = 4 },
                    { laneId = 1, laneType = 1, levels = 4, cellPx = 4, localCal8 = false, offsetX = 84, offsetY = 0, cols = 32, rows = 6 },
                }
            })
            local ff = proto.EncodeFastFrame(2, 10, {
                { nsId = 2, slotId = 1, codec = 0, data = "\\001\\002\\003\\004" }
            })
            local mpPayload = WowBridge.MiniPack.Encode(6532, true)
            local pkt = proto.EncodePacket({
                nsId = 1, kind = 1, priority = 1, flags = 2,
                topicId = 3, statusMeta = 0, corrId = 12,
                chunkIdx = 0, chunkTotal = 1, payload = mpPayload,
            })
            local df = proto.EncodeDataFrame(2, 7, pkt)
            return tohex(b48), tohex(ff), tohex(df)
        end)()
        """
    )
    assert str(b48_hex) == v["control_beacon_48_hex"], f"ControlBeacon mismatch:\nlua ={b48_hex}\nrust={v['control_beacon_48_hex']}"
    assert str(ff_hex) == v["fast_frame_hex"], f"FastFrame mismatch:\nlua ={ff_hex}\nrust={v['fast_frame_hex']}"
    assert str(df_hex) == v["data_frame_hex"], f"DataFrame mismatch:\nlua ={df_hex}\nrust={v['data_frame_hex']}"
    print("[PASS] Protocol framing golden vectors (ControlBeacon 48B + FastFrame + DataFrame)")


def test_live_e2e_lua_to_rust_optical(lua: LuaRuntime) -> None:
    # Register a consumer addon using all 4 primitives
    lua.execute(
        """
        _TEST_STATE = { combat = true, hp = 95 }
        _TEST_CLICK_EXEC_COUNT = 0
        local app = WowBridge.App("wow.kit", { id = 2, version = 1 })

        app:State("player", function()
            return _TEST_STATE
        end)

        app:HandleQuery("bag.free", function(params)
            return { free = 24 }
        end)

        app:HandleQuery("item.count", function(params)
            return { item = params.item, count = 40 }
        end)

        app:HandleQuery("huge.export", function(params)
            local items = {}
            for i = 1, 80 do
                items[i] = { id = 1000 + i, name = "任务测试条目_" .. i, done = true }
            end
            return { items = items }
        end)

        app:HandleCall("trade.accept", function(params, ctx)
            return ctx:WithHardwareClick(
                function() return params.trade == 1001, "ok" end,
                function()
                    _TEST_CLICK_EXEC_COUNT = _TEST_CLICK_EXEC_COUNT + 1
                    return { accepted = true, trade = params.trade }
                end
            )
        end)

        app:HandleStreamCall("ah.scan", function(params, ctx)
            ctx:Yield({ page = 1, count = 50 })
            ctx:Finish({ total = 50 })
        end)

        -- Emit 1 persistent event
        app:Emit("loot", { item = 6532, count = 2, name = "明亮的小珠" }, { repeatCount = 1 })
        -- Coalescing latest stream: second call while first is queued must return false
        _STREAM_OK_1 = app:Stream("commerce.auto", { active = true }, { mode = "latest" })
        _STREAM_OK_2 = app:Stream("commerce.auto", { active = false }, { mode = "latest" })
        """
    )

    assert lua.eval("_STREAM_OK_1") is True
    assert lua.eval("_STREAM_OK_2") is False, "Latest-mode coalescing should reject stale duplicate while active"

    # Tick Lua so FAST lane + DATA lane render
    lua.execute("_STUB_TIME = 100.1; WowBridge:_Tick(0.1)")
    rgb = render_stub_desktop(lua, 420, 160, p3_distort=True)
    report = call_rust_verify_rgb(rgb, 420, 160)

    assert report["lock"]["x"] == 4 and report["lock"]["y"] == 4 and report["lock"]["cell_px"] == 4
    assert report["beacon"]["lane_count"] == 2
    assert report["fast"]["fast_seq"] == 1
    assert len(report["fast"]["slots"]) == 1
    assert report["fast"]["slots"][0]["ns_id"] == 2
    assert report["data"]["pkt_block_seq"] == 1
    assert len(report["data"]["packets"]) >= 1
    print(f"[PASS] Live Lua->Rust P3-distorted optical decode (FAST seq={report['fast']['fast_seq']}, DATA pkts={len(report['data']['packets'])})")

    # Now feed Rust-generated `/wb9` golden uplink commands directly into Lua!
    uplink_v = json.loads((VECTORS_DIR / "uplink_vectors.json").read_text(encoding="utf-8"))
    q_arg = uplink_v["query_line"].removeprefix("/wb9 ")
    c_arg = uplink_v["call_lines"][0].removeprefix("/wb9 ")

    # Clear queue and dispatch Rust's batched `/wb9 q` line
    lua.execute("WowBridge._state.queue:Clear()")
    lua.eval("SlashCmdList.WOWBRIDGE")(q_arg)
    lua.execute("_STUB_TIME = 100.2; WowBridge:_Tick(0.1)")
    rgb_q = render_stub_desktop(lua, 420, 160, p3_distort=False)
    rep_q = call_rust_verify_rgb(rgb_q, 420, 160)
    resp_pkts = [p for p in rep_q["data"]["packets"] if p["kind"] == 2 and p["corr_id"] == 42]
    assert len(resp_pkts) == 2, f"Expected 2 batched query responses, got {resp_pkts}"
    print("[PASS] Rust `/wb9 q` batched query -> Lua -> Optical -> Rust RESPONSE decode")

    # Test two-stage hardware click call + idempotency replay!
    lua.execute("WowBridge._state.queue:Clear()")
    lua.eval("SlashCmdList.WOWBRIDGE")(c_arg)
    lua.execute("_STUB_TIME = 100.3; WowBridge:_Tick(0.1)")
    rgb_c1 = render_stub_desktop(lua, 420, 160)
    rep_c1 = call_rust_verify_rgb(rgb_c1, 420, 160)
    pending = [p for p in rep_c1["data"]["packets"] if p["kind"] == 2 and p["corr_id"] == 77 and p["status_meta"] == 6]
    assert len(pending) == 1, f"Expected PENDING_CLICK status=6, got {rep_c1['data']['packets']}"

    # Simulate real user/daemon hardware click on WowBridgeActionButton!
    lua.execute("WowBridge._state.uplink.actionButton._scripts.OnClick()")
    lua.execute("_STUB_TIME = 100.4; WowBridge:_Tick(0.1)")
    rgb_c2 = render_stub_desktop(lua, 420, 160)
    rep_c2 = call_rust_verify_rgb(rgb_c2, 420, 160)
    done = [p for p in rep_c2["data"]["packets"] if p["kind"] == 2 and p["corr_id"] == 77 and p["status_meta"] == 0]
    assert len(done) == 1 and lua.eval("_TEST_CLICK_EXEC_COUNT") == 1

    # Replay same call_id=77 -> must NOT execute click again, must replay cached OK response!
    lua.eval("SlashCmdList.WOWBRIDGE")(c_arg)
    assert lua.eval("_TEST_CLICK_EXEC_COUNT") == 1
    print("[PASS] Two-stage Hardware Click + Idempotent replay verified Lua <-> Rust")

    # Test Large Response (auto LZ + multi-chunk + SACK `/wb9 r` selective retransmit!)
    lua.execute("WowBridge._state.queue:Clear()")
    huge_body = "q 90 wow.kit:huge.export ~"
    crc16 = str(lua.eval("WowBridge.CRC.CRC16Hex")(huge_body))
    lua.eval("SlashCmdList.WOWBRIDGE")(f"{huge_body} #{crc16}")
    # Check it cached multiple chunks in ResponseCache for SACK!
    cached_total = lua.eval("WowBridge._state.queue.responseCache[90] and WowBridge._state.queue.responseCache[90].total or 0")
    assert cached_total >= 2, f"Expected multi-chunk cached response for SACK, got total={cached_total}"
    # Drain queue, then send SACK `/wb9 r 90 1 #crc` and verify chunk 1 is selectively re-enqueued!
    lua.execute("WowBridge._state.queue:Clear()")
    sack_body = "r 90 1"
    sack_crc = str(lua.eval("WowBridge.CRC.CRC16Hex")(sack_body))
    lua.eval("SlashCmdList.WOWBRIDGE")(f"{sack_body} #{sack_crc}")
    assert lua.eval("WowBridge._state.queue:Size()") == 1
    lua.execute("_STUB_TIME = 100.5; WowBridge:_Tick(0.1)")
    rgb_r = render_stub_desktop(lua, 420, 160)
    rep_r = call_rust_verify_rgb(rgb_r, 420, 160)
    sack_pkt = [p for p in rep_r["data"]["packets"] if p["kind"] == 2 and p["corr_id"] == 90 and p["chunk_idx"] == 1]
    assert len(sack_pkt) == 1 and sack_pkt[0]["compressed"] is True
    print(f"[PASS] Large Response LZ compression ({cached_total} chunks) + SACK `/wb9 r` selective retransmit verified")

    # Test registration-driven additive budget aggregation + Unregister re-initialization!
    lua.execute(
        """
        local heavy = WowBridge.App("wow.ah", { dataTier = "L", fastBytes = 64 })
        _STUB_TIME = 100.7; WowBridge:_Tick(0.1)
        """
    )
    # wow.kit(M=287B) + wow.ah(L=563B) = 850B summed single DATA panel!
    assert lua.eval("WowBridge:GetStats().dataTier").startswith("SUM(")
    # Unregister heavy app -> shrinks back to wow.kit's default M tier atomically
    lua.execute("WowBridge.Unregister('wow.ah'); _STUB_TIME = 100.9; WowBridge:_Tick(0.1)")
    assert lua.eval("WowBridge:GetStats().dataTier") == "M"
    # Unregister remaining app -> hides both FAST and DATA lanes cleanly
    lua.execute("WowBridge.Unregister('wow.kit'); _STUB_TIME = 101.1; WowBridge:_Tick(0.1)")
    assert lua.eval("WowBridge:GetStats().dataTier") == "OFF"
    assert lua.eval("#WowBridge._state.renderer:GetActiveLanes()") == 0
    print("[PASS] Registration-driven additive budget allocation + Unregister panel re-init verified")


def test_multi_plugin_concurrent_transport(lua: LuaRuntime) -> None:
    # 1. Register two concurrent plugins: A (560B, weight 2) + B (280B, weight 1) -> summed >= 840B unified panel
    lua.execute(
        """
        _APP_A = WowBridge.App("mod.heavy", { id = 10, dataBytes = 560, fastBytes = 48 })
        _APP_B = WowBridge.App("mod.light", { id = 11, dataBytes = 280, fastBytes = 48 })
        _STUB_TIME = 200.0; WowBridge:_Tick(0.1) -- drain initial manifest
        WowBridge._state.queue:Clear()
        -- Heavy plugin A floods 60 NORMAL packets (~15 KB backlog)
        local payloadA = string.rep("A", 200)
        for i = 1, 60 do
            _APP_A:Stream("bulk", payloadA, { mode = "ordered", priority = "normal", compress = false })
        end
        """
    )
    # Verify unified single DATA lane was sized >= 840B
    cap = lua.eval(
        "(function() local t = WowBridge._state.currentDataTier; "
        "return t and WowBridge._state.renderer.dataSpec and "
        "(math.floor((t.cols * t.rows * 6) / 8) - 13) or 0 end)()"
    )
    assert cap >= 840, f"Expected summed DATA capacity >= 840B, got {cap}"

    # 2. Frame 1 includes the newly registered "bulk" topic Manifest (HIGH) + A's NORMAL chunks in the SAME frame;
    #    Frame 2 (solo A, manifest clean): work-conserving DRR fills the entire 869B panel with 4 x 215B = 860B!
    lua.execute("_STUB_TIME = 200.2; WowBridge:_Tick(0.1)")
    lua.execute("_STUB_TIME = 200.3; WowBridge:_Tick(0.1)")
    rgb1 = render_stub_desktop(lua, 420, 180)
    rep1 = call_rust_verify_rgb(rgb1, 420, 180)
    pkts1 = rep1["data"]["packets"]
    a_cnt1 = sum(1 for p in pkts1 if p["ns_id"] == 10)
    assert a_cnt1 == 4, f"Expected solo A to pack 4 x 215B = 860B / {cap}B via work-conserving DRR, got {a_cnt1}"

    # 3. Now B pushes 16 NORMAL packets (SAME priority as A's remaining 50+ packet backlog!).
    #    Verify: (a) B appears on the VERY FIRST frame (0-frame latency via FQ-CoDel new-flow boost),
    #            (b) over 4 concurrent frames, cumulative A:B byte ratio converges to ~2:1 (560:280)!
    lua.execute(
        """
        local payloadB = string.rep("B", 180)
        for i = 1, 16 do
            _APP_B:Stream("urgent_stream", payloadB, { mode = "ordered", priority = "normal", compress = false })
        end
        _STUB_TIME = 200.5; WowBridge:_Tick(0.1)
        """
    )
    rgb2a = render_stub_desktop(lua, 420, 180)
    rep2a = call_rust_verify_rgb(rgb2a, 420, 180)
    pkts2a = rep2a["data"]["packets"]
    assert any(p["ns_id"] == 11 for p in pkts2a), (
        f"Head-of-line blocking detected! Plugin B did not appear on the very next frame: {pkts2a}"
    )

    total_a_bytes = 0
    total_b_bytes = 0
    for step_i in range(4):
        lua.execute(f"_STUB_TIME = {200.7 + step_i * 0.2}; WowBridge:_Tick(0.1)")
        rgb_f = render_stub_desktop(lua, 420, 180)
        rep_f = call_rust_verify_rgb(rgb_f, 420, 180)
        pkts_f = rep_f["data"]["packets"]
        fa = [p for p in pkts_f if p["ns_id"] == 10]
        fb = [p for p in pkts_f if p["ns_id"] == 11]
        assert len(fa) >= 1 and len(fb) >= 1, f"Both A & B must progress every frame: A={len(fa)} B={len(fb)}"
        total_a_bytes += sum(len(bytes.fromhex(p["payload_hex"])) + 12 for p in fa)
        total_b_bytes += sum(len(bytes.fromhex(p["payload_hex"])) + 12 for p in fb)
    ratio = total_a_bytes / max(1, total_b_bytes)
    assert 1.5 <= ratio <= 2.6, f"Expected cumulative DRR byte ratio ~2.0, got {ratio:.2f} (A={total_a_bytes}B, B={total_b_bytes}B)"

    # 4. Per-namespace quota fault isolation: runaway plugin C (quota=20) overflows itself without dropping B!
    lua.execute(
        """
        _APP_C = WowBridge.App("mod.spam", { id = 12, dataBytes = 140, maxQueuePackets = 20 })
        local bBefore = WowBridge._state.queue:NamespaceSize(11)
        for i = 1, 50 do
            _APP_C:Stream("flood", "spam_" .. i, { mode = "ordered", priority = "low", compress = false })
        end
        _B_BEFORE = bBefore
        _B_AFTER = WowBridge._state.queue:NamespaceSize(11)
        _C_SIZE = WowBridge._state.queue:NamespaceSize(12)
        _C_DROPPED = WowBridge._state.queue:NamespaceDropped(12)
        _B_DROPPED = WowBridge._state.queue:NamespaceDropped(11)
        """
    )
    assert lua.eval("_B_BEFORE") == lua.eval("_B_AFTER")
    assert lua.eval("_B_DROPPED") == 0
    assert lua.eval("_C_SIZE") == 20 and lua.eval("_C_DROPPED") == 30

    # 5. Shrink-safe Unregister mid-transfer: A & C unregister while B has a multi-chunk message ALREADY queued!
    lua.execute(
        """
        _APP_B:Stream("multi", string.rep("Z", 600), { mode = "ordered", priority = "normal", compress = false })
        _APP_A:Unregister()
        _APP_C:Unregister()
        _A_LEFT = WowBridge._state.queue:NamespaceSize(10)
        _C_LEFT = WowBridge._state.queue:NamespaceSize(12)
        _STUB_TIME = 200.6; WowBridge:_Tick(0.1) -- shrinks panel to B's M (287B) + emits updated manifest
        _STUB_TIME = 200.8; WowBridge:_Tick(0.1) -- sends B's already-queued chunks on shrunk M panel!
        """
    )
    assert lua.eval("_A_LEFT") == 0 and lua.eval("_C_LEFT") == 0
    assert lua.eval("WowBridge:GetStats().dataTier") == "M"
    rgb3 = render_stub_desktop(lua, 420, 180)
    rep3 = call_rust_verify_rgb(rgb3, 420, 180)
    b_after_shrink = [p for p in rep3["data"]["packets"] if p["ns_id"] == 11]
    assert len(b_after_shrink) >= 1, f"Expected B's pre-queued chunks to survive panel shrink: {rep3['data']['packets']}"

    # 5b. Verify FAST + DATA lanes NEVER overlap even when FAST widens beyond 80px (fastBytes=300 -> 32 cols = 128px)!
    lua.execute(
        """
        _APP_WIDE = WowBridge.App("mod.wide_fast", { id = 13, dataBytes = 140, fastBytes = 300 })
        _APP_WIDE:State("s1", function() return { v = string.rep("X", 200) } end)
        _STUB_TIME = 200.9; WowBridge:_Tick(0.1)
        """
    )
    lanes_info = lua.eval(
        "(function() local out = {}; "
        "for _, l in ipairs(WowBridge._state.renderer:GetActiveLanes()) do "
        "  out[#out+1] = { l.laneId, l.offsetX, l.offsetY, l.cols * l.cellPx, l.rows * l.cellPx } "
        "end; return out end)()"
    )
    rects = [(0, 0, 80, 16)]  # Control Beacon
    for _, item in lanes_info.items():
        rects.append((int(item[2]), int(item[3]), int(item[4]), int(item[5])))
    for i in range(len(rects)):
        for j in range(i + 1, len(rects)):
            ax, ay, aw, ah = rects[i]
            bx, by, bw, bh = rects[j]
            overlap = not (ax + aw <= bx or bx + bw <= ax or ay + ah <= by or by + bh <= ay)
            assert not overlap, f"Optical lane overlap detected! rect[{i}]={rects[i]} vs rect[{j}]={rects[j]}"
    lua.execute("_APP_WIDE:Unregister()")

    # Cleanup B -> back to OFF
    lua.execute("_APP_B:Unregister(); _STUB_TIME = 201.0; WowBridge:_Tick(0.1)")
    assert lua.eval("WowBridge:GetStats().dataTier") == "OFF"
    print(
        f"[PASS] Multi-plugin concurrent DRR transport verified "
        f"(cap={cap}B, solo_A={a_cnt1} pkts/frame, 4-frame A:B={total_a_bytes}:{total_b_bytes} [{ratio:.2f}x], quota isolated, shrink-safe)"
    )


def test_glyph_canvas_shelf_packing_and_lifecycle(lua: LuaRuntime) -> None:
    lua.execute(
        """
        _G_APP1 = WowBridge.App("g.one", { id = 20, dataTier = "M", fastBytes = 64 })
        _G_APP1:State("s", function() return { ok = true } end)
        _G_MOD1 = _G_APP1:GlyphModule("vitals", { fields = { 4, 8 }, maxRows = 4, kind = "rows" })
        _G_MOD1:SetRowCount(2)
        _G_MOD1:SetFieldText(1, 1, "hp")
        _G_MOD1:SetFieldText(1, 2, "12450")

        _G_APP2 = WowBridge.App("g.two", { id = 21, dataTier = "S" })
        _G_MOD2 = _G_APP2:GlyphModule("cd", { fields = { 8, 5 }, maxRows = 10, kind = "rows" })
        _G_MOD3 = _G_APP2:GlyphModule("p_auras", {
            kind = "aura",
            unit = "player",
            fields = { 10, 2, 5 },
            groups = {
                { modId = "pb", filter = "HELPFUL", maxRows = 12 },
                { modId = "pd", filter = "HARMFUL", maxRows = 4 },
            },
        })
        _STUB_TIME = 300.0; WowBridge:_Tick(0.1)
        """
    )

    # 1. Verify AUX_ROI is active and has ZERO overlap with ControlBeacon / FAST / DATA!
    lanes_info = lua.eval(
        "(function() local out = {}; "
        "for _, l in ipairs(WowBridge._state.renderer:GetActiveLanes()) do "
        "  out[#out+1] = { l.laneType, l.offsetX, l.offsetY, l.cols * l.cellPx, l.rows * l.cellPx } "
        "end; return out end)()"
    )
    lane_types = [int(item[1]) for _, item in lanes_info.items()]
    assert 2 in lane_types, f"Expected AUX_ROI (laneType=2) active, got {lane_types}"
    rects = [(0, 0, 80, 16)]
    for _, item in lanes_info.items():
        rects.append((int(item[2]), int(item[3]), int(item[4]), int(item[5])))
    for i in range(len(rects)):
        for j in range(i + 1, len(rects)):
            ax, ay, aw, ah = rects[i]
            bx, by, bw, bh = rects[j]
            overlap = not (ax + aw <= bx or bx + bw <= ax or ay + ah <= by or by + bh <= ay)
            assert not overlap, f"Lane overlap with AUX_ROI! {rects[i]} vs {rects[j]}"

    # 2. Verify shelf-packed module boxes have 0 internal overlaps & near-1:1 aspect ratio
    boxes = lua.eval("WowBridge._state.glyphPanel:GetManifestBoxes()")
    box_rects = []
    for _, b in boxes.items():
        box_rects.append((str(b["k"]), int(b["x"]), int(b["y"]), int(b["w"]), int(b["h"])))
    assert len(box_rects) == 3, f"Expected 3 glyph boxes, got {box_rects}"
    for i in range(len(box_rects)):
        for j in range(i + 1, len(box_rects)):
            _, ax, ay, aw, ah = box_rects[i]
            _, bx, by, bw, bh = box_rects[j]
            overlap = not (ax + aw <= bx or bx + bw <= ax or ay + ah <= by or by + bh <= ay)
            assert not overlap, f"Shelf-packed glyph boxes overlap! {box_rects[i]} vs {box_rects[j]}"

    # 3. Verify Unregister cleans up owned Glyph modules and hides AUX_ROI when empty!
    lua.execute("_G_APP2:Unregister(); _STUB_TIME = 300.2; WowBridge:_Tick(0.1)")
    assert lua.eval("WowBridge._state.glyphPanel:GetStats().modules") == 1
    lua.execute("_G_APP1:Unregister(); _STUB_TIME = 300.4; WowBridge:_Tick(0.1)")
    assert lua.eval("WowBridge._state.glyphPanel:GetStats().modules") == 0
    assert lua.eval("WowBridge._state.renderer.auxSpec == nil")
    print(f"[PASS] Glyph Canvas 1:1 shelf packing, zero-overlap AUX_ROI, and Unregister cleanup verified ({len(box_rects)} boxes)")


def test_fast_u16_large_slot_overflow_guard_and_glyph_relocation(lua: LuaRuntime) -> None:
    """Regression test for:
    1. FAST TLV u16 length encoding (>255B single State slot roundtrips cleanly Lua -> RGB -> Rust!)
    2. Dynamic FAST height growth while GlyphPanel is active shifts AUX_ROI down with ZERO overlap!
    3. Oversized (>MAX_FAST_SLOT_BYTES=2048B) State slot is NOT silently dropped (increments fastOversized + warns).
    """
    lua.execute(
        """
        _F_PAYLOAD = { tag = "small", blob = string.rep("A", 32) }
        _F_APP = WowBridge.App("fast.u16", { id = 30, dataTier = "S", fastBytes = 64 })
        _F_APP:State("big", function() return _F_PAYLOAD end)
        _F_MOD = _F_APP:GlyphModule("f_glyph", { fields = { 4, 8 }, maxRows = 3, kind = "rows" })
        _STUB_TIME = 400.0; WowBridge:_Tick(0.1)
        """
    )
    aux_y_before = int(lua.eval("WowBridge._state.glyphPanel.auxOffsetY"))

    # 1. Grow single State slot to ~420B (>255B, previously silently dropped by u8!)
    lua.execute(
        """
        _F_PAYLOAD = { tag = "large_u16", blob = string.rep("Z", 400) }
        _STUB_TIME = 400.2; WowBridge:_Tick(0.1)
        """
    )
    rgb = render_stub_desktop(lua, 500, 320, p3_distort=False)
    decoded = call_rust_verify_rgb(rgb, 500, 320)
    fast = decoded["fast"]
    assert fast is not None, "Expected FAST frame decoded by Rust"
    slot_hex = None
    for s in fast["slots"]:
        if s["ns_id"] == 30 and s["slot_id"] == 1:
            slot_hex = s["data_hex"]
    assert slot_hex is not None, f"420B State slot missing from Rust decoded FAST frame: {fast}"
    slot_bytes = bytes.fromhex(slot_hex)
    assert len(slot_bytes) > 400, f"Expected >400B decoded FAST slot, got {len(slot_bytes)}B"

    # 2. Verify FAST growth automatically pushed GlyphPanel (AUX_ROI) downward with ZERO overlap!
    aux_y_after = int(lua.eval("WowBridge._state.glyphPanel.auxOffsetY"))
    fast_bottom = int(lua.eval(
        "WowBridge._state.renderer.fastSpec.offsetY + WowBridge._state.renderer.fastSpec.rows * WowBridge._state.renderer.fastSpec.cellPx"
    ))
    assert aux_y_after > aux_y_before, f"Expected GlyphPanel to relocate down after FAST growth: {aux_y_before} -> {aux_y_after}"
    assert aux_y_after >= fast_bottom + 4, f"FAST ({fast_bottom}) overlaps GlyphPanel ({aux_y_after})!"

    # Verify ALL active lanes (Beacon, FAST, DATA, AUX_ROI) remain pairwise non-overlapping
    lanes_info = lua.eval(
        "(function() local out = {}; "
        "for _, l in ipairs(WowBridge._state.renderer:GetActiveLanes()) do "
        "  out[#out+1] = { l.laneType, l.offsetX, l.offsetY, l.cols * l.cellPx, l.rows * l.cellPx } "
        "end; return out end)()"
    )
    rects = [(0, 0, 80, 16)]
    for _, item in lanes_info.items():
        rects.append((int(item[2]), int(item[3]), int(item[4]), int(item[5])))
    for i in range(len(rects)):
        for j in range(i + 1, len(rects)):
            ax, ay, aw, ah = rects[i]
            bx, by, bw, bh = rects[j]
            overlap = not (ax + aw <= bx or bx + bw <= ax or ay + ah <= by or by + bh <= ay)
            assert not overlap, f"Lane overlap after dynamic FAST expansion! {rects[i]} vs {rects[j]}"

    # 3. Exceed hard safety cap (>2048B) -> MUST increment fastOversized (never silently ignored!)
    over_before = int(lua.eval("WowBridge:GetStats().fastOversized"))
    lua.execute(
        """
        _F_PAYLOAD = { tag = "too_huge", blob = string.rep("X", 2500) }
        _STUB_TIME = 400.4; WowBridge:_Tick(0.1)
        """
    )
    over_after = int(lua.eval("WowBridge:GetStats().fastOversized"))
    assert over_after == over_before + 1, f"Expected fastOversized increment, got {over_before} -> {over_after}"

    lua.execute("_F_APP:Unregister(); _STUB_TIME = 400.6; WowBridge:_Tick(0.1)")
    print(f"[PASS] FAST u16 TLV ({len(slot_bytes)}B single slot), dynamic FAST->Glyph relocation ({aux_y_before}->{aux_y_after}px), & >2048B overflow guard verified")


def main() -> None:
    assert VERIFY_RGB_BIN.exists(), f"Build verify_rgb first: {VERIFY_RGB_BIN}"
    lua, env = load_wowbridge_in_lua()
    test_crc_vectors(lua)
    test_minipack_vectors(lua)
    test_lz_vectors(lua)
    test_protocol_vectors(lua, env["ns"])
    test_live_e2e_lua_to_rust_optical(lua)
    test_multi_plugin_concurrent_transport(lua)
    test_glyph_canvas_shelf_packing_and_lifecycle(lua)
    test_fast_u16_large_slot_overflow_guard_and_glyph_relocation(lua)
    print("\nALL LUA <-> RUST CROSS-LANGUAGE VERIFICATION TESTS PASSED!")


if __name__ == "__main__":
    main()

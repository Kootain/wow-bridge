"""Live always-on-top, click-through Domain Inspector Overlay for verifying `wow-bridge-domains`.

Features:
- Always-on-top frameless HUD. Auction inputs can take keyboard focus.
- Smart click-through (Windows `WS_EX_TRANSPARENT`):
  * Smart mode (default): the header and Auction page are clickable; other data pages pass clicks to WoW.
  * Full click-through mode (`Alt+F9`): the entire overlay (including header/tabs) is click-through.
  * Interactive mode: full mouse interaction (useful for dragging/scrolling).
- Global hotkeys (work even while WoW is focused in Full Click-Through mode):
  * `Alt+F9` : cycle Click-Through mode (Smart -> Full -> Interactive)
  * `Alt+1`..`Alt+6` : switch tabs (Core / Combat / World / Inventory / Auction / Raid)
- Auction queries and transactions use daemon-managed Interactive uplink while WoW has focus.
"""

from __future__ import annotations

import argparse
import ctypes
from datetime import datetime
import json
import math
import os
from pathlib import Path
import re
import signal
import sys
import time
from collections import deque
from concurrent.futures import Future
from ctypes import wintypes
from dataclasses import dataclass, replace
from enum import Enum
from html import escape
from threading import Lock, Thread
from typing import Any
from uuid import uuid4

from PySide6.QtCore import QAbstractTableModel, QModelIndex, QPoint, Qt, QTimer, Signal
from PySide6.QtGui import QCloseEvent, QColor, QCursor, QFont, QMouseEvent, QPainter, QPen
from PySide6.QtWidgets import (
    QApplication,
    QFrame,
    QHeaderView,
    QHBoxLayout,
    QLabel,
    QProgressBar,
    QPushButton,
    QScrollArea,
    QSizePolicy,
    QStackedWidget,
    QTableView,
    QTabWidget,
    QVBoxLayout,
    QWidget,
)

from wow_bridge.types import DaemonStatus
from wow_domains import CapabilityNotActiveError, DomainCallError, DomainNotLoadedError
from wow_domains.auction import BookDepth, TradeUncertainError
from wow_domains.client import DomainEvent, WowDomainsClient
from wow_domains.core.registry import HubState
from wow_domains.tools.auction_focus import WowForeground
from wow_domains.tools.auction_form import AuctionQueryForm
from wow_domains.tools.auction_results import (
    AuctionQueryResult,
    format_auction_result,
    format_dump_error,
    format_trade_result,
    format_trade_uncertain,
)
from wow_domains.tools.auction_trade_form import AuctionTradeForm

# ---------------------------------------------------------------------------
# Windows Win32 helpers (click-through + non-activating overlay + global hotkeys)
# ---------------------------------------------------------------------------

_IS_WIN = sys.platform == "win32"

if _IS_WIN:
    _user32 = ctypes.windll.user32
    _user32.GetWindowLongW.argtypes = (wintypes.HWND, ctypes.c_int)
    _user32.GetWindowLongW.restype = wintypes.LONG
    _user32.SetWindowLongW.argtypes = (wintypes.HWND, ctypes.c_int, wintypes.LONG)
    _user32.SetWindowLongW.restype = wintypes.LONG
    _GWL_EXSTYLE = -20
    _WS_EX_LAYERED = 0x00080000
    _WS_EX_TRANSPARENT = 0x00000020
    _WS_EX_TOOLWINDOW = 0x00000080
    _WS_EX_NOACTIVATE = 0x08000000
    _VK_MENU = 0x12  # Alt
    _VK_F9 = 0x78
    _VK_1 = 0x31

    def _get_ex_style(hwnd: int) -> int:
        return int(_user32.GetWindowLongW(hwnd, _GWL_EXSTYLE))

    def _set_ex_style(hwnd: int, style: int) -> None:
        _user32.SetWindowLongW(hwnd, _GWL_EXSTYLE, style)

    def _apply_win32_overlay_flags(hwnd: int, click_through: bool, accept_focus: bool) -> None:
        current = _get_ex_style(hwnd)
        style = current | _WS_EX_LAYERED | _WS_EX_TOOLWINDOW
        style = (style | _WS_EX_TRANSPARENT) if click_through else (style & ~_WS_EX_TRANSPARENT)
        style = (style & ~_WS_EX_NOACTIVATE) if accept_focus else (style | _WS_EX_NOACTIVATE)
        if style != current:
            _set_ex_style(hwnd, style)

    def _is_key_down(vk: int) -> bool:
        return bool(_user32.GetAsyncKeyState(vk) & 0x8000)
else:
    def _apply_win32_overlay_flags(hwnd: int, click_through: bool, accept_focus: bool) -> None:
        pass

    def _is_key_down(vk: int) -> bool:
        return False


class ClickMode(str, Enum):
    SMART = "smart"          # Body click-through; top header/tab bar clickable & draggable
    FULL = "full"            # Entire window click-through (use Alt+1..5 / Alt+F9)
    INTERACTIVE = "interact" # Entire window clickable/draggable


CLICK_MODE_LABELS = {
    ClickMode.SMART: ("智能穿透", "#38bdf8"),
    ClickMode.FULL: ("完全穿透", "#f59e0b"),
    ClickMode.INTERACTIVE: ("交互模式", "#4ade80"),
}


def _fmt_copper(copper: int) -> str:
    g = copper // 10000
    s = (copper % 10000) // 100
    c = copper % 100
    return f"<span style='color:#facc15'>{g:,}g</span> <span style='color:#cbd5e1'>{s:02d}s</span> <span style='color:#fb923c'>{c:02d}c</span>"


def _fmt_facing(rad: float | None) -> str:
    if rad is None:
        return "N/A"
    deg = math.degrees(rad) % 360.0
    dirs = ("N", "NW", "W", "SW", "S", "SE", "E", "NE")
    idx = int(((deg + 22.5) % 360.0) // 45.0)
    return f"{rad:.2f} rad ({deg:.0f}° {dirs[idx]})"


def _pill(text: str, active: bool, active_color: str = "#22c55e") -> str:
    if active:
        return (
            f"<span style='background-color:{active_color}; color:#0b1120; "
            f"padding:1px 5px; font-weight:bold;'> {text} </span>"
        )
    return (
        f"<span style='background-color:#1e293b; color:#64748b; "
        f"padding:1px 5px;'> {text} </span>"
    )


def _state_badge(state: str) -> str:
    color = {
        "RUNNING": "#4ade80",
        "STOPPED": "#94a3b8",
        "MISSING_DEPS": "#fb923c",
        "PENDING_START": "#facc15",
        "PENDING_STOP": "#facc15",
        "ERROR": "#f87171",
    }.get(state, "#cbd5e1")
    return f"<span style='color:{color}; font-weight:bold'>{state}</span>"


def _make_section_card(title: str) -> tuple[QFrame, QVBoxLayout]:
    card = QFrame()
    card.setObjectName("card")
    layout = QVBoxLayout(card)
    layout.setContentsMargins(10, 7, 10, 8)
    layout.setSpacing(4)
    hdr = QLabel(title)
    hdr.setObjectName("sectionTitle")
    layout.addWidget(hdr)
    return card, layout


def _make_rich_label(initial: str = "") -> QLabel:
    lbl = QLabel(initial)
    lbl.setTextFormat(Qt.TextFormat.RichText)
    lbl.setWordWrap(True)
    lbl.setObjectName("bodyText")
    return lbl


def _make_bar(color: str) -> QProgressBar:
    bar = QProgressBar()
    bar.setRange(0, 1000)
    bar.setValue(0)
    bar.setTextVisible(True)
    bar.setFixedHeight(18)
    bar.setStyleSheet(
        f"""
        QProgressBar {{
            background-color: rgba(15, 23, 42, 200);
            border: 1px solid rgba(71, 85, 105, 160);
            border-radius: 3px;
            color: #f8fafc;
            font-size: 11px;
            font-weight: bold;
            text-align: center;
        }}
        QProgressBar::chunk {{
            background-color: {color};
            border-radius: 2px;
        }}
        """
    )
    return bar


@dataclass
class _EventLogLine:
    ts: str
    text: str


_AUCTION_OPERATIONS = frozenset({
    "scan_commodity", "scan_item", "scan_browse", "owned_list", "bids_list",
    "dump_market", "watch_start", "watch_status", "watch_stop",
})
_AUCTION_TRADE_OPERATIONS = frozenset({"buy_commodity", "buy_item", "post_commodity", "post_item", "cancel"})
_AUCTION_FOCUS_TIMEOUT = 12.0


@dataclass(frozen=True)
class _AuctionRequest:
    operation: str
    params: dict[str, Any]
    deadline: float
    status_before_focus: DaemonStatus | None
    trade: bool


class _AuctionResultModel(QAbstractTableModel):
    def __init__(self, parent: QWidget) -> None:
        super().__init__(parent)
        self._headers: tuple[str, ...] = ()
        self._rows: tuple[tuple[str, ...], ...] = ()

    def set_result(self, result: AuctionQueryResult | None) -> None:
        self.beginResetModel()
        self._headers = result.headers if result else ()
        self._rows = result.rows if result else ()
        self.endResetModel()

    def rowCount(self, parent: QModelIndex = QModelIndex()) -> int:
        return 0 if parent.isValid() else len(self._rows)

    def columnCount(self, parent: QModelIndex = QModelIndex()) -> int:
        return 0 if parent.isValid() else len(self._headers)

    def data(self, index: QModelIndex, role: int = Qt.ItemDataRole.DisplayRole) -> Any:
        if index.isValid() and role in (Qt.ItemDataRole.DisplayRole, Qt.ItemDataRole.ToolTipRole):
            return self._rows[index.row()][index.column()]
        return None

    def headerData(self, section: int, orientation: Qt.Orientation, role: int = Qt.ItemDataRole.DisplayRole) -> Any:
        if orientation == Qt.Orientation.Horizontal and role == Qt.ItemDataRole.DisplayRole:
            return self._headers[section]
        return super().headerData(section, orientation, role)


_CLASS_COLORS: dict[str, str] = {
    "WARRIOR": "#c69b6d",
    "PALADIN": "#f48cba",
    "HUNTER": "#aad372",
    "ROGUE": "#fff468",
    "PRIEST": "#ffffff",
    "DEATHKNIGHT": "#c41e3a",
    "SHAMAN": "#0070dd",
    "MAGE": "#3fc7eb",
    "WARLOCK": "#8788ee",
    "MONK": "#00ff98",
    "DRUID": "#ff7c0a",
    "DEMONHUNTER": "#a330c9",
    "EVOKER": "#33937f",
}

_RAID_ICON_LABELS: dict[int, str] = {
    1: "★",   # Star
    2: "●",   # Circle
    3: "◆",   # Diamond
    4: "▲",   # Triangle
    5: "☾",   # Moon
    6: "■",   # Square
    7: "✖",   # Cross
    8: "☠",   # Skull
}

_ROLE_LABELS: dict[str, tuple[str, str]] = {
    "TANK": ("T", "#38bdf8"),
    "HEALER": ("H", "#4ade80"),
    "DAMAGER": ("D", "#f87171"),
}

_WILDCARD_BRACKET_RE = re.compile(r"\[([^\[\]]*\?[^\[\]]*)\]")


def _fmt_wow_ms(wow_ms: int, start_ms: int | None) -> str:
    if wow_ms <= 0:
        return ""
    if start_ms is not None and wow_ms >= start_ms:
        return f"+{(wow_ms - start_ms) / 1000.0:.2f}s"
    return f"{wow_ms}ms"


def _default_log_dir() -> Path:
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "scripts" / "run_overlay.py").is_file():
            return parent / "logs"
    return Path.cwd() / "logs"


class _OverlayRecorder:
    """Thread-safe JSONL recorder for live Raid/Domain verification sessions."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self._lock = Lock()
        self._closed = False
        self._fp = None
        self._last_state: dict[str, Any] = {}
        self._last_boss_struct: Any = None
        self._last_boss_ts: float = 0.0
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            self._fp = path.open("a", encoding="utf-8")
            self.write({"type": "session_start", "log_path": str(path)})
        except OSError:
            self._fp = None
            self._closed = True

    def write(self, record: dict[str, Any]) -> None:
        with self._lock:
            if self._closed or self._fp is None:
                return
            payload = {"ts": datetime.now().isoformat(timespec="milliseconds"), **record}
            try:
                self._fp.write(json.dumps(payload, ensure_ascii=False) + "\n")
                self._fp.flush()
            except OSError:
                pass

    def write_state_if_changed(self, key: str, snapshot: dict[str, Any]) -> None:
        if self._last_state.get(key) == snapshot:
            return
        self._last_state[key] = snapshot
        self.write({"type": "state", "key": key, "data": snapshot})

    def write_boss_snapshot(self, struct_key: Any, snapshot: dict[str, Any], active: bool) -> None:
        now = time.monotonic()
        if struct_key != self._last_boss_struct:
            self._last_boss_struct = struct_key
            self._last_boss_ts = now
            self._last_state["combat.boss"] = snapshot
            self.write({"type": "state", "key": "combat.boss", "data": snapshot})
        elif active and (now - self._last_boss_ts) >= 1.0 and self._last_state.get("combat.boss") != snapshot:
            self._last_boss_ts = now
            self._last_state["combat.boss"] = snapshot
            self.write({"type": "state", "key": "combat.boss", "data": snapshot})

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            if self._fp is not None:
                try:
                    self._fp.write(
                        json.dumps(
                            {"ts": datetime.now().isoformat(timespec="milliseconds"), "type": "session_end"},
                            ensure_ascii=False,
                        )
                        + "\n"
                    )
                    self._fp.flush()
                    self._fp.close()
                except OSError:
                    pass
                self._fp = None


class DomainOverlayWindow(QWidget):
    """Frameless, always-on-top, smart click-through Domain Inspector Overlay."""

    TABS = ("Core", "Combat", "World", "Inventory", "Auction", "Raid")
    closed = Signal()

    def __init__(
        self,
        client: WowDomainsClient,
        *,
        opacity: float = 0.88,
        log_path: Path | None = None,
    ) -> None:
        super().__init__(None)
        self._client = client
        self._opacity = max(0.35, min(1.0, opacity))
        self._recorder: _OverlayRecorder | None = _OverlayRecorder(log_path) if log_path is not None else None
        self._click_mode = ClickMode.SMART
        self._dragging = False
        self._drag_offset = QPoint()
        self._prev_hotkeys: dict[str, bool] = {}

        self._core = client.core
        self._combat = client.combat
        self._world = client.world
        self._inv = client.inventory
        self._auction = client.auction
        self._social = client.social

        # Rolling event logs (thread-safe deque appends from WowBridgeClient reader thread)
        self._cast_log: deque[_EventLogLine] = deque(maxlen=6)
        self._combat_log: deque[_EventLogLine] = deque(maxlen=5)
        self._battle_log: deque[_EventLogLine] = deque(maxlen=8)
        self._raid_events: deque[_EventLogLine] = deque(maxlen=10)
        self._raid_battle_log: deque[_EventLogLine] = deque(maxlen=14)
        self._enc_start_wow_ms: int | None = None
        self._ready_check_summary: str = ""
        self._inv_log: deque[_EventLogLine] = deque(maxlen=10)
        self._app_log: deque[_EventLogLine] = deque(maxlen=5)
        self._auction_book: BookDepth | None = None
        self._auction_results = {
            False: AuctionQueryResult("选择操作并提交查询。"),
            True: AuctionQueryResult("交易回执会显示在这里。"),
        }
        self._wow_foreground = WowForeground()
        self._auction_request: _AuctionRequest | None = None
        self._auction_future: Future[AuctionQueryResult] | None = None
        self._auction_stream_hooked = False
        self._auction_closed = False
        for event in (
            "core.app_changed",
            "combat.cast", "combat.state", "combat.encounter", "combat.player_dead",
            "combat.boss_alert", "combat.countdown", "combat.boss_engage",
            "combat.log", "combat.meter_updated", "combat.meter_reset",
            "social.group_changed", "social.raid_target_changed", "social.ready_check",
            "inventory.loot_item", "inventory.loot_money", "inventory.changed",
        ):
            client.on_event(event, self._record_domain_event)

        self._setup_window()
        self._build_ui()
        self._switch_tab(1)  # Default to Combat tab (or Core via Alt+1)

        # 10 Hz data refresh timer
        self._refresh_timer = QTimer(self)
        self._refresh_timer.timeout.connect(self._refresh_all)
        self._refresh_timer.start(100)

        # 33 Hz hit-test click-through & global hotkey poll timer
        self._hit_timer = QTimer(self)
        self._hit_timer.timeout.connect(self._poll_hit_test_and_hotkeys)
        self._hit_timer.start(30)

    # ------------------------------------------------------------------ Setup

    def _setup_window(self) -> None:
        flags = (
            Qt.WindowType.FramelessWindowHint
            | Qt.WindowType.WindowStaysOnTopHint
            | Qt.WindowType.Tool
        )
        self.setWindowFlags(flags)
        if sys.platform == "darwin":
            self.setAttribute(Qt.WidgetAttribute.WA_MacAlwaysShowToolWindow, True)
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground, True)
        self.setAttribute(Qt.WidgetAttribute.WA_ShowWithoutActivating, True)
        self.setWindowOpacity(self._opacity)
        self.resize(470, 560)
        self.move(32, 180)

    def _record_domain_event(self, event: DomainEvent) -> None:
        # This runs on the IPC thread. The Qt refresh timer renders the feed.
        data = event.data
        if not isinstance(data, dict):
            return

        def field(name: str, default: str = "") -> str:
            return escape(str(data.get(name, default)))

        match event.event:
            case "core.app_changed":
                log = self._app_log
                text = f"{field('app_id')} {field('from')}→{field('to')} ({field('reason')})"
            case "combat.cast":
                log = self._cast_log
                text = f"[{field('unit', '?')}] <b>{field('kind')}</b> {field('spell_name')}({field('spell_id', '0')})"
            case "combat.state":
                log = self._combat_log
                text = (
                    "<span style='color:#f87171'>进入战斗</span>" if data.get("entered")
                    else "<span style='color:#4ade80'>脱离战斗</span>"
                )
            case "combat.encounter":
                log = self._combat_log
                phase = str(data.get("phase", ""))
                wow_ms = int(data.get("wow_ms", 0) or 0)
                if phase == "start" and wow_ms > 0:
                    self._enc_start_wow_ms = wow_ms
                elif phase == "end":
                    self._enc_start_wow_ms = None
                extra = ""
                if phase == "end":
                    ok_tag = "击杀" if data.get("success") else "团灭/重置"
                    extra = f" · {ok_tag}"
                gs = int(data.get("group_size", 0) or 0)
                if gs > 0:
                    extra += f" · {gs}人"
                text = f"Encounter {field('phase')}: {field('name')} #{field('encounter_id', '0')}{extra}"
                self._raid_events.appendleft(_EventLogLine(time.strftime("%H:%M:%S"), f"<span style='color:#38bdf8'>{text}</span>"))
            case "combat.player_dead":
                log = self._combat_log
                text = "复活" if data.get("alive") else "死亡"
            case "combat.boss_alert":
                log = self._raid_events
                kind = field("kind")
                sender = field("sender")
                msg = field("text")
                sender_tag = f"<b>{sender}</b>: " if sender else ""
                text = f"<span style='color:#facc15'>[{kind}]</span> {sender_tag}{msg}"
            case "combat.countdown":
                log = self._raid_events
                dur = int(data.get("duration_sec", 0) or 0)
                tot = int(data.get("total_sec", 0) or 0)
                if dur == 0 and tot == 0:
                    text = f"<span style='color:#94a3b8'>倒计时已取消</span> (type={field('timer_type', '0')})"
                else:
                    text = f"<span style='color:#fb923c'>倒计时</span> {dur}/{tot}s (type={field('timer_type', '0')})"
            case "combat.boss_engage":
                log = self._raid_events
                raw_units = data.get("active_units")
                units_txt = escape(", ".join(str(u) for u in raw_units)) if isinstance(raw_units, list) and raw_units else "none"
                text = f"<span style='color:#f472b6'>Boss 交战变更</span> active=[{units_txt}]"
            case "social.group_changed":
                log = self._raid_events
                mode = "团队" if data.get("in_raid") else ("小队" if data.get("in_group") else "单人")
                text = f"<span style='color:#34d399'>队伍变更</span> {mode} {field('size', '0')}人 rev={field('roster_rev', '0')} ({field('reason')})"
            case "social.raid_target_changed":
                log = self._raid_events
                raw_targets = data.get("targets")
                if isinstance(raw_targets, dict) and raw_targets:
                    parts = [
                        f"{_RAID_ICON_LABELS.get(int(v), str(v))}{escape(str(k))}"
                        for k, v in list(raw_targets.items())[:6]
                    ]
                    text = f"<span style='color:#a78bfa'>团队标记</span> " + " ".join(parts)
                else:
                    text = "<span style='color:#a78bfa'>团队标记</span> 已清空"
            case "social.ready_check":
                log = self._raid_events
                phase = str(data.get("phase", ""))
                if phase == "start":
                    dur = int(data.get("duration_sec", 0) or 0)
                    init = field("initiator")
                    text = f"<span style='color:#38bdf8'>就位确认开始</span> {init} ({dur}s)"
                    self._ready_check_summary = f"进行中 ({init}, {dur}s)"
                elif phase == "confirm":
                    ok = data.get("ready")
                    mark = "<span style='color:#4ade80'>✔</span>" if ok else "<span style='color:#f87171'>✘</span>"
                    name = field("name") or field("unit")
                    text = f"就位确认 {mark} {name}"
                    self._ready_check_summary = f"最新: {'✔' if ok else '✘'} {name}"
                else:
                    text = "<span style='color:#94a3b8'>就位确认结束</span>"
                    self._ready_check_summary = "已结束"
            case "combat.log":
                log = self._battle_log
                lost_val = int(data.get("lost", event.lost) or 0)
                lost_tag = f" <span style='color:#f59e0b'>[lost={lost_val}]</span>" if lost_val > 0 else ""
                raw_text = str(data.get("text", ""))
                seq_str = field("seq", str(event.seq))
                text = f"#{seq_str} {escape(raw_text)}{lost_tag}"
                wow_ms = int(data.get("wow_ms", 0) or 0)
                ms_str = _fmt_wow_ms(wow_ms, self._enc_start_wow_ms)
                ms_tag = f"<span style='color:#38bdf8'>{ms_str}</span> " if ms_str else ""
                restored_pairs = self._match_wildcard_restorations(raw_text)
                restore_tag = (
                    " <span style='color:#34d399'>["
                    + ", ".join(f"{escape(tok)}→{escape(full)}" for tok, full in restored_pairs)
                    + "]</span>"
                    if restored_pairs
                    else ""
                )
                self._raid_battle_log.appendleft(
                    _EventLogLine(
                        time.strftime("%H:%M:%S"),
                        f"#{seq_str} {ms_tag}{escape(raw_text)}{lost_tag}{restore_tag}",
                    )
                )
                if self._recorder is not None:
                    rec: dict[str, Any] = {
                        "type": "event",
                        "event": event.event,
                        "domain": event.domain,
                        "capability": event.capability,
                        "seq": event.seq,
                        "lost": event.lost,
                        "received_at_ns": event.received_at_ns,
                        "data": data,
                    }
                    if restored_pairs:
                        rec["restored"] = [{"pattern": tok, "name": full} for tok, full in restored_pairs]
                    self._recorder.write(rec)
                log.appendleft(_EventLogLine(time.strftime("%H:%M:%S"), text))
                return
            case "combat.meter_updated":
                log = self._combat_log
                text = (
                    f"Meter session={field('current_session_id', '0')} "
                    f"done={field('last_completed_session_id', '0')} ({field('reason')})"
                )
            case "combat.meter_reset":
                log = self._combat_log
                text = "Damage Meter 已重置"
            case "inventory.loot_item":
                log = self._inv_log
                text = (
                    f"拾取 item={field('item_id', '0')} x{field('count', '1')} "
                    f"(seq={event.seq}, lost={event.lost})"
                )
            case "inventory.loot_money":
                log = self._inv_log
                text = f"拾取金币 +{_fmt_copper(int(data.get('copper', 0)))}"
            case "inventory.changed":
                log = self._inv_log
                text = f"变更 source={field('source')} rev={field('revision', '0')}"
            case _:
                return
        if self._recorder is not None:
            self._recorder.write({
                "type": "event",
                "event": event.event,
                "domain": event.domain,
                "capability": event.capability,
                "seq": event.seq,
                "lost": event.lost,
                "received_at_ns": event.received_at_ns,
                "data": data,
            })
        log.appendleft(_EventLogLine(time.strftime("%H:%M:%S"), text))

    def _match_wildcard_restorations(self, raw_text: str) -> list[tuple[str, str]]:
        if "?" not in raw_text:
            return []
        try:
            group_state = self._social.group.state
        except Exception:
            return []
        if not group_state.members:
            return []
        hits: list[tuple[str, str]] = []
        seen: set[str] = set()
        for m in _WILDCARD_BRACKET_RE.finditer(raw_text):
            token = m.group(1)
            if token in seen:
                continue
            seen.add(token)
            matched = group_state.match_wildcard_name(token)
            if len(matched) == 1:
                hits.append((token, matched[0].name))
        return hits

    def _update_auction_book(self, book: BookDepth) -> None:
        self._auction_book = book

    # ------------------------------------------------------------------ UI Build

    def _build_ui(self) -> None:
        self.setStyleSheet(
            """
            QWidget#rootContainer {
                background-color: rgba(11, 17, 28, 224);
                border: 1px solid rgba(56, 189, 248, 120);
                border-radius: 8px;
            }
            QFrame#topZone {
                background-color: rgba(15, 23, 42, 242);
                border-top-left-radius: 7px;
                border-top-right-radius: 7px;
                border-bottom: 1px solid rgba(51, 65, 85, 190);
            }
            QFrame#card {
                background-color: rgba(17, 24, 39, 195);
                border: 1px solid rgba(51, 65, 85, 160);
                border-radius: 6px;
            }
            QLabel#titleLabel {
                color: #f8fafc;
                font-size: 12px;
                font-weight: bold;
            }
            QLabel#metaLabel {
                color: #94a3b8;
                font-size: 11px;
            }
            QLabel#sectionTitle {
                color: #38bdf8;
                font-size: 11px;
                font-weight: bold;
            }
            QLabel#bodyText {
                color: #e2e8f0;
                font-size: 11px;
            }
            QPushButton#tabBtn {
                background-color: rgba(30, 41, 59, 170);
                color: #94a3b8;
                border: 1px solid transparent;
                border-radius: 4px;
                padding: 4px 8px;
                font-size: 11px;
                font-weight: bold;
            }
            QPushButton#tabBtn:hover {
                background-color: rgba(51, 65, 85, 220);
                color: #f8fafc;
            }
            QPushButton#tabBtn[active="true"] {
                background-color: rgba(14, 116, 144, 230);
                color: #ffffff;
                border: 1px solid #38bdf8;
            }
            QPushButton#modeBtn {
                background-color: rgba(30, 41, 59, 220);
                color: #38bdf8;
                border: 1px solid rgba(56, 189, 248, 130);
                border-radius: 4px;
                padding: 2px 7px;
                font-size: 10px;
                font-weight: bold;
            }
            QPushButton#closeBtn {
                background-color: transparent;
                color: #94a3b8;
                border: none;
                font-size: 13px;
                font-weight: bold;
                padding: 0 5px;
            }
            QPushButton#closeBtn:hover {
                color: #f87171;
            }
            QPushButton#auctionShowBook {
                color: #bae6fd;
                background-color: #1e293b;
                border: 1px solid #475569;
                border-radius: 4px;
                padding: 2px 8px;
                font-size: 11px;
            }
            QPushButton#auctionShowBook:hover { border-color: #38bdf8; }
            QPushButton#auctionShowBook:disabled { color: #64748b; }
            QTabWidget#auctionActions::pane { border: none; }
            QTabWidget#auctionActions QTabBar::tab {
                color: #cbd5e1;
                background: #1e293b;
                border: 1px solid #334155;
                border-radius: 4px;
                margin-right: 4px;
                margin-bottom: 6px;
                padding: 3px 10px;
                font-size: 11px;
            }
            QTabWidget#auctionActions QTabBar::tab:selected {
                color: #f8fafc;
                background: #155e75;
                border-color: #38bdf8;
            }
            QTableView#auctionResults {
                background-color: #0f172a;
                alternate-background-color: #162238;
                color: #e2e8f0;
                border: 1px solid #334155;
                gridline-color: #334155;
                selection-background-color: #155e75;
                font-size: 11px;
            }
            QTableView#auctionResults QHeaderView::section {
                background-color: #1e293b;
                color: #cbd5e1;
                padding: 4px;
                border: none;
                border-right: 1px solid #334155;
            }
            QScrollBar { background: #0f172a; }
            QScrollBar:vertical { width: 10px; }
            QScrollBar:horizontal { height: 10px; }
            QScrollBar::handle { background: #475569; border-radius: 4px; min-height: 24px; }
            QScrollBar::add-line, QScrollBar::sub-line { width: 0; height: 0; }
            QScrollBar::add-page, QScrollBar::sub-page { background: transparent; }
            """
        )

        outer = QVBoxLayout(self)
        outer.setContentsMargins(0, 0, 0, 0)

        self._container = QWidget(self)
        self._container.setObjectName("rootContainer")
        outer.addWidget(self._container)

        root_layout = QVBoxLayout(self._container)
        root_layout.setContentsMargins(0, 0, 0, 8)
        root_layout.setSpacing(6)

        # ---- Top Interactive Zone (Header + Tab Bar) ----
        self._top_zone = QFrame(self._container)
        self._top_zone.setObjectName("topZone")
        top_layout = QVBoxLayout(self._top_zone)
        top_layout.setContentsMargins(10, 6, 8, 6)
        top_layout.setSpacing(6)

        # Header row
        hdr_row = QHBoxLayout()
        hdr_row.setSpacing(6)
        self._lbl_title = QLabel("WowBridge Domains Overlay")
        self._lbl_title.setObjectName("titleLabel")
        hdr_row.addWidget(self._lbl_title)

        self._lbl_link = QLabel("●")
        self._lbl_link.setObjectName("metaLabel")
        hdr_row.addWidget(self._lbl_link)
        hdr_row.addStretch(1)

        self._btn_mode = QPushButton("智能穿透")
        self._btn_mode.setObjectName("modeBtn")
        self._btn_mode.setToolTip("切换穿透模式 (全局快捷键 Alt+F9)")
        self._btn_mode.clicked.connect(self._cycle_click_mode)
        hdr_row.addWidget(self._btn_mode)

        btn_close = QPushButton("✕")
        btn_close.setObjectName("closeBtn")
        btn_close.clicked.connect(self.close)
        hdr_row.addWidget(btn_close)
        top_layout.addLayout(hdr_row)

        # Tab row
        tab_row = QHBoxLayout()
        tab_row.setSpacing(4)
        self._tab_buttons: list[QPushButton] = []
        for idx, name in enumerate(self.TABS):
            btn = QPushButton(f"{idx + 1}:{name}")
            btn.setObjectName("tabBtn")
            btn.setToolTip(f"切换到 {name} 域 (全局快捷键 Alt+{idx + 1})")
            btn.clicked.connect(lambda _checked=False, i=idx: self._switch_tab(i))
            tab_row.addWidget(btn)
            self._tab_buttons.append(btn)
        top_layout.addLayout(tab_row)

        root_layout.addWidget(self._top_zone)

        # ---- Stacked Domain Pages (Click-through body in Smart & Full modes) ----
        self._stack = QStackedWidget(self._container)
        self._stack.setContentsMargins(8, 2, 8, 0)
        root_layout.addWidget(self._stack, 1)

        self._build_core_page()
        self._build_combat_page()
        self._build_world_page()
        self._build_inventory_page()
        self._build_auction_page()
        self._build_raid_page()

        # Footer hint
        self._lbl_footer = QLabel("数据区鼠标穿透 | 顶部栏可切 Tab/拖拽 | Alt+F9 切穿透 | Alt+1~6 切域")
        self._lbl_footer.setObjectName("metaLabel")
        self._lbl_footer.setAlignment(Qt.AlignmentFlag.AlignCenter)
        root_layout.addWidget(self._lbl_footer)

    def _build_core_page(self) -> None:
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.Shape.NoFrame)
        scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        scroll.setStyleSheet("QScrollArea, QWidget#corePage { background: transparent; }")
        page = QWidget()
        page.setObjectName("corePage")
        lay = QVBoxLayout(page)
        lay.setContentsMargins(8, 2, 8, 2)
        lay.setSpacing(6)

        c1, l1 = _make_section_card("Link & 角色状态 (domain.core)")
        self._core_status = _make_rich_label("等待连接...")
        l1.addWidget(self._core_status)
        lay.addWidget(c1)

        c2, l2 = _make_section_card("游戏交互面板状态 (UI Panels)")
        self._core_ui = _make_rich_label("")
        l2.addWidget(self._core_ui)
        lay.addWidget(c2)

        clients_card, clients_layout = _make_section_card("已连接外部客户端")
        self._core_clients = _make_rich_label("等待守护进程快照…")
        clients_layout.addWidget(self._core_clients)
        lay.addWidget(clients_card)

        lock_card, lock_layout = _make_section_card("全局写锁与 Interactive 租约")
        self._core_write_lock = _make_rich_label("等待守护进程快照…")
        lock_layout.addWidget(self._core_write_lock)
        lay.addWidget(lock_card)

        c3, l3 = _make_section_card("已注册 App 与活跃 Capabilities")
        self._core_apps = _make_rich_label("")
        l3.addWidget(self._core_apps)
        lay.addWidget(c3)

        c4, l4 = _make_section_card("最近 App 状态变更事件")
        self._core_events = _make_rich_label("<span style='color:#64748b'>暂无事件</span>")
        l4.addWidget(self._core_events)
        lay.addWidget(c4)
        lay.addStretch(1)
        scroll.setWidget(page)
        self._stack.addWidget(scroll)

    def _build_combat_page(self) -> None:
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.Shape.NoFrame)
        scroll.setStyleSheet("background: transparent;")

        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(8, 2, 8, 2)
        lay.setSpacing(6)

        # Vitals
        c1, l1 = _make_section_card("Vitals 血量与资源 (combat.vitals · 12.x Secret)")
        self._bar_p_hp = _make_bar("#16a34a")
        self._bar_p_pw = _make_bar("#2563eb")
        self._bar_t_hp = _make_bar("#dc2626")
        self._combat_vitals_meta = _make_rich_label("")
        l1.addWidget(self._bar_p_hp)
        l1.addWidget(self._bar_p_pw)
        l1.addWidget(self._bar_t_hp)
        l1.addWidget(self._combat_vitals_meta)
        lay.addWidget(c1)

        # Casting
        c2, l2 = _make_section_card("Casting 读条与引导 (combat.casting)")
        self._combat_cast_lbl = _make_rich_label("idle")
        self._combat_cast_log = _make_rich_label("")
        l2.addWidget(self._combat_cast_lbl)
        l2.addWidget(self._combat_cast_log)
        lay.addWidget(c2)

        # Cooldowns
        c3, l3 = _make_section_card("Cooldowns 冷却与 GCD (combat.cooldowns)")
        self._combat_cd_lbl = _make_rich_label("")
        l3.addWidget(self._combat_cd_lbl)
        lay.addWidget(c3)

        # Auras
        c4, l4 = _make_section_card("Auras 光环 (combat.auras · 三态完整性)")
        self._combat_auras_lbl = _make_rich_label("")
        l4.addWidget(self._combat_auras_lbl)
        lay.addWidget(c4)

        # Combat Events
        c5, l5 = _make_section_card("Combat Events (combat.events)")
        self._combat_ev_lbl = _make_rich_label("<span style='color:#64748b'>暂无事件</span>")
        l5.addWidget(self._combat_ev_lbl)
        lay.addWidget(c5)

        # Battle Log (combat.log)
        c6, l6 = _make_section_card("Combat Log 战斗记录 (combat.log · |K Glyph)")
        self._combat_log_meta_lbl = _make_rich_label("<span style='color:#64748b'>等待数据...</span>")
        self._combat_log_feed_lbl = _make_rich_label("<span style='color:#64748b'>暂无记录</span>")
        l6.addWidget(self._combat_log_meta_lbl)
        l6.addWidget(self._combat_log_feed_lbl)
        lay.addWidget(c6)

        # Damage Meter (combat.meter)
        c7, l7 = _make_section_card("Damage Meter 统计会话 (combat.meter)")
        self._combat_meter_lbl = _make_rich_label("<span style='color:#64748b'>等待数据...</span>")
        l7.addWidget(self._combat_meter_lbl)
        lay.addWidget(c7)

        lay.addStretch(1)
        scroll.setWidget(page)
        self._stack.addWidget(scroll)

    def _build_world_page(self) -> None:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(8, 2, 8, 2)
        lay.setSpacing(6)

        c1, l1 = _make_section_card("Zone 区域与副本环境 (world.zone)")
        self._world_zone_lbl = _make_rich_label("")
        l1.addWidget(self._world_zone_lbl)
        lay.addWidget(c1)

        c2, l2 = _make_section_card("Nav 实时坐标、朝向与移动态 (world.nav)")
        self._world_nav_lbl = _make_rich_label("")
        l2.addWidget(self._world_nav_lbl)
        lay.addWidget(c2)

        lay.addStretch(1)
        self._stack.addWidget(page)

    def _build_inventory_page(self) -> None:
        page = QWidget()
        lay = QVBoxLayout(page)
        lay.setContentsMargins(8, 2, 8, 2)
        lay.setSpacing(6)

        c1, l1 = _make_section_card("Summary 金币、背包与银行状态 (inventory.summary)")
        self._inv_summary_lbl = _make_rich_label("")
        l1.addWidget(self._inv_summary_lbl)
        lay.addWidget(c1)

        c2, l2 = _make_section_card("实时拾取与资产变更流 (inventory.loot / inventory.items)")
        self._inv_log_lbl = _make_rich_label("<span style='color:#64748b'>暂无拾取或背包变更事件</span>")
        l2.addWidget(self._inv_log_lbl)
        lay.addWidget(c2)

        lay.addStretch(1)
        self._stack.addWidget(page)

    def _build_auction_page(self) -> None:
        self._auction_page = QScrollArea()
        self._auction_page.setWidgetResizable(True)
        self._auction_page.setFrameShape(QFrame.Shape.NoFrame)
        self._auction_page.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self._auction_page.setStyleSheet("QScrollArea { background: transparent; }")

        page = QWidget()
        page.setStyleSheet("QWidget#auctionPage { background: transparent; }")
        page.setObjectName("auctionPage")
        lay = QVBoxLayout(page)
        lay.setContentsMargins(8, 2, 8, 2)
        lay.setSpacing(6)

        c1, l1 = _make_section_card("Auction 拍卖行")
        self._ah_lbl = _make_rich_label("")
        l1.addWidget(self._ah_lbl)
        self._auction_show_book = QPushButton("查看最新盘口")
        self._auction_show_book.setObjectName("auctionShowBook")
        self._auction_show_book.clicked.connect(self._show_latest_auction_book)
        self._auction_show_book.hide()
        l1.addWidget(self._auction_show_book, alignment=Qt.AlignmentFlag.AlignRight)
        lay.addWidget(c1)

        form_card = QFrame()
        form_card.setObjectName("card")
        form_card.setSizePolicy(QSizePolicy.Policy.Preferred, QSizePolicy.Policy.Maximum)
        form_layout = QVBoxLayout(form_card)
        form_layout.setContentsMargins(10, 7, 10, 8)
        self._auction_actions_tabs = QTabWidget()
        self._auction_actions_tabs.setObjectName("auctionActions")
        self._auction_form = AuctionQueryForm()
        self._auction_form.submitted.connect(self._submit_auction_query)
        self._auction_trade_form = AuctionTradeForm()
        self._auction_trade_form.submitted.connect(self._submit_auction_trade)
        self._auction_actions_tabs.addTab(self._auction_form, "查询与盯盘")
        self._auction_actions_tabs.addTab(self._auction_trade_form, "交易")
        form_layout.addWidget(self._auction_actions_tabs)
        lay.addWidget(form_card)

        results_card, results_layout = _make_section_card("操作结果")
        self._auction_message = QLabel("选择操作并提交查询。")
        self._auction_message.setObjectName("bodyText")
        self._auction_message.setTextFormat(Qt.TextFormat.PlainText)
        self._auction_message.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        self._auction_message.setWordWrap(True)
        results_layout.addWidget(self._auction_message)

        self._auction_table = QTableView()
        self._auction_table.setObjectName("auctionResults")
        self._auction_table.setMinimumHeight(116)
        self._auction_table.setAlternatingRowColors(True)
        self._auction_table.setWordWrap(False)
        self._auction_table.verticalHeader().hide()
        self._auction_table.verticalHeader().setDefaultSectionSize(23)
        header = self._auction_table.horizontalHeader()
        header.setSectionResizeMode(QHeaderView.ResizeMode.Interactive)
        header.setResizeContentsPrecision(20)
        header.setMaximumSectionSize(360)
        header.setStretchLastSection(True)
        self._auction_model = _AuctionResultModel(self._auction_table)
        self._auction_table.setModel(self._auction_model)
        self._auction_table.hide()
        results_layout.addWidget(self._auction_table, 1)
        lay.addWidget(results_card, 1)

        self._auction_page.setWidget(page)
        self._auction_page.viewport().setAutoFillBackground(False)
        self._stack.addWidget(self._auction_page)
        self._update_auction_form_sizes(0)
        self._auction_actions_tabs.currentChanged.connect(self._switch_auction_actions)

    def _build_raid_page(self) -> None:
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setFrameShape(QFrame.Shape.NoFrame)
        scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        scroll.setStyleSheet("QScrollArea, QWidget#raidPage { background: transparent; }")

        page = QWidget()
        page.setObjectName("raidPage")
        lay = QVBoxLayout(page)
        lay.setContentsMargins(8, 2, 8, 2)
        lay.setSpacing(6)

        c1, l1 = _make_section_card("身份 · 副本 · 过滤器体检 (Forever 全名 + combat.log)")
        self._raid_health_lbl = _make_rich_label("<span style='color:#64748b'>等待数据...</span>")
        l1.addWidget(self._raid_health_lbl)
        lay.addWidget(c1)

        c2, l2 = _make_section_card("Boss 实时感知 (combat.boss · boss1~5)")
        self._raid_boss_lbl = _make_rich_label("<span style='color:#64748b'>等待数据...</span>")
        l2.addWidget(self._raid_boss_lbl)
        lay.addWidget(c2)

        c3, l3 = _make_section_card("团队花名册 (social.group · 只读)")
        self._raid_group_lbl = _make_rich_label("<span style='color:#64748b'>等待数据...</span>")
        l3.addWidget(self._raid_group_lbl)
        lay.addWidget(c3)

        c4, l4 = _make_section_card("Boss 事件 · 喊话 · 倒计时 (combat.events + social.*)")
        self._raid_events_lbl = _make_rich_label("<span style='color:#64748b'>暂无团本/副本事件</span>")
        l4.addWidget(self._raid_events_lbl)
        lay.addWidget(c4)

        c5, l5 = _make_section_card("战斗日志流 (combat.log · wow_ms + ? 生僻字还原)")
        self._raid_clog_lbl = _make_rich_label("<span style='color:#64748b'>暂无战斗日志</span>")
        l5.addWidget(self._raid_clog_lbl)
        lay.addWidget(c5)

        lay.addStretch(1)
        scroll.setWidget(page)
        self._stack.addWidget(scroll)

    # ------------------------------------------------------------------ Auction Operations

    @staticmethod
    def _auction_trade_unavailable(hub: HubState | None) -> str | None:
        if hub is None:
            return "等待 WoW 插件状态。"
        if "auction.trade" not in hub.active_caps:
            if hub.loaded_domains and "auction" not in hub.loaded_domains:
                return "请在 WoW 中启用 WowBridgeDomains_Auction 插件。"
            return "交易未激活。在 WoW 输入 /wd start demo.auction.trade。"
        if not hub.ui.ah:
            return "请先在 WoW 中打开拍卖行。"
        if hub.combat:
            return "脱离战斗后可提交交易。"
        return None

    def _submit_auction_query(self, operation: str, params: dict[str, Any]) -> None:
        if operation not in _AUCTION_OPERATIONS or self._auction_request:
            return
        try:
            auction_status = self._auction.read.status
        except DomainNotLoadedError:
            self._set_auction_result(False, AuctionQueryResult("请在 WoW 中启用 WowBridgeDomains_Auction 插件。"))
            return
        except CapabilityNotActiveError:
            self._set_auction_result(
                False, AuctionQueryResult("请在 WoW 中运行 /wd start demo.phase1，或单独启动 demo.auction.read。"),
            )
            return
        if auction_status is None or not auction_status.implemented:
            self._set_auction_result(False, AuctionQueryResult("等待运行新版 auction.read 的插件状态。"))
            return
        if not auction_status.open and operation not in ("watch_status", "watch_stop"):
            self._set_auction_result(False, AuctionQueryResult("请先在 WoW 中打开拍卖行。"))
            return
        self._queue_auction_operation(operation, params, trade=False)

    def _submit_auction_trade(self, operation: str, params: dict[str, Any]) -> None:
        if operation not in _AUCTION_TRADE_OPERATIONS or self._auction_request:
            return
        unavailable = self._auction_trade_unavailable(self._core.registry.hub)
        if unavailable:
            self._set_auction_result(True, AuctionQueryResult(unavailable))
            return
        self._queue_auction_operation(
            operation, {**params, "order_id": uuid4().hex, "wait_settled": True}, trade=True,
        )

    def _queue_auction_operation(self, operation: str, params: dict[str, Any], *, trade: bool) -> None:
        status = self._client.bridge.status()
        self._wow_foreground.observe(status.foreground_ok)
        in_game = status.foreground_ok and self._wow_foreground.is_foreground()
        self._auction_request = _AuctionRequest(
            operation, dict(params), time.monotonic() + _AUCTION_FOCUS_TIMEOUT,
            None if in_game else status, trade,
        )
        self._set_auction_running(True)
        self._sync_window_flags()
        self._wow_foreground.restore(int(self.winId()))
        self._set_auction_result(trade, AuctionQueryResult("等待 WoW 前台。若焦点未自动返回，请点击游戏窗口。"))
        self._advance_auction_query(status)

    def _set_auction_running(self, running: bool) -> None:
        self._auction_form.set_running(running)
        self._auction_trade_form.set_running(running)

    def _advance_auction_query(self, status: DaemonStatus) -> None:
        request = self._auction_request
        if request is None:
            return
        if self._auction_future is None:
            if time.monotonic() >= request.deadline:
                self._auction_request = None
                self._set_auction_running(False)
                message = (
                    "等待 WoW 前台或桥接锁定超时，交易未提交。"
                    if request.trade else "等待 WoW 前台或桥接锁定超时，请切回游戏后重新查询。"
                )
                self._set_auction_result(request.trade, AuctionQueryResult(message))
            elif (
                status is not request.status_before_focus and status.lock_state == "locked"
                and status.foreground_ok and self._wow_foreground.is_foreground()
            ):
                if request.trade:
                    hub_error = self._auction_trade_unavailable(self._core.registry.hub)
                    if hub_error:
                        self._auction_request = None
                        self._set_auction_running(False)
                        self._set_auction_result(True, AuctionQueryResult(hub_error))
                        return
                    message = f"正在提交交易并等待服务器回执…\n订单 ID {request.params['order_id']}"
                else:
                    message = "正在查询拍卖行…"
                self._set_auction_result(request.trade, AuctionQueryResult(message))
                self._start_auction_operation(request)

        future = self._auction_future
        if future is None or not future.done():
            return
        self._auction_request = None
        self._auction_future = None
        self._set_auction_running(False)
        try:
            result = future.result()
        except TradeUncertainError as exc:
            result = format_trade_uncertain(exc)
        except Exception as exc:
            if request.trade:
                result = AuctionQueryResult(f"未取得交易回执 · {exc}\n订单 ID {request.params['order_id']}")
            elif request.operation == "dump_market" and isinstance(exc, DomainCallError):
                result = format_dump_error(exc)
            else:
                result = AuctionQueryResult(f"查询失败 · {exc}")
        self._set_auction_result(request.trade, result)

    def _show_latest_auction_book(self) -> None:
        book = self._auction_book
        if book is not None and not self._auction_request:
            self._set_auction_result(False, format_auction_result("book_depth", book))

    def _switch_auction_actions(self, index: int) -> None:
        self._update_auction_form_sizes(index)
        self._show_auction_result(self._auction_results[index == 1])
        self._refresh_auction()
        self._sync_window_flags()

    def _update_auction_form_sizes(self, selected: int) -> None:
        for index, form in enumerate((self._auction_form, self._auction_trade_form)):
            if index == selected:
                form.setSizePolicy(QSizePolicy.Policy.Preferred, QSizePolicy.Policy.Preferred)
            else:
                form.setSizePolicy(QSizePolicy.Policy.Ignored, QSizePolicy.Policy.Ignored)
        self._auction_actions_tabs.updateGeometry()

    def _set_auction_result(self, trade: bool, result: AuctionQueryResult) -> None:
        self._auction_results[trade] = result
        if trade == (self._auction_actions_tabs.currentWidget() is self._auction_trade_form):
            self._show_auction_result(result)
            if trade:
                QTimer.singleShot(0, self._reveal_auction_trade_result)

    def _reveal_auction_trade_result(self) -> None:
        if not self._auction_closed and self._auction_actions_tabs.currentWidget() is self._auction_trade_form:
            target = self._auction_table if self._auction_table.isVisible() else self._auction_message
            self._auction_page.ensureWidgetVisible(target, 0, 12)

    def _show_auction_result(self, result: AuctionQueryResult) -> None:
        self._auction_message.setText(result.summary)
        self._auction_model.set_result(result)
        self._auction_table.setVisible(bool(result.headers))
        if result.headers:
            self._auction_table.resizeColumnsToContents()
            if "卖家" in result.headers:
                column = result.headers.index("卖家")
                self._auction_table.setColumnWidth(column, min(140, self._auction_table.columnWidth(column)))
            self._auction_table.horizontalScrollBar().setValue(0)
            self._auction_table.scrollToTop()

    def _start_auction_operation(self, request: _AuctionRequest) -> None:
        future: Future[AuctionQueryResult] = Future()
        self._auction_future = future

        def run() -> None:
            try:
                future.set_result(self._run_auction_operation(request))
            except Exception as exc:
                future.set_exception(exc)

        # The bridge disconnect wakes pending RPCs. A stalled query must not hold Python open.
        Thread(target=run, name="auction-overlay", daemon=True).start()

    def _run_auction_operation(self, request: _AuctionRequest) -> AuctionQueryResult:
        status = self._client.bridge.status()
        if (
            self._auction_closed or status.lock_state != "locked"
            or not status.foreground_ok or not self._wow_foreground.is_foreground()
        ):
            raise RuntimeError("WoW 已离开前台，请切回游戏后重试。")
        capability = self._auction.trade if request.trade else self._auction.read
        result = getattr(capability, request.operation)(**request.params)
        if request.trade:
            return format_trade_result(result)
        display = format_auction_result(request.operation, result)
        if request.operation == "scan_commodity" and request.params.get("include_details") and result.details_complete is None:
            return replace(display, summary=f"{display.summary} · 当前插件只返回了价格汇总")
        return display

    def closeEvent(self, event: QCloseEvent) -> None:
        if self._auction_closed:
            super().closeEvent(event)
            return
        self._refresh_timer.stop()
        self._hit_timer.stop()
        self._auction_request = None
        self._auction_closed = True
        if self._recorder is not None:
            self._recorder.close()
        super().closeEvent(event)
        if event.isAccepted():
            self.closed.emit()

    # ------------------------------------------------------------------ Tab & Click-Through

    def _switch_tab(self, idx: int) -> None:
        if 0 <= idx < len(self.TABS):
            leaving_auction = self._stack.currentWidget() is self._auction_page and self.TABS[idx] != "Auction"
            self._stack.setCurrentIndex(idx)
            if leaving_auction:
                self._wow_foreground.restore(int(self.winId()))
            for i, btn in enumerate(self._tab_buttons):
                btn.setProperty("active", i == idx)
                btn.style().unpolish(btn)
                btn.style().polish(btn)
            if self.TABS[idx] == "Auction":
                if not self._auction_stream_hooked:
                    self._auction.read.on_book_depth(self._update_auction_book)
                    self._auction_stream_hooked = True
                self._lbl_footer.setText("Alt+F9 切换穿透 · Alt+1~6 切页")
            else:
                self._lbl_footer.setText("数据区鼠标穿透 | 顶部栏可切 Tab/拖拽 | Alt+F9 切穿透 | Alt+1~6 切域")
            self._sync_window_flags()

    def _cycle_click_mode(self) -> None:
        order = (ClickMode.SMART, ClickMode.FULL, ClickMode.INTERACTIVE)
        next_idx = (order.index(self._click_mode) + 1) % len(order)
        self._click_mode = order[next_idx]
        label, color = CLICK_MODE_LABELS[self._click_mode]
        self._btn_mode.setText(label)
        self._btn_mode.setStyleSheet(
            f"QPushButton#modeBtn {{ background-color: rgba(30,41,59,220); color: {color}; "
            f"border: 1px solid {color}; border-radius: 4px; padding: 2px 7px; font-size: 10px; font-weight: bold; }}"
        )
        if self._click_mode == ClickMode.FULL:
            self._wow_foreground.restore(int(self.winId()))
        self._sync_window_flags()

    def _poll_hit_test_and_hotkeys(self) -> None:
        # 1. Global hotkeys: Alt+F9 (cycle click mode), Alt+1..5 (switch tabs)
        if _IS_WIN and _is_key_down(_VK_MENU):
            f9_down = _is_key_down(_VK_F9)
            if f9_down and not self._prev_hotkeys.get("f9", False):
                self._cycle_click_mode()
            self._prev_hotkeys["f9"] = f9_down

            for idx in range(len(self.TABS)):
                key_name = f"tab_{idx}"
                down = _is_key_down(_VK_1 + idx)
                if down and not self._prev_hotkeys.get(key_name, False):
                    self._switch_tab(idx)
                self._prev_hotkeys[key_name] = down
        else:
            self._prev_hotkeys.clear()

        self._sync_window_flags()

    def _sync_window_flags(self) -> None:
        if not _IS_WIN:
            return
        cursor = QCursor.pos()
        auction_visible = self._stack.currentWidget() is self._auction_page
        over_auction = auction_visible and self._auction_page.rect().contains(self._auction_page.mapFromGlobal(cursor))
        if self._click_mode == ClickMode.FULL:
            want_transparent = True
        elif self._click_mode == ClickMode.INTERACTIVE or self._dragging:
            want_transparent = False
        else:
            over_header = self._top_zone.rect().contains(self._top_zone.mapFromGlobal(cursor))
            want_transparent = not (over_header or over_auction)

        auction_form = self._auction_actions_tabs.currentWidget()
        over_input = over_auction and auction_form.rect().contains(auction_form.mapFromGlobal(cursor))
        accept_focus = not (
            want_transparent or not over_input or self._auction_request or self._auction_future
        )
        _apply_win32_overlay_flags(int(self.winId()), want_transparent, accept_focus)

    # Allow dragging the overlay from the top header bar
    def mousePressEvent(self, event: QMouseEvent) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            if self._click_mode == ClickMode.INTERACTIVE or self._top_zone.geometry().contains(event.position().toPoint()):
                self._dragging = True
                self._drag_offset = event.globalPosition().toPoint() - self.frameGeometry().topLeft()
                event.accept()
                return
        super().mousePressEvent(event)

    def mouseMoveEvent(self, event: QMouseEvent) -> None:
        if self._dragging:
            self.move(event.globalPosition().toPoint() - self._drag_offset)
            event.accept()
            return
        super().mouseMoveEvent(event)

    def mouseReleaseEvent(self, event: QMouseEvent) -> None:
        if event.button() == Qt.MouseButton.LeftButton and self._dragging:
            self._dragging = False
            event.accept()
            return
        super().mouseReleaseEvent(event)

    # ------------------------------------------------------------------ Live Data Refresh

    def _refresh_all(self) -> None:
        st = self._client.bridge.status()
        self._wow_foreground.observe(st.foreground_ok)
        self._advance_auction_query(st)
        lock = st.lock_state
        color = "#4ade80" if lock == "locked" else ("#facc15" if lock == "searching" else "#f87171")
        self._lbl_link.setText(
            f"<span style='color:{color}'>● {lock.upper()}</span> "
            f"{st.fps:.0f}fps · CRC {st.crc_pass_rate*100:.0f}% · "
            f"Glyph {'ON' if st.metrics.glyph_available else 'OFF'}"
        )

        if self._recorder is not None:
            self._record_raid_state_snapshots()

        idx = self._stack.currentIndex()
        if idx == 0:
            self._refresh_core()
        elif idx == 1:
            self._refresh_combat()
        elif idx == 2:
            self._refresh_world()
        elif idx == 3:
            self._refresh_inventory()
        elif idx == 4:
            self._refresh_auction()
        elif idx == 5:
            self._refresh_raid()

    def _record_raid_state_snapshots(self) -> None:
        rec = self._recorder
        if rec is None:
            return
        hub = self._core.registry.hub
        if hub is not None:
            rec.write_state_if_changed("core.hub", {
                "character": hub.character,
                "realm": hub.realm,
                "combat": hub.combat,
                "loaded_domains": list(hub.loaded_domains),
                "active_caps": list(hub.active_caps),
            })
        try:
            z = self._world.zone.state
            if z is not None:
                rec.write_state_if_changed("world.zone", {
                    "zone": z.zone,
                    "subzone": z.subzone,
                    "map_id": z.map_id,
                    "instance_name": z.instance_name,
                    "instance_type": z.instance_type,
                    "difficulty_id": z.difficulty_id,
                    "in_instance": z.in_instance,
                })
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass
        try:
            cl = self._combat.log.state
            rec.write_state_if_changed("combat.log_meta", {
                "enabled": cl.enabled,
                "restricted": cl.restricted,
                "filter_index": cl.filter_index,
                "filter_name": cl.filter_name,
                "enabled_events_count": cl.enabled_events_count,
                "unit_icons": cl.unit_icons,
                "timestamp": cl.timestamp,
                "full_text": cl.full_text,
                "unit_braces": cl.unit_braces,
                "spell_braces": cl.spell_braces,
                "item_braces": cl.item_braces,
                "dropped_in_addon": cl.dropped_in_addon,
                "lost_total": cl.lost_total,
                "congestion": cl.congestion,
                "queue_depth": cl.queue_depth if cl.congestion != "ok" or cl.queue_depth >= 10 else 0,
                "queue_peak": cl.queue_peak,
                "queue_lag_ms": cl.queue_lag_ms if cl.congestion != "ok" or cl.queue_lag_ms >= 50 else 0,
                "e2e_lag_p95_ms": cl.e2e_lag_p95_ms if cl.congestion != "ok" else 0,
                "available": cl.available,
                "complete": cl.complete,
            })
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass
        try:
            g = self._social.group.state
            rec.write_state_if_changed("social.group", {
                "in_group": g.in_group,
                "in_raid": g.in_raid,
                "size": g.size,
                "is_leader": g.is_leader,
                "is_assistant": g.is_assistant,
                "roster_rev": g.roster_rev,
                "roster_synced": g.roster_synced,
                "raid_targets": dict(g.raid_targets),
                "marked_units": [
                    {
                        "icon": mu.icon,
                        "unit": mu.unit,
                        "name": mu.name,
                        "hostile": mu.hostile,
                        "dead": mu.dead,
                        "hp": mu.hp,
                        "hp_max": mu.hp_max,
                    }
                    for mu in g.marked_units
                ],
                "members": [
                    {
                        "unit": m.unit,
                        "name": m.name,
                        "short_name": m.short_name,
                        "subgroup": m.subgroup,
                        "class_file": m.class_file,
                        "role": m.role,
                        "raid_role": m.raid_role,
                        "rank": m.rank,
                        "online": m.online,
                        "dead": m.dead,
                        "raid_target_icon": m.raid_target_icon,
                    }
                    for m in g.members
                ],
            })
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass
        try:
            bs = self._combat.boss.state
            struct_key = (
                bs.available,
                bs.complete,
                tuple(
                    (
                        b.unit,
                        b.name,
                        b.target_name,
                        b.raid_target_icon,
                        b.dead,
                        (b.casting.kind, b.casting.spell_name, b.casting.not_interruptible) if b.casting else None,
                        tuple((e.name, e.stacks) for e in b.buffs.entries),
                        tuple((e.name, e.stacks) for e in b.debuffs.entries),
                    )
                    for b in bs.bosses
                ),
            )
            snapshot = {
                "available": bs.available,
                "complete": bs.complete,
                "wow_ms": bs.wow_ms,
                "bosses": [
                    {
                        "unit": b.unit,
                        "name": b.name,
                        "target_name": b.target_name,
                        "raid_target_icon": b.raid_target_icon,
                        "dead": b.dead,
                        "hp": b.hp,
                        "hp_max": b.hp_max,
                        "power": b.power,
                        "power_max": b.power_max,
                        "power_type": b.power_type,
                        "alt_power": b.alt_power,
                        "alt_power_max": b.alt_power_max,
                        "casting": (
                            {
                                "kind": b.casting.kind,
                                "spell_name": b.casting.spell_name,
                                "remaining_sec": b.casting.remaining_sec,
                                "remaining_text": b.casting.remaining_text,
                                "not_interruptible": b.casting.not_interruptible,
                            }
                            if b.casting is not None
                            else None
                        ),
                        "buffs": [
                            {"name": e.name, "stacks": e.stacks, "remaining_text": e.remaining_text}
                            for e in b.buffs.entries
                        ],
                        "debuffs": [
                            {"name": e.name, "stacks": e.stacks, "remaining_text": e.remaining_text}
                            for e in b.debuffs.entries
                        ],
                    }
                    for b in bs.bosses
                ],
            }
            rec.write_boss_snapshot(struct_key, snapshot, bool(bs.bosses))
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass

    def _refresh_core(self) -> None:
        registry = self._core.registry
        clients = []
        for client in registry.external_clients:
            name = escape(client["client_name"])
            role = escape(client["role"] or "未声明")
            apps = escape(", ".join(client["bound_apps"]) or "—")
            domains = escape(", ".join(client["subscribed_domains"]) or "—")
            clients.append(
                f"<b>#{client['client_id']} {name}</b> · {role}"
                f"<br/>绑定 App {apps} · 订阅域 {domains}"
            )
        self._core_clients.setText("<br/>".join(clients) if clients else "暂无外部客户端")

        write_lock = registry.write_lock
        if write_lock is None:
            self._core_write_lock.setText("等待守护进程快照…")
        else:
            holder_id = write_lock["holder_client_id"]
            holder = "空闲" if holder_id is None else (
                f"#{holder_id} {escape(write_lock['holder_name'] or '')}".rstrip()
            )
            self._core_write_lock.setText(
                f"持锁客户端 {holder}<br/>等待队列 {write_lock['queue_len']} · "
                f"Interactive 引用 {write_lock['interactive_refs']}"
            )

        if self._app_log:
            self._core_events.setText("<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in self._app_log))
        hub = registry.hub
        if hub is None:
            self._core_status.setText("<span style='color:#facc15'>等待 domain.core hub 快照...</span>")
            self._core_ui.clear()
            self._core_apps.clear()
            return
        combat_pill = _pill("战斗中", hub.combat, "#ef4444") if hub.combat else _pill("脱战", True, "#334155")
        self._core_status.setText(
            f"角色: <b>{hub.character}</b> {('- ' + hub.realm) if hub.realm else ''}  {combat_pill}<br/>"
            f"已加载域插件 ({len(hub.loaded_domains)}): <span style='color:#38bdf8'>{', '.join(hub.loaded_domains) or '(none)'}</span>"
        )
        ui = hub.ui
        panels = [
            _pill("AH", ui.ah),
            _pill("Mail", ui.mail),
            _pill("Bank", ui.bank),
            _pill("Warband", ui.warband_bank),
            _pill("GuildBank", ui.guild_bank),
            _pill("Vendor", ui.merchant),
            _pill("Prof", ui.profession),
            _pill("Trade", ui.trade),
        ]
        self._core_ui.setText(" ".join(panels))

        app_lines = []
        for aid, summary in sorted(hub.apps.items()):
            app_lines.append(f"• <b>{aid}</b>: {_state_badge(summary.state)}")
        caps_txt = ", ".join(hub.active_caps) if hub.active_caps else "(none)"
        self._core_apps.setText(
            ("<br/>".join(app_lines) if app_lines else "<span style='color:#64748b'>暂无已注册 App</span>")
            + f"<br/><br/><span style='color:#94a3b8'>活跃能力 ({len(hub.active_caps)}):</span> {caps_txt}"
        )

    def _refresh_combat(self) -> None:
        # 1. Vitals
        try:
            v = self._combat.vitals.state
            p = v.player
            if v.available and p.hp is not None and p.hp_max and p.hp_max > 0:
                self._bar_p_hp.setValue(int(max(0.0, min(1.0, p.hp / p.hp_max)) * 1000))
                self._bar_p_hp.setFormat(f"Player HP: {p.hp:,} / {p.hp_max:,} ({p.hp_pct:.1f}%)")
            else:
                self._bar_p_hp.setValue(0)
                self._bar_p_hp.setFormat(f"Player HP: {p.hp if p.hp is not None else '?'}")

            if v.available and p.power is not None and p.power_max and p.power_max > 0:
                self._bar_p_pw.setValue(int(max(0.0, min(1.0, p.power / p.power_max)) * 1000))
                self._bar_p_pw.setFormat(f"Power: {p.power:,} / {p.power_max:,} ({p.power_pct:.1f}%)")
            else:
                self._bar_p_pw.setValue(0)
                self._bar_p_pw.setFormat(f"Power: {p.power if p.power is not None else '?'}")

            if v.target is not None and v.target_exists:
                self._bar_t_hp.show()
                t = v.target
                if t.hp is not None and t.hp_max and t.hp_max > 0:
                    self._bar_t_hp.setValue(int(max(0.0, min(1.0, t.hp / t.hp_max)) * 1000))
                    self._bar_t_hp.setFormat(f"Target HP: {t.hp:,} / {t.hp_max:,} ({t.hp_pct:.1f}%)")
                else:
                    self._bar_t_hp.setValue(0)
                    self._bar_t_hp.setFormat(f"Target HP: {t.hp if t.hp is not None else '?'}")
            else:
                self._bar_t_hp.hide()

            self._combat_vitals_meta.setText(
                f"Combat={v.combat} · Target={v.target_exists}({'敌对' if v.target_hostile else '友好'}) · "
                f"Focus={v.focus_exists} · Glyph complete={_state_badge('OK' if v.complete else 'INCOMPLETE')}"
            )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._bar_t_hp.hide()
            self._bar_p_hp.setFormat("combat.vitals 未激活")
            self._bar_p_pw.setFormat("-")
            self._combat_vitals_meta.setText(f"<span style='color:#f59e0b'>{type(e).__name__}</span>")

        # 2. Casting
        try:
            c = self._combat.casting.state
            if c is None:
                self._combat_cast_lbl.setText("<span style='color:#64748b'>等待数据...</span>")
            elif c.is_busy:
                kind = "EMPOWER" if c.empowered else ("CHANNEL" if c.channeling else "CAST")
                ni = " [不可打断]" if c.not_interruptible else ""
                self._combat_cast_lbl.setText(
                    f"<span style='color:#facc15; font-weight:bold'>▶ {kind}</span> "
                    f"<b>{c.spell_name}</b> (id={c.spell_id}, {c.duration_ms}ms){ni}"
                )
            else:
                tgt = (
                    f" | 目标读条: <span style='color:#f87171'>{c.target_spell_name}({c.target_spell_id})</span>"
                    if c.target_is_casting
                    else ""
                )
                self._combat_cast_lbl.setText(f"<span style='color:#94a3b8'>空闲 (idle)</span>{tgt}")
            if self._cast_log:
                self._combat_cast_log.setText(
                    "<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in list(self._cast_log)[:4])
                )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._combat_cast_lbl.setText(f"<span style='color:#f59e0b'>combat.casting 未激活 ({type(e).__name__})</span>")

        # 3. Cooldowns
        try:
            cd = self._combat.cooldowns.state
            if not cd.available:
                self._combat_cd_lbl.setText("<span style='color:#64748b'>Glyph 不可用</span>")
            else:
                gcd_txt = (
                    f"<span style='color:#facc15; font-weight:bold'>{cd.gcd_remaining_text}</span>"
                    if cd.on_gcd
                    else "<span style='color:#4ade80'>就绪</span>"
                )
                if cd.spells:
                    rows = [
                        f"• <b>{s.name or s.tag}</b> ({s.spell_id or s.tag}): "
                        f"<span style='color:#fb923c'>{s.remaining_text or '?'}</span>"
                        + (f" [{s.charges}层]" if s.charges is not None else "")
                        for s in cd.spells
                    ]
                    cd_body = "<br/>".join(rows)
                else:
                    cd_body = "<span style='color:#4ade80'>无冷却中技能 (全部就绪)</span>"
                self._combat_cd_lbl.setText(f"GCD: {gcd_txt} · complete={cd.complete}<br/>{cd_body}")
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._combat_cd_lbl.setText(f"<span style='color:#f59e0b'>combat.cooldowns 未激活 ({type(e).__name__})</span>")

        # 4. Auras
        try:
            a = self._combat.auras.state
            def _fmt_grp(title: str, g: Any, color: str) -> str:
                if not g.available:
                    return f"<span style='color:#64748b'>{title}: N/A</span>"
                flag = "" if g.complete else " <span style='color:#f59e0b'>[不完整]</span>"
                if not g.entries:
                    return f"<span style='color:{color}'>{title} (0)</span>{flag}: 无"
                items = [
                    f"{e.name}"
                    + (f"x{e.stacks}" if e.stacks and e.stacks > 1 else "")
                    + (f"({e.remaining_text})" if e.remaining_text else "")
                    for e in g.entries[:8]
                ]
                return f"<span style='color:{color}'>{title} ({len(g.entries)})</span>{flag}: " + ", ".join(items)

            lines = [
                _fmt_grp("Player Buffs", a.player_buffs, "#4ade80"),
                _fmt_grp("Player Debuffs", a.player_debuffs, "#f87171"),
                _fmt_grp("Target Buffs", a.target_buffs, "#38bdf8"),
                _fmt_grp("Target Debuffs", a.target_debuffs, "#fb923c"),
            ]
            self._combat_auras_lbl.setText("<br/>".join(lines))
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._combat_auras_lbl.setText(f"<span style='color:#f59e0b'>combat.auras 未激活 ({type(e).__name__})</span>")

        # 5. Combat events
        if self._combat_log:
            self._combat_ev_lbl.setText(
                "<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in self._combat_log)
            )

        # 6. Combat log (combat.log)
        try:
            cl = self._combat.log.state
            braces_txt = (
                f"{'U' if cl.unit_braces else '-'}"
                f"{'S' if cl.spell_braces else '-'}"
                f"{'I' if cl.item_braces else '-'}"
            )
            cong_map = {"ok": ("正常", "#16a34a"), "elevated": ("排队", "#d97706"), "congested": ("拥堵", "#dc2626")}
            c_lbl, c_col = cong_map.get(cl.congestion, ("正常", "#16a34a"))
            self._combat_log_meta_lbl.setText(
                f"过滤器: <b>{escape(cl.filter_name or '-')}</b> (#{cl.filter_index}) · "
                f"{_pill('开启', cl.enabled, '#16a34a')} {_pill(c_lbl, True, c_col)} · 括号={braces_txt} · "
                f"速率={cl.lines_per_sec}/s · 队列={cl.queue_depth}(峰{cl.queue_peak}) · "
                f"延迟={cl.queue_lag_ms}/{cl.e2e_lag_ms}ms(p95 {cl.e2e_lag_p95_ms}ms) · "
                f"丢={cl.lost_total} · seq={cl.last_seq}"
            )
            if self._battle_log:
                self._combat_log_feed_lbl.setText(
                    "<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in self._battle_log)
                )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._combat_log_meta_lbl.setText(f"<span style='color:#f59e0b'>combat.log 未激活 ({type(e).__name__})</span>")

        # 7. Damage meter (combat.meter)
        try:
            dm = self._combat.meter.state
            self._combat_meter_lbl.setText(
                f"{_pill('可用', dm.available, '#16a34a')} {_pill('战斗中', dm.in_combat, '#ef4444')} · "
                f"当前 session_id=<b>{dm.current_session_id}</b> · "
                f"上次完成=<b>{dm.last_completed_session_id}</b> · "
                f"总数={dm.session_count}<br/>"
                f"名称: {escape(dm.current_session_name or '-')}"
            )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._combat_meter_lbl.setText(f"<span style='color:#f59e0b'>combat.meter 未激活 ({type(e).__name__})</span>")

    def _refresh_world(self) -> None:
        try:
            z = self._world.zone.state
            if z is None:
                self._world_zone_lbl.setText("<span style='color:#64748b'>等待数据...</span>")
            else:
                self._world_zone_lbl.setText(
                    f"区域: <b>{z.zone}</b> / {z.subzone or '-'} (Map #{z.map_id})<br/>"
                    f"副本: {z.instance_name or '-'} · 类型={z.instance_type} · 难度={z.difficulty_id}<br/>"
                    f"{_pill('休息区', z.resting, '#38bdf8')} {_pill('室内', z.indoors, '#a78bfa')} {_pill('副本内', z.in_instance, '#f59e0b')}"
                )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._world_zone_lbl.setText(f"<span style='color:#f59e0b'>world.zone 未激活 ({type(e).__name__})</span>")

        try:
            n = self._world.nav.state
            if n is None:
                self._world_nav_lbl.setText("<span style='color:#64748b'>等待数据...</span>")
            else:
                xy = f"({n.pos_x:.2f}, {n.pos_y:.2f})" if n.pos_x is not None and n.pos_y is not None else "(副本屏蔽)"
                flags = " ".join(
                    [
                        _pill("移动中", n.moving, "#4ade80"),
                        _pill("坐骑", n.mounted, "#38bdf8"),
                        _pill("飞行", n.flying, "#a78bfa"),
                        _pill("驭空术", n.skyriding, "#f472b6"),
                        _pill("游泳", n.swimming, "#06b6d4"),
                        _pill("坠落", n.falling, "#f87171"),
                    ]
                )
                self._world_nav_lbl.setText(
                    f"坐标: <span style='font-size:14px; color:#38bdf8; font-weight:bold'>{xy}</span><br/>"
                    f"朝向: {_fmt_facing(n.facing)}<br/>"
                    f"移速: <b>{n.speed:.1f}</b> 码/秒<br/><br/>{flags}"
                )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._world_nav_lbl.setText(f"<span style='color:#f59e0b'>world.nav 未激活 ({type(e).__name__})</span>")

    def _refresh_inventory(self) -> None:
        try:
            s = self._inv.summary.state
            if s is None:
                self._inv_summary_lbl.setText("<span style='color:#64748b'>等待数据...</span>")
            else:
                used = s.total_slots - s.free_slots
                self._inv_summary_lbl.setText(
                    f"金币: {_fmt_copper(s.copper)}<br/>"
                    f"常规背包: <b>{s.free_slots} 空位</b> / {s.total_slots} 格 (已用 {used})<br/>"
                    f"材料包: <b>{s.reagent_free} 空位</b> / {s.reagent_total} 格<br/><br/>"
                    f"{_pill('角色银行', s.bank_open)} {_pill('战团银行', s.warband_bank_open)} {_pill('公会银行', s.guild_bank_open)}"
                )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._inv_summary_lbl.setText(f"<span style='color:#f59e0b'>inventory.summary 未激活 ({type(e).__name__})</span>")

        if self._inv_log:
            self._inv_log_lbl.setText(
                "<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in self._inv_log)
            )

    def _refresh_auction(self) -> None:
        hub = self._core.registry.hub
        self._auction_trade_form.set_availability(self._auction_trade_unavailable(hub) or "拍卖行已打开，可提交交易。")
        loaded = hub is not None and "auction" in hub.loaded_domains
        has_book = False
        try:
            st = self._auction.read.status
            if st is None:
                body = "等待 auction.read 状态..."
            elif not st.implemented:
                body = "正在使用一期 auction.read 插件"
            else:
                self._auction_book = self._auction_book if st.watching else None
                operation = {0: "空闲", 1: "全量快照", 2: "查询", 3: "清单", 4: "交易"}.get(st.busy_op, "繁忙")
                if st.busy_op == 1:
                    phase = {1: "排队等待发送", 2: "等待游戏返回", 3: "处理挂单", 4: "发送结果"}.get(st.dump_phase)
                    if phase:
                        operation += f" · {phase}"
                        if st.dump_total > 0:
                            operation += f" · 原始挂单 {st.dump_processed:,}/{st.dump_total:,} 条"
                cooldown = "就绪" if st.replicate_ready else (f"{st.replicate_cd_sec}s" if st.replicate_cd_sec else "不可用")
                watch = "未启动"
                if st.watching:
                    stage = "暂停" if st.watch_paused else "运行"
                    watch = f"{stage} · 第 {st.watch_round} 轮 · {st.watch_cursor}/{st.watch_cycle_len}"
                body = (
                    f"{_pill('拍卖行打开', st.open)} {_pill('限流', st.throttled)} · {operation}<br/>"
                    f"自有挂单 {st.owned_count} · 全量快照 {cooldown}<br/>"
                    f"盯盘 {watch}"
                )
                book = self._auction_book
                if book is not None and st.open:
                    has_book = True
                    prices = [tier.unit_price for tier in book.tiers] or [
                        listing.buyout for listing in book.listings if listing.buyout > 0
                    ]
                    price = _fmt_copper(min(prices)) if prices else "无一口价"
                    body += f"<br/>最新盘口 #{book.item_id} · 数量 {book.total_qty} · 最低 {price}"
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._auction_book = None
            body = f"<span style='color:#f59e0b'>auction.read 未激活 ({type(e).__name__})</span>"
        self._ah_lbl.setText(
            f"域插件已加载: {_pill('WowBridgeDomains_Auction', loaded)}<br/><br/>{body}"
        )
        self._auction_show_book.setVisible(has_book and self._auction_actions_tabs.currentWidget() is self._auction_form)
        self._auction_show_book.setEnabled(self._auction_request is None and self._auction_future is None)

    def _refresh_raid(self) -> None:
        # 1. Identity + Instance + Combat Log filter health check
        health_lines: list[str] = []
        hub = self._core.registry.hub
        if hub is not None:
            combat_pill = _pill("战斗中", hub.combat, "#ef4444") if hub.combat else _pill("脱战", True, "#334155")
            social_ok = "social" in hub.loaded_domains
            char_html = f"<b>{escape(hub.character or '-')}</b>"
            if hub.realm:
                char_html += f" <span style='color:#94a3b8'>- {escape(hub.realm)}</span>"
            health_lines.append(f"角色: {char_html} {combat_pill} {_pill('Social插件', social_ok, '#0284c7')}")
        else:
            health_lines.append("<span style='color:#facc15'>等待 domain.core hub 快照...</span>")

        try:
            z = self._world.zone.state
            if z is not None:
                inst = escape(z.instance_name or z.zone or "-")
                health_lines.append(
                    f"副本/区域: <b>{inst}</b> · 类型={escape(z.instance_type)} · 难度={z.difficulty_id}"
                )
        except (DomainNotLoadedError, CapabilityNotActiveError):
            pass

        try:
            cl = self._combat.log.state
            all_braces = cl.unit_braces and cl.spell_braces and cl.item_braces
            braces_str = (
                f"{'U' if cl.unit_braces else '·'}"
                f"{'S' if cl.spell_braces else '·'}"
                f"{'I' if cl.item_braces else '·'}"
            )
            warns: list[str] = []
            if cl.timestamp:
                warns.append("建议关时间戳")
            if cl.full_text:
                warns.append("建议关完整文本")
            if cl.dropped_in_addon > 0:
                warns.append(f"addon丢行={cl.dropped_in_addon}")
            warn_html = (
                " <span style='color:#f59e0b'>[" + " · ".join(warns) + "]</span>"
                if warns
                else ""
            )
            cong_map = {"ok": ("流畅", "#16a34a"), "elevated": ("排队", "#d97706"), "congested": ("拥堵", "#dc2626")}
            c_lbl, c_col = cong_map.get(cl.congestion, ("流畅", "#16a34a"))
            health_lines.append(
                f"日志: <b>{escape(cl.filter_name or '-')}</b> (#{cl.filter_index}) "
                f"{_pill('括号 ' + braces_str, all_braces, '#16a34a')} "
                f"{_pill(c_lbl, True, c_col)} · "
                f"事件={cl.enabled_events_count} · seq={cl.last_seq} · "
                f"glyph={'OK' if (cl.available and cl.complete) else f'{cl.available}/{cl.complete}'}"
                f"{warn_html}"
            )
            health_lines.append(
                f"传输: <b>{cl.lines_per_sec}</b> 条/s · 队列={cl.queue_depth}(峰{cl.queue_peak}) · "
                f"插件延迟={cl.queue_lag_ms}ms · E2E={cl.e2e_lag_ms}ms(p95 {cl.e2e_lag_p95_ms}ms) · "
                f"累计丢行={cl.lost_total}"
            )
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            health_lines.append(f"<span style='color:#f59e0b'>combat.log 未激活 ({type(e).__name__})</span>")
        if self._recorder is not None:
            health_lines.append(
                f"<span style='color:#64748b'>本地存档: {escape(self._recorder.path.name)}</span>"
            )
        self._raid_health_lbl.setText("<br/>".join(health_lines))

        # 2. Bosses (combat.boss)
        try:
            bs = self._combat.boss.state
            if not bs.bosses:
                status_tag = f"avail={bs.available} complete={bs.complete}"
                self._raid_boss_lbl.setText(
                    f"<span style='color:#94a3b8'>当前无活跃 boss1~5 单位 ({status_tag})</span><br/>"
                    "<span style='color:#64748b'>进入 5人/10人/团本 Boss 战后自动展示血量、一仇、读条与光环</span>"
                )
            else:
                boss_blocks: list[str] = []
                for b in bs.bosses:
                    hp_pct = f"{b.hp_pct:.1f}%" if b.hp_pct is not None else "?"
                    hp_str = (
                        f"{b.hp:,}/{b.hp_max:,} ({hp_pct})"
                        if b.hp is not None and b.hp_max
                        else (str(b.hp) if b.hp is not None else "?")
                    )
                    pw_str = ""
                    if b.power is not None and b.power_max and b.power_max > 0:
                        pw_pct = f"{b.power_pct:.0f}%" if b.power_pct is not None else "?"
                        pw_str = f" · 能量 {b.power:,}/{b.power_max:,} ({pw_pct})"
                    if b.alt_power is not None and b.alt_power_max:
                        pw_str += f" · Alt {b.alt_power}/{b.alt_power_max}"
                    dead_pill = " " + _pill("已击杀", True, "#64748b") if b.dead else ""
                    b_icon = (
                        f"<span style='color:#facc15'>{_RAID_ICON_LABELS.get(b.raid_target_icon, '')}</span>"
                        if b.raid_target_icon
                        else ""
                    )
                    tgt_str = f" · 一仇: <span style='color:#facc15'>{escape(b.target_name)}</span>" if b.target_name else ""
                    lines = [
                        f"<b style='color:#f87171'>[{escape(b.unit)}] {b_icon}{escape(b.name or '?')}</b>{dead_pill}{tgt_str}",
                        f"HP: <span style='color:#4ade80'>{hp_str}</span>{pw_str}",
                    ]
                    if b.casting is not None:
                        c = b.casting
                        kind = "CHANNEL" if c.kind == "channel" else "CAST"
                        rem = c.remaining_text or (f"{c.remaining_sec:.1f}s" if c.remaining_sec is not None else "")
                        ni = " <span style='color:#ef4444'>[不可打断]</span>" if c.not_interruptible else ""
                        lines.append(
                            f"<span style='color:#fb923c'>▶ {kind}</span> "
                            f"<b>{escape(c.spell_name or '?')}</b>"
                            + (f" ({escape(rem)})" if rem else "")
                            + ni
                        )
                    if b.buffs.entries:
                        b_items = ", ".join(
                            f"{escape(e.name)}"
                            + (f"x{e.stacks}" if e.stacks and e.stacks > 1 else "")
                            + (f"({escape(e.remaining_text)})" if e.remaining_text else "")
                            for e in b.buffs.entries[:6]
                        )
                        lines.append(f"<span style='color:#38bdf8'>Buff({len(b.buffs.entries)})</span>: {b_items}")
                    if b.debuffs.entries:
                        d_items = ", ".join(
                            f"{escape(e.name)}"
                            + (f"x{e.stacks}" if e.stacks and e.stacks > 1 else "")
                            + (f"({escape(e.remaining_text)})" if e.remaining_text else "")
                            for e in b.debuffs.entries[:6]
                        )
                        lines.append(f"<span style='color:#fb923c'>Debuff({len(b.debuffs.entries)})</span>: {d_items}")
                    boss_blocks.append("<br/>".join(lines))
                meta = f"<span style='color:#64748b'>活跃={len(bs.bosses)} · complete={bs.complete}</span>"
                self._raid_boss_lbl.setText(meta + "<br/>" + "<br/>".join(boss_blocks))
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._raid_boss_lbl.setText(
                f"<span style='color:#f59e0b'>combat.boss 未激活 ({type(e).__name__})</span><br/>"
                "<span style='color:#64748b'>在 WoW 输入 /wd start demo.raid 或 /wd cap on combat.boss</span>"
            )

        # 3. Group roster (social.group)
        try:
            g = self._social.group.state
            mode_txt = "团队" if g.in_raid else ("小队" if g.in_group else "单人")
            lead_txt = ""
            if g.is_leader:
                lead_txt = " " + _pill("团长", True, "#eab308")
            elif g.is_assistant:
                lead_txt = " " + _pill("助理", True, "#0ea5e9")
            rc_txt = f" · 就位: {self._ready_check_summary}" if self._ready_check_summary else ""
            extra_rt = [
                f"{_RAID_ICON_LABELS.get(int(v), str(v))}{escape(k)}"
                for k, v in g.raid_targets.items()
                if k in ("target", "focus") or (not g.members and k == "player")
            ]
            rt_txt = (
                " · 标记: <span style='color:#facc15'>" + " ".join(extra_rt) + "</span>"
                if extra_rt
                else ""
            )
            header = (
                f"{_pill(mode_txt, g.in_group or g.in_raid, '#0284c7')} "
                f"<b>{g.size}人</b> · rev={g.roster_rev} · "
                f"{_pill('已同步', g.roster_synced, '#16a34a')}{lead_txt}{rt_txt}{rc_txt}"
            )
            if not g.members:
                body = "<span style='color:#64748b'>暂无队伍成员（组队后自动同步，或 /wd cap on social.group）</span>"
            else:
                sorted_members = sorted(g.members, key=lambda m: (m.subgroup, m.unit))
                entries: list[str] = []
                for m in sorted_members[:25]:
                    color = _CLASS_COLORS.get(m.class_file.upper(), "#e2e8f0")
                    role_info = _ROLE_LABELS.get(m.role.upper())
                    role_html = (
                        f"<span style='color:{role_info[1]}; font-weight:bold'>[{role_info[0]}]</span>"
                        if role_info
                        else ""
                    )
                    icon_html = (
                        f"<span style='color:#facc15'>{_RAID_ICON_LABELS.get(m.raid_target_icon, '')}</span>"
                        if m.raid_target_icon
                        else ""
                    )
                    flags = ""
                    if not m.online:
                        flags += "<span style='color:#64748b'>[离线]</span>"
                    elif m.dead:
                        flags += "<span style='color:#ef4444'>[死]</span>"
                    name_html = f"<span style='color:{color}'>{escape(m.name)}</span>"
                    entries.append(f"<span style='color:#64748b'>G{m.subgroup}</span>{role_html}{icon_html}{name_html}{flags}")
                if len(sorted_members) > 10:
                    # Pack two members per line for 10+ / 40-man raids
                    rows = [
                        " &nbsp;|&nbsp; ".join(entries[i : i + 2])
                        for i in range(0, len(entries), 2)
                    ]
                    if len(sorted_members) > 25:
                        rows.append(f"<span style='color:#64748b'>… 其余 {len(sorted_members) - 25} 人省略</span>")
                    body = "<br/>".join(rows)
                else:
                    body = "<br/>".join(entries)
            marked_line = ""
            member_units = {m.unit for m in g.members}
            non_member_marked = [mu for mu in g.marked_units if mu.unit not in member_units]
            if non_member_marked:
                parts: list[str] = []
                for mu in non_member_marked:
                    sym = _RAID_ICON_LABELS.get(mu.icon, f"#{mu.icon}")
                    color = "#f87171" if mu.hostile else "#38bdf8"
                    pct_txt = f"({mu.hp_pct:.0f}%)" if mu.hp_pct is not None else ""
                    dead_txt = "[死]" if mu.dead else ""
                    label = escape(mu.name or mu.unit)
                    parts.append(f"<span style='color:#facc15'>{sym}</span><span style='color:{color}'>{label}{pct_txt}{dead_txt}</span>")
                marked_line = "<br/><span style='color:#94a3b8'>场上标记:</span> " + " · ".join(parts)
            self._raid_group_lbl.setText(f"{header}{marked_line}<br/>{body}")
        except (DomainNotLoadedError, CapabilityNotActiveError) as e:
            self._raid_group_lbl.setText(
                f"<span style='color:#f59e0b'>social.group 未激活 ({type(e).__name__})</span><br/>"
                "<span style='color:#64748b'>启用 WowBridgeDomains_Social 插件并运行 /wd start demo.raid</span>"
            )

        # 4. Raid events
        if self._raid_events:
            self._raid_events_lbl.setText(
                "<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in self._raid_events)
            )

        # 5. Combat log feed (with wow_ms & ? restoration)
        if self._raid_battle_log:
            self._raid_clog_lbl.setText(
                "<br/>".join(f"<span style='color:#64748b'>[{x.ts}]</span> {x.text}" for x in self._raid_battle_log)
            )


def main(argv: list[str] | None = None) -> int:
    tab_choices = [t.lower() for t in DomainOverlayWindow.TABS]
    parser = argparse.ArgumentParser(description="Live click-through Overlay for wow-bridge-domains")
    parser.add_argument("--opacity", type=float, default=0.88, help="Window opacity 0.35..1.0 (default 0.88)")
    parser.add_argument("--tab", type=str, default="combat", choices=tab_choices)
    parser.add_argument("--log-dir", type=str, default="", help="Directory for auto-saved JSONL session logs")
    parser.add_argument("--no-log", action="store_true", help="Disable automatic local JSONL logging")
    args = parser.parse_args(argv)

    log_path: Path | None = None
    if not args.no_log:
        if args.log_dir:
            log_dir = Path(args.log_dir)
            log_path = log_dir / f"overlay_{datetime.now().strftime('%Y%m%d_%H%M%S')}.jsonl"
        elif os.environ.get("QT_QPA_PLATFORM") != "offscreen":
            log_dir = _default_log_dir()
            log_path = log_dir / f"overlay_{datetime.now().strftime('%Y%m%d_%H%M%S')}.jsonl"
    if log_path is not None:
        sys.stderr.write(f"[overlay] recording session log -> {log_path}\n")
        sys.stderr.flush()

    with WowDomainsClient(
        client_name="domain-inspector", domains=["*"], low_level=False,
        role="overlay", push_min_interval_ms=50,
    ) as client:
        app = QApplication.instance() or QApplication(sys.argv)
        app.setFont(QFont("Microsoft YaHei UI", 9))
        win = DomainOverlayWindow(client, opacity=args.opacity, log_path=log_path)
        win._switch_tab(tab_choices.index(args.tab))
        # Qt tool windows may close without causing the application to quit.
        win.closed.connect(app.quit)

        interrupted = False

        def request_interrupt(_signum: int, _frame: Any) -> None:
            nonlocal interrupted
            interrupted = True

        def check_interrupt() -> None:
            if interrupted:
                app.exit(130)

        # Enter Python periodically even when Qt has no window events to dispatch.
        interrupt_timer = QTimer(app)
        interrupt_timer.timeout.connect(check_interrupt)
        previous_handler = signal.signal(signal.SIGINT, request_interrupt)
        try:
            interrupt_timer.start(100)
            win.show()
            return int(app.exec())
        finally:
            interrupt_timer.stop()
            win.close()
            signal.signal(signal.SIGINT, previous_handler)


if __name__ == "__main__":
    raise SystemExit(main())

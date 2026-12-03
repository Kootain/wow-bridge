"""Editable inputs for the auction read operations in the live overlay."""

from __future__ import annotations

import re
from collections.abc import Callable
from typing import Any, Literal

from PySide6.QtCore import Qt, Signal
from PySide6.QtWidgets import (
    QCheckBox,
    QComboBox,
    QFormLayout,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPlainTextEdit,
    QPushButton,
    QSpinBox,
    QVBoxLayout,
    QWidget,
)

from wow_domains.auction import WatchItemSpec


_MAX_INT = 2**31 - 1
_MIN_INT = -(2**31)


def _integer(text: str, label: str, low: int, high: int) -> int:
    try:
        value = int(text)
    except ValueError:
        raise ValueError(f"{label}必须是整数。") from None
    if not low <= value <= high:
        raise ValueError(f"{label}应在 {low} 到 {high} 之间。")
    return value


def _numbers(text: str, label: str, low: int, high: int) -> list[int]:
    tokens = re.split(r"[\s,，]+", text.strip())
    return [_integer(token, label, low, high) for token in tokens if token]


def _spin(low: int, high: int, value: int) -> QSpinBox:
    field = QSpinBox()
    field.setRange(low, high)
    field.setValue(value)
    field.setKeyboardTracking(False)
    return field


def _line(placeholder: str, tooltip: str = "") -> QLineEdit:
    field = QLineEdit()
    field.setPlaceholderText(placeholder)
    field.setToolTip(tooltip or placeholder)
    return field


def _watch_items(text: str) -> list[WatchItemSpec]:
    items: list[WatchItemSpec] = []
    seen: set[int] = set()
    defaults = ["1", "commodity", "20", "0", "0", "0"]
    for line_number, line in enumerate(text.splitlines(), 1):
        columns = line.split()
        if not columns:
            continue
        if len(columns) > 7:
            raise ValueError(f"盯盘清单第 {line_number} 行最多填写 7 项。")
        columns.extend(defaults[len(columns) - 1:])
        raw_id, weight, kind_text, top_n, level, suffix, species = columns
        prefix = f"第 {line_number} 行"
        item_id = _integer(raw_id, f"{prefix}物品 ID", 1, _MAX_INT)
        if item_id in seen:
            raise ValueError(f"{prefix}物品 ID {item_id} 已填写。")
        seen.add(item_id)
        kind: Literal["commodity", "item"] = "commodity"
        if kind_text.lower() == "item":
            kind = "item"
        elif kind_text.lower() != "commodity":
            raise ValueError(f"{prefix}类型应为 commodity 或 item。")
        items.append(WatchItemSpec(
            item_id=item_id,
            weight=_integer(weight, f"{prefix}权重", 1, 5),
            kind=kind,
            top_n=_integer(top_n, f"{prefix}深度", 1, 100),
            item_level=_integer(level, f"{prefix}物品等级", 0, _MAX_INT),
            item_suffix=_integer(suffix, f"{prefix}后缀 ID", _MIN_INT, _MAX_INT),
            battle_pet_species_id=_integer(species, f"{prefix}宠物种族 ID", 0, _MAX_INT),
        ))
    if not 1 <= len(items) <= 64:
        raise ValueError("盯盘清单应包含 1 到 64 个物品。")
    return items


class AuctionQueryForm(QWidget):
    """Collect and validate keyword arguments for AuctionRead in the UI thread."""

    submitted = Signal(str, dict)

    def __init__(self, parent: QWidget | None = None) -> None:
        super().__init__(parent)
        self._pages: dict[str, QWidget] = {}
        self._collectors: dict[str, Callable[[], dict[str, Any]]] = {}

        self.setStyleSheet("""
            QLabel, QCheckBox { color: #e2e8f0; font-size: 11px; }
            QLineEdit, QSpinBox, QPlainTextEdit, QComboBox {
                color: #f8fafc; background-color: #0f172a;
                border: 1px solid #475569; border-radius: 4px;
                padding: 2px 5px; font-size: 11px;
            }
            QLineEdit:focus, QSpinBox:focus, QPlainTextEdit:focus, QComboBox:focus {
                border-color: #38bdf8;
            }
            QComboBox QAbstractItemView {
                color: #e2e8f0; background-color: #0f172a;
                selection-color: #ffffff; selection-background-color: #155e75;
            }
            QLabel#auctionFormError { color: #fca5a5; }
            QPushButton#auctionSubmit {
                color: #e0f2fe; background-color: #155e75;
                border: 1px solid #0891b2; border-radius: 4px;
                padding: 3px 12px; font-size: 11px; font-weight: bold;
            }
            QPushButton#auctionSubmit:hover { background-color: #0e7490; }
            QPushButton#auctionSubmit:disabled {
                color: #94a3b8; background-color: #1e293b; border-color: #475569;
            }
        """)

        self._layout = QVBoxLayout(self)
        self._layout.setContentsMargins(0, 0, 0, 0)
        self._layout.setSpacing(5)

        self._method = QComboBox()
        self._method.setAccessibleName("拍卖行读取操作")
        self._layout.addWidget(self._method)

        self._add_commodity()
        self._add_item()
        self._add_browse()
        self._add_list("owned_list", "自有挂单")
        self._add_list("bids_list", "当前竞价")
        self._add_dump()
        self._add_watch()
        self._add_page("watch_status", "读取盯盘状态", dict)
        self._add_page("watch_stop", "停止盯盘", dict)

        self._error = QLabel()
        self._error.setObjectName("auctionFormError")
        self._error.setTextFormat(Qt.TextFormat.PlainText)
        self._error.setWordWrap(True)
        self._error.hide()

        self._submit_button = QPushButton()
        self._submit_button.setObjectName("auctionSubmit")
        self._submit_button.clicked.connect(self._submit)

        actions = QHBoxLayout()
        actions.setSpacing(6)
        actions.addWidget(self._error, 1)
        actions.addWidget(self._submit_button, alignment=Qt.AlignmentFlag.AlignRight)
        self._layout.addLayout(actions)

        self._method.currentIndexChanged.connect(self._select_method)
        self._select_method()

    def _add_page(
        self, operation: str, label: str, collector: Callable[[], dict[str, Any]]
    ) -> QFormLayout:
        page = QWidget()
        form = QFormLayout(page)
        form.setContentsMargins(0, 0, 0, 0)
        form.setHorizontalSpacing(8)
        form.setVerticalSpacing(4)
        form.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.AllNonFixedFieldsGrow)
        form.setRowWrapPolicy(QFormLayout.RowWrapPolicy.WrapLongRows)
        self._pages[operation] = page
        self._collectors[operation] = collector
        self._method.addItem(label, operation)
        self._layout.addWidget(page)
        page.hide()
        return form

    def _add_commodity(self) -> None:
        item = _line("物品 ID")
        tiers = _spin(1, 1000, 50)
        details = QCheckBox("显示原始结果中的卖家和到期信息")
        details.setChecked(True)

        def parameters() -> dict[str, Any]:
            return {
                "item_id": _integer(item.text(), "物品 ID", 1, _MAX_INT),
                "max_tiers": tiers.value(),
                "include_details": details.isChecked(),
            }

        form = self._add_page("scan_commodity", "商品价格档", parameters)
        form.addRow("物品 ID", item)
        form.addRow("价格档数", tiers)
        form.addRow(details)
        item.returnPressed.connect(self._submit)

    def _add_item(self) -> None:
        item = _line("物品 ID")
        level = _spin(0, _MAX_INT, 0)
        suffix = _spin(_MIN_INT, _MAX_INT, 0)
        species = _spin(0, _MAX_INT, 0)
        limit = _spin(1, 10000, 100)

        def parameters() -> dict[str, Any]:
            return {
                "item_id": _integer(item.text(), "物品 ID", 1, _MAX_INT),
                "item_level": level.value(),
                "item_suffix": suffix.value(),
                "battle_pet_species_id": species.value(),
                "max_results": limit.value(),
            }

        form = self._add_page("scan_item", "单件物品挂单", parameters)
        for label, field in (
            ("物品 ID", item), ("物品等级", level), ("物品后缀 ID", suffix),
            ("宠物种族 ID", species), ("结果上限", limit),
        ):
            form.addRow(label, field)
        item.returnPressed.connect(self._submit)

    def _add_browse(self) -> None:
        search = _line("留空时不限物品名称")
        search.setMaxLength(255)
        filters = _line("筛选 ID，用空格或逗号分隔")
        category = _line("分类 ID [子类 ID] [装备栏 ID]")
        pages = _spin(0, 1000, 5)
        pages.setSpecialValueText("全部")
        pages.setToolTip("填 0 获取服务器返回的全部浏览页")

        def parameters() -> dict[str, Any]:
            text = search.text().strip()
            if len(text.encode("utf-8")) > 255:
                raise ValueError("搜索词最多可用 255 个 UTF-8 字节。")
            selected = _numbers(filters.text(), "筛选 ID", 0, 255)
            if len(selected) > 32:
                raise ValueError("最多可填写 32 个筛选 ID。")
            classes = _numbers(category.text(), "分类 ID", 0, 255)
            if len(classes) > 3:
                raise ValueError("分类最多包含分类、子类和装备栏三个 ID。")
            class_filter = dict(zip(("class_id", "subclass_id", "inventory_type"), classes))
            return {
                "search_text": text,
                "filters": selected or None,
                "category": class_filter or None,
                "max_pages": pages.value() or None,
            }

        form = self._add_page("scan_browse", "浏览拍卖行", parameters)
        for label, field in (("搜索词", search), ("筛选", filters), ("分类", category), ("页数上限", pages)):
            form.addRow(label, field)
        search.returnPressed.connect(self._submit)

    def _add_list(self, operation: str, label: str) -> None:
        refresh = QCheckBox("向服务器刷新")
        refresh.setChecked(True)
        refresh.setToolTip("取消勾选时读取游戏客户端缓存。")
        self._add_page(operation, label, lambda: {"refresh": refresh.isChecked()}).addRow(refresh)

    def _add_dump(self) -> None:
        mode = QComboBox()
        mode.addItem("按物品聚合", "aggregate")
        mode.addItem("原始挂单", "raw")
        levels = _spin(0, 20, 5)
        minimum = _line("最小数量")
        minimum.setText("1")
        whitelist = _line("留空时包含所有物品")
        whitelist.setToolTip("填写物品 ID，用空格或逗号分隔。")
        batch = _spin(0, 250, 0)
        batch.setSpecialValueText("自动")
        zero = QCheckBox("排除无一口价")
        zero.setChecked(True)
        pets = QCheckBox("排除宠物笼")
        flags = QHBoxLayout()
        flags.setSpacing(8)
        flags.addWidget(zero)
        flags.addWidget(pets)
        flags.addStretch(1)

        def parameters() -> dict[str, Any]:
            return {
                "mode": mode.currentData(),
                "top_levels": levels.value(),
                "item_ids": _numbers(whitelist.text(), "物品 ID", 1, _MAX_INT) or None,
                "min_qty": _integer(minimum.text(), "最小数量", 1, 2**32 - 1),
                "exclude_zero_buyout": zero.isChecked(),
                "exclude_pets": pets.isChecked(),
                "batch_size": batch.value() or None,
            }

        form = self._add_page("dump_market", "全市场快照", parameters)
        form.addRow("输出", mode)
        form.addRow("价格档数", levels)
        form.addRow("最小数量", minimum)
        form.addRow("物品筛选", whitelist)
        form.addRow("分批条数", batch)
        form.addRow(flags)
        mode.currentIndexChanged.connect(lambda: levels.setEnabled(mode.currentData() == "aggregate"))

    def _add_watch(self) -> None:
        manifest = QPlainTextEdit()
        manifest.setFixedHeight(62)
        manifest.setPlaceholderText("每行一个物品，如 210781 5 commodity 20")
        manifest.setToolTip(
            "每行按顺序填写物品 ID、权重、类型、深度、物品等级、后缀 ID、宠物种族 ID。"
            "物品 ID 必填，其余可从右向左省略。类型为 commodity 或 item。"
        )
        interval = _spin(1000, _MAX_INT, 1050)
        heartbeat = _spin(1, _MAX_INT, 10000)
        interval.setSuffix(" ms")
        heartbeat.setSuffix(" ms")
        diff = QCheckBox("仅推送变化")
        heartbeat.setEnabled(False)
        diff.toggled.connect(heartbeat.setEnabled)

        def parameters() -> dict[str, Any]:
            return {
                "items": _watch_items(manifest.toPlainText()),
                "interval_ms": interval.value(),
                "diff_only": diff.isChecked(),
                "heartbeat_ms": heartbeat.value(),
            }

        form = self._add_page("watch_start", "启动盯盘", parameters)
        form.addRow("盯盘清单", manifest)
        form.addRow("查询间隔", interval)
        form.addRow("心跳间隔", heartbeat)
        form.addRow(diff)

    def _clear_error(self) -> None:
        self._error.clear()
        self._error.hide()

    def _select_method(self) -> None:
        current = self._method.currentData()
        for operation, page in self._pages.items():
            page.setVisible(operation == current)
        self._clear_error()
        self._submit_button.setText(self._button_text())

    def _button_text(self) -> str:
        method = self._method.currentData()
        return {"watch_start": "启动", "watch_stop": "停止", "dump_market": "获取快照"}.get(method, "查询")

    def set_running(self, running: bool) -> None:
        """Prevent edits and re-entry while an operation is in progress."""
        self._method.setEnabled(not running)
        for page in self._pages.values():
            page.setEnabled(not running)
        self._submit_button.setEnabled(not running)
        self._submit_button.setText("处理中…" if running else self._button_text())

    def _submit(self) -> None:
        if not self._submit_button.isEnabled():
            return
        operation = self._method.currentData()
        try:
            params = self._collectors[operation]()
        except ValueError as exc:
            self._error.setText(str(exc))
            self._error.show()
            return
        self._clear_error()
        self.submitted.emit(operation, params)

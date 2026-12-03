"""Explicit auction trade inputs for the live Overlay."""

from __future__ import annotations

from dataclasses import dataclass

from PySide6.QtCore import Qt, Signal
from PySide6.QtWidgets import (
    QCheckBox,
    QComboBox,
    QFormLayout,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPushButton,
    QVBoxLayout,
    QWidget,
)


_MAX_LUA_INTEGER = 2**53 - 1


@dataclass(frozen=True, slots=True)
class _Field:
    name: str
    label: str
    placeholder: str = ""
    minimum: int = 1
    optional: bool = False


@dataclass(frozen=True, slots=True)
class _Operation:
    label: str
    button: str
    fields: tuple[_Field, ...]
    has_duration: bool = False


_AUCTION_ID = _Field("auction_id", "拍卖 ID")
_EXPECTED_ITEM = _Field("expected_item_id", "预期物品 ID")
_QTY = _Field("qty", "数量")
_POST_FIELDS = (_Field("expected_item_id", "物品 ID"), _QTY)
_LOCATION_FIELDS = (
    _Field("bag", "背包编号", "主背包为 0", minimum=0),
    _Field("slot", "格子编号", "从 1 开始"),
)
_OPERATIONS = {
    "buy_commodity": _Operation(
        "购买大宗商品", "提交购买", (
            _Field("item_id", "物品 ID"),
            _QTY,
            _Field("max_unit_price", "最高单价（铜）"),
            _Field("max_total_price", "最高总价（铜）", "留空时按最高单价乘数量", optional=True),
        ),
    ),
    "buy_item": _Operation(
        "购买或竞拍单件物品", "提交购买", (
            _AUCTION_ID,
            _EXPECTED_ITEM,
            _Field("max_buyout", "最高付款（铜）"),
            _Field("bid_amount", "出价（铜）", "留空时按一口价买入", optional=True),
        ),
    ),
    "post_commodity": _Operation(
        "上架大宗商品", "提交上架", (
            *_POST_FIELDS,
            _Field("unit_price", "上架单价（铜）"),
            _Field("min_unit_price", "最低单价（铜）", "留空时最低为 1 铜", optional=True),
        ), has_duration=True,
    ),
    "post_item": _Operation(
        "上架单件物品", "提交上架", (
            *_POST_FIELDS,
            _Field("buyout", "一口价（铜）"),
            _Field("min_buyout", "最低一口价（铜）", "留空时最低为 1 铜", optional=True),
            _Field("bid", "起拍价（铜）", "可留空", optional=True),
        ), has_duration=True,
    ),
    "cancel": _Operation(
        "撤销自有挂单", "提交撤单", (
            _AUCTION_ID,
            _Field("expected_item_id", "预期物品 ID", "可留空", optional=True),
        ),
    ),
}


def _number(text: str, field: _Field) -> int | None:
    value = text.strip()
    if not value:
        if field.optional:
            return None
        raise ValueError(f"请填写{field.label}。")
    if not value.isascii() or not value.isdecimal():
        raise ValueError(f"{field.label}必须为整数。")
    digits = value.lstrip("0") or "0"
    number = int(digits) if len(digits) <= len(str(_MAX_LUA_INTEGER)) else _MAX_LUA_INTEGER + 1
    if not field.minimum <= number <= _MAX_LUA_INTEGER:
        raise ValueError(f"{field.label}应在 {field.minimum} 到 {_MAX_LUA_INTEGER} 之间。")
    return number


class AuctionTradeForm(QWidget):
    """Collect trade parameters without sending or confirming orders."""

    submitted = Signal(str, dict)

    def __init__(self, parent: QWidget | None = None) -> None:
        super().__init__(parent)
        self._pages: dict[str, QWidget] = {}
        self._fields: dict[str, dict[str, QLineEdit]] = {}
        self._durations: dict[str, QComboBox] = {}
        self._locations: dict[str, QCheckBox] = {}
        self._running = False

        self.setStyleSheet("""
            QLabel, QCheckBox { color: #e2e8f0; font-size: 11px; }
            QLineEdit, QComboBox {
                color: #f8fafc; background-color: #0f172a;
                border: 1px solid #475569; border-radius: 4px;
                padding: 2px 5px; font-size: 11px;
            }
            QLineEdit:focus, QComboBox:focus { border-color: #f59e0b; }
            QComboBox QAbstractItemView {
                color: #e2e8f0; background-color: #0f172a;
                selection-color: #ffffff; selection-background-color: #92400e;
            }
            QLabel#auctionTradeAvailability { color: #cbd5e1; }
            QLabel#auctionTradeError { color: #fca5a5; }
            QPushButton#auctionTradeSubmit {
                color: #fffbeb; background-color: #92400e;
                border: 1px solid #d97706; border-radius: 4px;
                padding: 3px 12px; font-size: 11px; font-weight: bold;
            }
            QPushButton#auctionTradeSubmit:hover { background-color: #b45309; }
            QPushButton#auctionTradeSubmit:disabled {
                color: #94a3b8; background-color: #1e293b; border-color: #475569;
            }
        """)

        layout = QVBoxLayout(self)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.setSpacing(5)
        self._availability = QLabel()
        self._availability.setObjectName("auctionTradeAvailability")
        self._availability.setTextFormat(Qt.TextFormat.PlainText)
        self._availability.setWordWrap(True)
        self._availability.hide()
        layout.addWidget(self._availability)

        self._method = QComboBox()
        self._method.setObjectName("auctionTradeOperation")
        self._method.setAccessibleName("拍卖行交易操作")
        layout.addWidget(self._method)
        for name, operation in _OPERATIONS.items():
            layout.addWidget(self._make_page(name, operation))

        self._error = QLabel()
        self._error.setObjectName("auctionTradeError")
        self._error.setTextFormat(Qt.TextFormat.PlainText)
        self._error.setWordWrap(True)
        self._error.hide()

        self._submit_button = QPushButton()
        self._submit_button.setObjectName("auctionTradeSubmit")
        self._submit_button.setAutoDefault(False)
        self._submit_button.setDefault(False)
        self._submit_button.clicked.connect(self._submit)
        actions = QHBoxLayout()
        actions.setSpacing(6)
        actions.addWidget(self._error, 1)
        actions.addWidget(self._submit_button, alignment=Qt.AlignmentFlag.AlignRight)
        layout.addLayout(actions)

        self._method.currentIndexChanged.connect(self._select_method)
        self._fields["buy_item"]["bid_amount"].textChanged.connect(self._update_button)
        self._select_method()

    @staticmethod
    def _add_number_field(form: QFormLayout, specification: _Field) -> QLineEdit:
        field = QLineEdit()
        field.setObjectName(specification.name)
        field.setAccessibleName(specification.label)
        field.setPlaceholderText(specification.placeholder)
        if specification.placeholder:
            field.setToolTip(specification.placeholder)
        form.addRow(specification.label, field)
        return field

    def _make_page(self, name: str, operation: _Operation) -> QWidget:
        page = QWidget()
        form = QFormLayout(page)
        form.setContentsMargins(0, 0, 0, 0)
        form.setHorizontalSpacing(8)
        form.setVerticalSpacing(4)
        form.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.AllNonFixedFieldsGrow)
        fields = {spec.name: self._add_number_field(form, spec) for spec in operation.fields}

        if operation.has_duration:
            duration = QComboBox()
            duration.setObjectName("duration")
            duration.setAccessibleName("挂单时长")
            duration.setToolTip("以当前游戏内显示的挂单时长为准。")
            for value, label in enumerate(("短时", "中时", "长时"), start=1):
                duration.addItem(f"{label}（档位 {value}）", value)
            duration.setCurrentIndex(1)
            self._durations[name] = duration
            form.addRow("挂单时长", duration)

            location = QCheckBox("指定背包格")
            location.setObjectName("auctionTradeLocation")
            location.setToolTip("默认按物品 ID 在随身背包查找。")
            self._locations[name] = location
            form.addRow(location)
            for spec in _LOCATION_FIELDS:
                field = self._add_number_field(form, spec)
                fields[spec.name] = field
                form.setRowVisible(field, False)
                location.toggled.connect(lambda checked, field=field: form.setRowVisible(field, checked))

        self._method.addItem(operation.label, name)
        self._fields[name] = fields
        self._pages[name] = page
        return page

    def set_availability(self, message: str) -> None:
        """Show the Overlay's current trade status."""
        self._availability.setText(message)
        self._availability.setVisible(bool(message))

    def set_running(self, running: bool) -> None:
        """Lock inputs while an order is pending."""
        self._running = running
        self._method.setEnabled(not running)
        for page in self._pages.values():
            page.setEnabled(not running)
        self._submit_button.setEnabled(not running)
        self._update_button()

    def _select_method(self) -> None:
        selected = self._method.currentData()
        for name, page in self._pages.items():
            page.setVisible(name == selected)
        self._error.hide()
        self._update_button()

    def _update_button(self) -> None:
        operation = self._method.currentData()
        if self._running:
            label = "处理中…"
        elif operation == "buy_item" and self._fields["buy_item"]["bid_amount"].text().strip():
            label = "提交出价"
        else:
            label = _OPERATIONS[operation].button
        self._submit_button.setText(label)

    def _submit(self) -> None:
        if not self._submit_button.isEnabled():
            return
        operation = self._method.currentData()
        params: dict[str, int] = {}
        location = self._locations.get(operation)
        fields = _OPERATIONS[operation].fields
        if location is not None and location.isChecked():
            fields += _LOCATION_FIELDS
        try:
            for field in fields:
                value = _number(self._fields[operation][field.name].text(), field)
                if value is not None:
                    params[field.name] = value
            if operation in self._durations:
                params["duration"] = self._durations[operation].currentData()
            if operation == "buy_item" and params.get("bid_amount", 0) > params["max_buyout"]:
                raise ValueError("出价不能超过最高付款金额。")
            if operation == "post_commodity" and params["unit_price"] < params.get("min_unit_price", 1):
                raise ValueError("上架单价不得低于最低单价。")
            if operation == "post_commodity" and params["unit_price"] * params["qty"] > _MAX_LUA_INTEGER:
                raise ValueError("上架总价超出可表示范围。")
            if operation == "post_item" and params["buyout"] < params.get("min_buyout", 1):
                raise ValueError("一口价不得低于最低一口价。")
            if operation == "post_item" and params.get("bid", 0) > params["buyout"]:
                raise ValueError("起拍价不能超过一口价。")
        except ValueError as error:
            self._error.setText(str(error))
            self._error.show()
            return

        self._error.hide()
        submission = {"bag": None, "slot": None, **params} if location is not None else params
        self.submitted.emit(operation, submission)

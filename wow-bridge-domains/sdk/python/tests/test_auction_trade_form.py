"""Verify trade form parameters and explicit submission with an offscreen Qt window."""

import pytest

pytest.importorskip("PySide6")

from PySide6.QtCore import Qt
from PySide6.QtTest import QTest
from PySide6.QtWidgets import QApplication, QComboBox, QLineEdit

from wow_domains.tools.auction_trade_form import AuctionTradeForm


@pytest.fixture
def trade_form(monkeypatch):
    monkeypatch.setenv("QT_QPA_PLATFORM", "offscreen")
    app = QApplication.instance() or QApplication([])
    form = AuctionTradeForm()
    form.resize(400, 320)
    form.show()
    app.processEvents()
    try:
        yield form
    finally:
        form.close()


def _fill(form, operation, values):
    form._method.setCurrentIndex(form._method.findData(operation))
    page = form._pages[operation]
    if operation in form._locations:
        form._locations[operation].setChecked(values.get("bag") is not None or values.get("slot") is not None)
    for key, value in values.items():
        if key == "duration":
            duration = page.findChild(QComboBox, key)
            duration.setCurrentIndex(duration.findData(value))
        elif value is not None:
            page.findChild(QLineEdit, key).setText(str(value))


@pytest.mark.parametrize(
    ("operation", "params"),
    [
        ("buy_commodity", {"item_id": 42, "qty": 2, "max_unit_price": 9007199254740991}),
        ("buy_item", {"auction_id": 7, "expected_item_id": 42, "max_buyout": 600, "bid_amount": 500}),
        (
            "post_commodity",
            {"bag": 0, "slot": 6, "expected_item_id": 42, "qty": 2,
             "unit_price": 900, "min_unit_price": 800, "duration": 2},
        ),
        (
            "post_item",
            {"bag": 2, "slot": 6, "expected_item_id": 42, "qty": 1, "buyout": 900,
             "min_buyout": 800, "bid": 500, "duration": 1},
        ),
        (
            "post_commodity",
            {"bag": None, "slot": None, "expected_item_id": 42, "qty": 2, "unit_price": 900, "duration": 2},
        ),
        (
            "post_item",
            {"bag": None, "slot": None, "expected_item_id": 42, "qty": 1, "buyout": 900, "duration": 2},
        ),
        ("cancel", {"auction_id": 7}),
    ],
)
def test_trade_buttons_submit_sdk_params(trade_form, operation, params):
    submitted = []
    trade_form.submitted.connect(lambda op, values: submitted.append((op, values)))
    _fill(trade_form, operation, params)
    field = trade_form._pages[operation].findChild(QLineEdit)
    QTest.keyClick(field, Qt.Key.Key_Return)
    QTest.keyClick(trade_form._submit_button, Qt.Key.Key_Return)
    assert not submitted
    trade_form._submit_button.click()
    assert submitted == [(operation, params)]
    assert trade_form.minimumSizeHint().width() <= 400


def test_post_location_is_optional_and_requires_both_fields_when_enabled(trade_form):
    operation = "post_item"
    params = {"expected_item_id": 42, "qty": 1, "buyout": 900, "duration": 2}
    submitted = []
    trade_form.submitted.connect(lambda op, values: submitted.append((op, values)))
    _fill(trade_form, operation, params)
    fields = trade_form._fields[operation]
    location = trade_form._locations[operation]

    assert not location.isChecked()
    assert not fields["bag"].isVisible() and not fields["slot"].isVisible()
    location.setChecked(True)
    assert fields["bag"].isVisible() and fields["slot"].isVisible()
    fields["bag"].setText("0")
    trade_form._submit_button.click()
    assert not submitted and "格子编号" in trade_form._error.text()
    location.setChecked(False)
    trade_form._submit_button.click()
    assert submitted == [(operation, {"bag": None, "slot": None, **params})]


def test_required_prices_and_bounds_prevent_submission(trade_form):
    submitted = []
    trade_form.submitted.connect(lambda *args: submitted.append(args))
    trade_form._submit_button.click()
    assert "请填写物品 ID" in trade_form._error.text()
    _fill(trade_form, "buy_commodity", {"item_id": 42, "qty": 1, "max_unit_price": 9007199254740992})
    trade_form._submit_button.click()
    assert "9007199254740991" in trade_form._error.text()
    _fill(trade_form, "buy_item", {"auction_id": 7, "expected_item_id": 42, "max_buyout": 500, "bid_amount": 600})
    assert trade_form._submit_button.text() == "提交出价"
    trade_form._submit_button.click()
    assert "出价不能超过最高付款" in trade_form._error.text()
    assert not submitted

    trade_form.set_availability("请先打开拍卖行。")
    assert trade_form._availability.isVisible()
    trade_form.set_running(True)
    assert not trade_form._submit_button.isEnabled()
    assert not trade_form._method.isEnabled()
    trade_form.set_running(False)
    assert trade_form._submit_button.isEnabled()

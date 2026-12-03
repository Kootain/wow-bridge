"""Assemble complete native replicas delivered over the scheduled dump stream."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from wow_domains.auction.types import MarketDumpItem, MarketDumpMode, MarketDumpRawRow, MarketDumpResult, wire_array


@dataclass(frozen=True, slots=True)
class ScheduledMarketDump:
    run_id: str
    owner: str
    realm: str
    character: str
    market_house: str
    dump: MarketDumpResult


@dataclass(frozen=True, slots=True)
class ScheduledDumpFailure:
    run_id: str
    owner: str
    error: str


@dataclass(slots=True)
class _Run:
    key: tuple[str, str]
    mode: MarketDumpMode
    realm: str
    character: str
    market_house: str
    next_sequence: int = 1
    rows: list[MarketDumpItem | MarketDumpRawRow] = field(default_factory=list)


class _ScheduledDumpReceiver:
    def __init__(self, owner: str | None) -> None:
        self._owner = owner
        self._run: _Run | None = None
        self._last_run: tuple[str, str] | None = None

    def receive(self, frame: Any) -> list[ScheduledMarketDump | ScheduledDumpFailure]:
        if not isinstance(frame, dict):
            return []
        owner, run_id = frame.get("owner"), frame.get("run_id")
        if not owner or not isinstance(owner, str) or not run_id or not isinstance(run_id, str):
            return []
        if self._owner is not None and owner != self._owner:
            return []
        key = (owner, run_id)
        if key == self._last_run:
            return []

        kind = frame.get("kind")
        sequence = frame.get("sequence")
        if kind == "start":
            return self._start(key, sequence, frame)
        if kind == "error":
            error = frame.get("error")
            return [self._discard(key, error if isinstance(error, str) and error else "scheduled dump failed")]

        run = self._run
        if run is None or run.key != key:
            return [self._discard(key, "missing scheduled dump start")]
        if type(sequence) is not int or sequence != run.next_sequence:
            return [self._discard(key, f"missing scheduled dump batch {run.next_sequence} (received {sequence!r})")]

        try:
            if kind == "rows":
                decode = MarketDumpRawRow.from_wire if run.mode == "raw" else MarketDumpItem.from_wire
                run.rows.extend(decode(row) for row in wire_array(frame.get("rows")))
                run.next_sequence += 1
                return []
            if kind == "finish":
                return [self._finish(run, frame.get("summary"))]
            raise ValueError("unknown scheduled dump frame")
        except (IndexError, KeyError, TypeError, ValueError, OverflowError) as exc:
            return [self._discard(key, str(exc))]

    def _start(
        self, key: tuple[str, str], sequence: Any, frame: dict[str, Any],
    ) -> list[ScheduledDumpFailure]:
        errors: list[ScheduledDumpFailure] = []
        if self._run is not None:
            if self._run.key == key:
                return [self._discard(key, "duplicate scheduled dump start")]
            errors.append(self._discard(self._run.key, "missing scheduled dump finish before next run"))

        mode, realm, character, market_house = (
            frame.get("mode"), frame.get("realm"), frame.get("character"), frame.get("market_house"),
        )
        if (type(sequence) is not int or sequence != 0 or mode not in ("aggregate", "raw")
                or not isinstance(realm, str) or not realm or not isinstance(character, str) or not character
                or market_house not in ("alliance", "horde", "neutral", "unknown")):
            errors.append(self._discard(key, "invalid scheduled dump start"))
            return errors
        self._run = _Run(key, mode, realm, character, market_house)
        return errors

    def _finish(self, run: _Run, summary: Any) -> ScheduledMarketDump:
        if not isinstance(summary, dict):
            raise ValueError("invalid scheduled dump summary")
        raw_count, item_count, elapsed_ms, replicated_at = (
            summary[name] for name in ("raw_count", "item_count", "elapsed_ms", "replicated_at")
        )
        if any(type(value) is not int or value < 0 for value in (raw_count, item_count, elapsed_ms, replicated_at)):
            raise ValueError("invalid scheduled dump summary")
        if item_count != len(run.rows) or raw_count < item_count:
            raise ValueError(f"scheduled dump item_count does not match the {len(run.rows)} received rows")
        self._run = None
        self._last_run = run.key
        owner, run_id = run.key
        return ScheduledMarketDump(run_id, owner, run.realm, run.character, run.market_house, MarketDumpResult(
            mode=run.mode, raw_count=raw_count, item_count=item_count, elapsed_ms=elapsed_ms,
            replicated_at=replicated_at, rows=tuple(run.rows),
        ))

    def _discard(self, key: tuple[str, str], error: str) -> ScheduledDumpFailure:
        if self._run is not None and self._run.key == key:
            self._run = None
        self._last_run = key
        owner, run_id = key
        return ScheduledDumpFailure(run_id, owner, error)

"""`domain.combat` facade aggregating vitals, auras, casting, cooldowns, and events."""

from __future__ import annotations

from typing import Any

from wow_domains.base import DomainBase
from wow_domains.combat.auras import AuraEntry, AuraGroupSnapshot, AuraState, CombatAuras
from wow_domains.combat.boss import BossCastInfo, BossUnitState, BossesState, CombatBoss
from wow_domains.combat.casting import CastEvent, CastingState, CombatCasting
from wow_domains.combat.cooldowns import CombatCooldowns, CooldownEntry, CooldownsState
from wow_domains.combat.dispatch import (
    AckExpectation,
    ActionBarKeyBinding,
    ActionBarSlotEntry,
    ActionTarget,
    CancelGuard,
    CastIntent,
    CombatDispatch,
    CombatDispatchAck,
    DispatchOutcome,
    DispatchPolicy,
    DispatchReceipt,
    DispatcherStatus,
    FireTiming,
    KeySpec,
)
from wow_domains.combat.events import (
    BossAlertEvent,
    BossEngageEvent,
    CombatEvents,
    CombatStateEvent,
    CountdownEvent,
    EncounterEvent,
    PlayerDeadEvent,
)
from wow_domains.combat.log import CombatLog, CombatLogEntryEvent, CombatLogState
from wow_domains.combat.meter import (
    CombatMeter,
    MeterResetEvent,
    MeterSessionInfo,
    MeterSessionResult,
    MeterSessionsResult,
    MeterSourceEntry,
    MeterSourceResult,
    MeterSpellEntry,
    MeterSpellUnitDetail,
    MeterState,
    MeterSummaryResult,
    MeterUpdatedEvent,
)
from wow_domains.combat.vitals import CombatVitals, UnitVitals, VitalsState


class CombatDomain(DomainBase):
    DOMAIN = "combat"

    def __init__(
        self,
        client: Any,
        *,
        check_on_init: bool = True,
        check_active: bool = True,
        require_core_hub: bool = False,
    ) -> None:
        super().__init__(
            client,
            check_on_init=check_on_init,
            check_active=check_active,
            require_core_hub=require_core_hub,
        )
        self._vitals: CombatVitals | None = None
        self._auras: CombatAuras | None = None
        self._casting: CombatCasting | None = None
        self._cooldowns: CombatCooldowns | None = None
        self._events: CombatEvents | None = None
        self._log: CombatLog | None = None
        self._meter: CombatMeter | None = None
        self._boss: CombatBoss | None = None
        self._dispatch: CombatDispatch | None = None

    def _cap_kwargs(self) -> dict[str, bool]:
        return {
            "check_on_init": self._check_on_init,
            "check_active": self._check_active,
            "require_core_hub": self._require_core_hub,
        }

    @property
    def vitals(self) -> CombatVitals:
        if self._vitals is None:
            self._vitals = CombatVitals(self._source, **self._cap_kwargs())
        return self._vitals

    @property
    def auras(self) -> CombatAuras:
        if self._auras is None:
            self._auras = CombatAuras(self._source, **self._cap_kwargs())
        return self._auras

    @property
    def casting(self) -> CombatCasting:
        if self._casting is None:
            self._casting = CombatCasting(self._source, **self._cap_kwargs())
        return self._casting

    @property
    def cooldowns(self) -> CombatCooldowns:
        if self._cooldowns is None:
            self._cooldowns = CombatCooldowns(self._source, **self._cap_kwargs())
        return self._cooldowns

    @property
    def events(self) -> CombatEvents:
        if self._events is None:
            self._events = CombatEvents(self._source, **self._cap_kwargs())
        return self._events

    @property
    def log(self) -> CombatLog:
        if self._log is None:
            self._log = CombatLog(self._source, **self._cap_kwargs())
        return self._log

    @property
    def meter(self) -> CombatMeter:
        if self._meter is None:
            self._meter = CombatMeter(self._source, **self._cap_kwargs())
        return self._meter

    @property
    def boss(self) -> CombatBoss:
        if self._boss is None:
            self._boss = CombatBoss(self._source, **self._cap_kwargs())
        return self._boss

    @property
    def dispatch(self) -> CombatDispatch:
        if self._dispatch is None:
            self._dispatch = CombatDispatch(self._source, **self._cap_kwargs())
        return self._dispatch


__all__ = [
    "AckExpectation",
    "ActionBarKeyBinding",
    "ActionBarSlotEntry",
    "ActionTarget",
    "AuraEntry",
    "AuraGroupSnapshot",
    "AuraState",
    "BossAlertEvent",
    "BossCastInfo",
    "BossEngageEvent",
    "BossUnitState",
    "BossesState",
    "CancelGuard",
    "CastEvent",
    "CastIntent",
    "CastingState",
    "CombatAuras",
    "CombatBoss",
    "CombatCasting",
    "CombatCooldowns",
    "CombatDispatch",
    "CombatDispatchAck",
    "CombatDomain",
    "CombatEvents",
    "CombatLog",
    "CombatLogEntryEvent",
    "CombatLogState",
    "CombatMeter",
    "CombatStateEvent",
    "CombatVitals",
    "CooldownEntry",
    "CooldownsState",
    "CountdownEvent",
    "DispatchOutcome",
    "DispatchPolicy",
    "DispatchReceipt",
    "DispatcherStatus",
    "EncounterEvent",
    "FireTiming",
    "KeySpec",
    "MeterResetEvent",
    "MeterSessionInfo",
    "MeterSessionResult",
    "MeterSessionsResult",
    "MeterSourceEntry",
    "MeterSourceResult",
    "MeterSpellEntry",
    "MeterSpellUnitDetail",
    "MeterState",
    "MeterSummaryResult",
    "MeterUpdatedEvent",
    "PlayerDeadEvent",
    "UnitVitals",
    "VitalsState",
]

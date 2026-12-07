"""Capability `combat.vitals` — Secret-pierced player/target/focus HP & power state."""

from __future__ import annotations

from dataclasses import dataclass

from wow_domains.base import CapabilityBase, _from_fields


@dataclass(frozen=True, slots=True)
class UnitVitals:
    hp: int | None = None
    hp_max: int | None = None
    power: int | None = None
    power_max: int | None = None

    @property
    def hp_pct(self) -> float | None:
        if self.hp is None or self.hp_max is None or self.hp_max <= 0:
            return None
        return (self.hp / self.hp_max) * 100.0

    @property
    def power_pct(self) -> float | None:
        if self.power is None or self.power_max is None or self.power_max <= 0:
            return None
        return (self.power / self.power_max) * 100.0


@dataclass(frozen=True, slots=True)
class VitalsState:
    combat: bool = False
    player_dead: bool = False
    target_exists: bool = False
    target_dead: bool = False
    target_hostile: bool = False
    target_name: str = ""
    focus_exists: bool = False
    power_type: int = 0
    shapeshift_form: int = 0
    secondary_power_type: int = -1
    secondary_power: int | None = None
    secondary_power_max: int | None = None
    pet_exists: bool = False
    pet_dead: bool = False
    player: UnitVitals = UnitVitals()
    target: UnitVitals | None = None
    focus: UnitVitals | None = None
    available: bool = False
    complete: bool = False


class CombatVitals(CapabilityBase):
    DOMAIN = "combat"
    CAPABILITY = "vitals"
    REQUIRED_CHANNELS = ("state", "glyph")

    @property
    def state(self) -> VitalsState:
        raw = self._state()
        if not isinstance(raw, dict):
            return VitalsState()

        player = _from_fields(UnitVitals, raw.get("player") or {})
        target_data = raw.get("target")
        focus_data = raw.get("focus")
        return _from_fields(
            VitalsState,
            raw,
            player=player,
            target=_from_fields(UnitVitals, target_data) if isinstance(target_data, dict) else None,
            focus=_from_fields(UnitVitals, focus_data) if isinstance(focus_data, dict) else None,
        )

    @property
    def player_hp(self) -> int | None:
        return self.state.player.hp

    @property
    def player_power(self) -> int | None:
        return self.state.player.power

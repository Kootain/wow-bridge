"""`domain.social` facade aggregating read-only party/raid group state and events."""

from __future__ import annotations

from typing import Any

from wow_domains.base import DomainBase
from wow_domains.social.group import (
    GroupChangedEvent,
    GroupMember,
    GroupState,
    MarkedUnit,
    RaidTargetChangedEvent,
    ReadyCheckEvent,
    SocialGroup,
)


class SocialDomain(DomainBase):
    DOMAIN = "social"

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
        self._group: SocialGroup | None = None

    def _cap_kwargs(self) -> dict[str, bool]:
        return {
            "check_on_init": self._check_on_init,
            "check_active": self._check_active,
            "require_core_hub": self._require_core_hub,
        }

    @property
    def group(self) -> SocialGroup:
        if self._group is None:
            self._group = SocialGroup(self._source, **self._cap_kwargs())
        return self._group


__all__ = [
    "GroupChangedEvent",
    "GroupMember",
    "GroupState",
    "MarkedUnit",
    "RaidTargetChangedEvent",
    "ReadyCheckEvent",
    "SocialDomain",
    "SocialGroup",
]

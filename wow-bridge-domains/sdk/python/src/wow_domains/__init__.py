"""`wow_domains` — Layer 2 WoW Game Domain SDK built on `wow-bridge`."""

from wow_domains.auction import AuctionDomain, AuctionRead, AuctionTrade
from wow_domains.character import (
    CharacterActionBars,
    CharacterDomain,
    CharacterProfile,
    CharacterSpellbook,
)
from wow_domains.base import (
    ActionResult,
    CapabilityBase,
    CapabilityNotActiveError,
    ChannelDisabledError,
    CoreHubUnavailableError,
    DependencyCheckError,
    DomainBase,
    DomainCallError,
    DomainNotLoadedError,
    NamespaceNotSubscribedError,
    WowDomainsError,
    interactive_session,
    parse_duration_text,
    required_namespaces,
)
from wow_domains.combat import (
    CombatAuras,
    CombatBoss,
    CombatCasting,
    CombatCooldowns,
    CombatDispatch,
    CombatDomain,
    CombatEvents,
    CombatLog,
    CombatMeter,
    CombatVitals,
)
from wow_domains.client import WowDomainsClient
from wow_domains.core import CoreDomain, CoreRegistry
from wow_domains.inventory import (
    InventoryActions,
    InventoryDomain,
    InventoryItems,
    InventoryLoot,
    InventorySummary,
)
from wow_domains.social import SocialDomain, SocialGroup
from wow_domains.world import WorldDomain, WorldNav, WorldZone

__version__ = "0.1.0"

__all__ = [
    "ActionResult",
    "AuctionDomain",
    "AuctionRead",
    "AuctionTrade",
    "CapabilityBase",
    "CapabilityNotActiveError",
    "ChannelDisabledError",
    "CharacterActionBars",
    "CharacterDomain",
    "CharacterProfile",
    "CharacterSpellbook",
    "CombatAuras",
    "CombatBoss",
    "CombatCasting",
    "CombatCooldowns",
    "CombatDispatch",
    "CombatDomain",
    "CombatEvents",
    "CombatLog",
    "CombatMeter",
    "CombatVitals",
    "CoreDomain",
    "CoreHubUnavailableError",
    "CoreRegistry",
    "DependencyCheckError",
    "DomainBase",
    "DomainCallError",
    "DomainNotLoadedError",
    "InventoryActions",
    "InventoryDomain",
    "InventoryItems",
    "InventoryLoot",
    "InventorySummary",
    "NamespaceNotSubscribedError",
    "SocialDomain",
    "SocialGroup",
    "WorldDomain",
    "WorldNav",
    "WorldZone",
    "WowDomainsClient",
    "WowDomainsError",
    "interactive_session",
    "parse_duration_text",
    "required_namespaces",
]

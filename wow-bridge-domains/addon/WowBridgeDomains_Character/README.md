# WowBridgeDomains_Character

Out-of-combat Layer 2 character domain (`domain.character`):
- `character.profile`: player identity, talents (`_forever_` classic tree + `C_Traits` fallback), equipped slots 1..19 with active use effects, spell haste & base GCD estimate.
- `character.spellbook`: learned spellbook dictionary (`spell_id <-> localized name`, cast time, range, power cost) plus arbitrary batch `spell.resolve_names` for triggered buffs/debuffs.
- `character.actionbars`: action bar slots 1..180 and physical keybindings normalized to Layer 1 `wb-input` allowlist.

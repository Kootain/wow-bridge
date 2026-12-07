-- WowBridgeDomains_Character: Registers `domain.character` with WowBridgeDomains_Core.
local addonName, NS = ...

if not _G.WowDomains then
    return
end

WowDomains.RegisterDomain("character", {
    version = 1,
    addonName = addonName or "WowBridgeDomains_Character",
    capabilities = {
        profile = {
            tier = "M",
            combatProtected = false,
            mount = NS.Profile.Mount,
        },
        spellbook = {
            tier = "M",
            combatProtected = false,
            mount = NS.Spellbook.Mount,
        },
        actionbars = {
            tier = "M",
            combatProtected = false,
            mount = NS.ActionBars.Mount,
        },
    },
})

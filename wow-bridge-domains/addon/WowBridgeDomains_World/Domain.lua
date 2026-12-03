-- WowDomains_World: Registers `domain.world` with WowDomains_Core.
local addonName, NS = ...

if not _G.WowDomains then
    return
end

WowDomains.RegisterDomain("world", {
    version = 1,
    addonName = addonName or "WowBridgeDomains_World",
    capabilities = {
        zone = {
            tier = "none",
            combatProtected = false,
            mount = NS.Zone.Mount,
        },
        nav = {
            tier = "none",
            combatProtected = false,
            mount = NS.Nav.Mount,
        },
    },
})

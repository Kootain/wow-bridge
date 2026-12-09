-- WowBridgeDomains_Social: Registers `domain.social` with WowBridgeDomains_Core.
local addonName, NS = ...

if not _G.WowDomains then
    return
end

WowDomains.RegisterDomain("social", {
    version = 1,
    addonName = addonName or "WowBridgeDomains_Social",
    capabilities = {
        group = {
            tier = "M",
            combatProtected = false,
            mount = NS.Group.Mount,
        },
    },
})

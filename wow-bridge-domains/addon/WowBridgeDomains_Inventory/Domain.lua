-- WowDomains_Inventory: Registers `domain.inventory` with WowDomains_Core.
local addonName, NS = ...

if not _G.WowDomains then
    return
end

WowDomains.RegisterDomain("inventory", {
    version = 1,
    addonName = addonName or "WowBridgeDomains_Inventory",
    capabilities = {
        summary = {
            tier = "none",
            combatProtected = false,
            mount = NS.Summary.Mount,
        },
        items = {
            tier = "M",
            combatProtected = false,
            mount = NS.Items.Mount,
        },
        loot = {
            tier = "S",
            combatProtected = false,
            mount = NS.Loot.Mount,
        },
        actions = {
            tier = "S",
            combatProtected = false,
            mount = NS.Actions.Mount,
        },
    },
})

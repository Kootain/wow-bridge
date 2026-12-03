-- Registers the independent read and trade auction capabilities.
local addonName, NS = ...

if not _G.WowDomains then
    return
end

WowDomains.RegisterDomain("auction", {
    version = 1,
    addonName = addonName or "WowBridgeDomains_Auction",
    capabilities = {
        read = {
            tier = "L",
            combatProtected = false,
            mount = NS.Read.Mount,
        },
        trade = {
            tier = "S",
            combatProtected = false,
            mount = NS.Trade.Mount,
        },
    },
})

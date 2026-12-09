-- WowDomains_Combat: Registers `domain.combat` with WowDomains_Core.
local addonName, NS = ...

if not _G.WowDomains then
    return
end

WowDomains.RegisterDomain("combat", {
    version = 1,
    addonName = addonName or "WowBridgeDomains_Combat",
    capabilities = {
        vitals = {
            tier = "none",
            combatProtected = true,
            mount = NS.Vitals.Mount,
        },
        auras = {
            tier = "none",
            combatProtected = true,
            mount = NS.Auras.Mount,
        },
        casting = {
            tier = "S",
            combatProtected = false,
            mount = NS.Casting.Mount,
        },
        cooldowns = {
            tier = "none",
            combatProtected = true,
            mount = NS.Cooldowns.Mount,
        },
        events = {
            tier = "S",
            combatProtected = false,
            mount = NS.Events.Mount,
        },
        log = {
            tier = "none",
            combatProtected = true,
            mount = NS.Log.Mount,
        },
        meter = {
            tier = "M",
            combatProtected = false,
            mount = NS.Meter.Mount,
        },
        boss = {
            tier = "S",
            combatProtected = true,
            mount = NS.Boss.Mount,
        },
        dispatch = {
            tier = "none",
            combatProtected = false,
            mount = function()
                return function() end
            end,
        },
    },
})

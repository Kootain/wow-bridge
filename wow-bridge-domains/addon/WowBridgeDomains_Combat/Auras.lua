-- WowBridgeDomains_Combat: Capability `combat.auras` (native WoW 12.x AuraContainer GlyphModules).
-- Handles Blizzard 12.x `CustomAuraContainerTemplate` target quirks:
--   * Same-frame SetUnit(nil)+SetUnit("target") can be coalesced/ignored by C++ AuraContainer.
--   * Switching to "none" on frame N and re-binding "target" on frame N+1 (C_Timer.After(0))
--     forces Blizzard's engine to commit an empty unit first, flushing stale buttons cleanly.
--   * Clearing target or target death detaches to "none" and hides the container immediately.
--   * Duration precision: native `CustomAuraContainerTemplate` `SetDurationText` renders Blizzard's
--     built-in countdown string (typically integer seconds or 0.1s tenths under 10s depending on
--     client build/CVar); Layer 3 may apply local shadow-clock interpolation when integer-rounded.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Auras = {}
NS.Auras = Auras

function Auras.Mount(app)
    local Util = getUtil()

    local playerAuraMod = app:GlyphModule("dom_auras_p", {
        kind = "aura",
        unit = "player",
        fields = { 12, 2, 5 },
        groups = {
            { modId = "dom_pb", filter = "HELPFUL", maxRows = 16 },
            { modId = "dom_pd", filter = "HARMFUL", maxRows = 8 },
        },
    })

    local targetAuraMod = app:GlyphModule("dom_auras_t", {
        kind = "aura",
        unit = "target",
        fields = { 12, 2, 5 },
        groups = {
            { modId = "dom_tb", filter = "HELPFUL", maxRows = 8 },
            { modId = "dom_td", filter = "HARMFUL", maxRows = 12 },
            { modId = "dom_tdp", filter = "HARMFUL|PLAYER", maxRows = 12 },
        },
    })

    local lastTargetAlive = nil
    local rebindGen = 0

    local function isTargetAlive()
        local exists = Util.SafeBool(UnitExists, "target")
        if not exists then
            return false
        end
        local ok, d = pcall(UnitIsDeadOrGhost, "target")
        if ok and d ~= nil and not Util.IsSecret(d) and d then
            return false
        end
        return true
    end

    local function detachTarget()
        if not targetAuraMod then return end
        if targetAuraMod.SetVisible then
            targetAuraMod:SetVisible(false)
        end
        if targetAuraMod.SetUnit then
            local ok = targetAuraMod:SetUnit("none")
            if not ok then
                targetAuraMod:SetUnit(nil)
            end
        end
    end

    local function syncTargetContainer(forceRebind)
        if not targetAuraMod then return end
        local alive = isTargetAlive()

        if not forceRebind and alive == lastTargetAlive then
            return
        end
        lastTargetAlive = alive
        rebindGen = rebindGen + 1
        local myGen = rebindGen

        -- Always detach to "none" first so previous target's cached buttons are flushed
        detachTarget()

        if not alive then
            return
        end

        -- Commit "target" on the next frame (~16ms) so C++ AuraContainer sees "none" -> "target"
        local function attachTarget()
            if not targetAuraMod or myGen ~= rebindGen then
                return
            end
            if not isTargetAlive() then
                lastTargetAlive = false
                detachTarget()
                return
            end
            if targetAuraMod.SetUnit then
                targetAuraMod:SetUnit("target")
            end
            if targetAuraMod.SetVisible then
                targetAuraMod:SetVisible(true)
            end
        end

        if C_Timer and C_Timer.After then
            C_Timer.After(0, attachTarget)
        else
            attachTarget()
        end
    end

    syncTargetContainer(true)

    local evFrame = CreateFrame("Frame")
    local events = {
        "PLAYER_TARGET_CHANGED",
        "UNIT_HEALTH",
        "UNIT_FLAGS",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event, unit)
        if event == "PLAYER_TARGET_CHANGED" then
            syncTargetContainer(true)
        elseif unit == "target" then
            syncTargetContainer(false)
        end
    end)

    local ticker = nil
    if C_Timer and C_Timer.NewTicker then
        ticker = C_Timer.NewTicker(0.5, function()
            syncTargetContainer(false)
        end)
    end

    return function()
        rebindGen = rebindGen + 1
        if ticker and ticker.Cancel then
            pcall(ticker.Cancel, ticker)
        end
        ticker = nil
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        if playerAuraMod and playerAuraMod.Unregister then
            pcall(playerAuraMod.Unregister, playerAuraMod)
        end
        if targetAuraMod and targetAuraMod.Unregister then
            pcall(targetAuraMod.Unregister, targetAuraMod)
        end
        playerAuraMod = nil
        targetAuraMod = nil
    end
end

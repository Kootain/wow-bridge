-- WowDomains_Combat: Capability `combat.events` (discrete combat/encounter/death events).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Events = {}
NS.Events = Events

function Events.Mount(app)
    local Util = getUtil()
    local evFrame = CreateFrame("Frame")
    local eventList = {
        "PLAYER_REGEN_DISABLED",
        "PLAYER_REGEN_ENABLED",
        "ENCOUNTER_START",
        "ENCOUNTER_END",
        "PLAYER_DEAD",
        "PLAYER_ALIVE",
        "PLAYER_UNGHOST",
    }
    for i = 1, #eventList do
        pcall(evFrame.RegisterEvent, evFrame, eventList[i])
    end

    evFrame:SetScript("OnEvent", function(_, event, a1, a2, a3, _, a5)
        if event == "PLAYER_REGEN_DISABLED" then
            app:Emit("combat.state", { entered = true })
        elseif event == "PLAYER_REGEN_ENABLED" then
            app:Emit("combat.state", { entered = false })
        elseif event == "ENCOUNTER_START" then
            app:Emit("encounter", {
                phase = "start",
                encounter_id = tonumber(Util.SafeVal(a1, 0)) or 0,
                name = tostring(Util.SafeVal(a2, "")),
                difficulty_id = tonumber(Util.SafeVal(a3, 0)) or 0,
            })
        elseif event == "ENCOUNTER_END" then
            app:Emit("encounter", {
                phase = "end",
                encounter_id = tonumber(Util.SafeVal(a1, 0)) or 0,
                name = tostring(Util.SafeVal(a2, "")),
                difficulty_id = tonumber(Util.SafeVal(a3, 0)) or 0,
                success = (tonumber(Util.SafeVal(a5, 0)) or 0) == 1,
            })
        elseif event == "PLAYER_DEAD" then
            app:Emit("player.dead", { alive = false })
        elseif event == "PLAYER_ALIVE" or event == "PLAYER_UNGHOST" then
            app:Emit("player.dead", { alive = not Util.SafeBool(UnitIsDeadOrGhost, "player") })
        end
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

-- WowDomains_Combat: Capability `combat.events` (discrete combat/encounter/death/boss-alert/countdown events).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Events = {}
NS.Events = Events

local BOSS_ALERT_KIND = {
    CHAT_MSG_RAID_BOSS_EMOTE   = "raid_boss_emote",
    CHAT_MSG_RAID_BOSS_WHISPER = "raid_boss_whisper",
    CHAT_MSG_MONSTER_YELL      = "monster_yell",
    CHAT_MSG_MONSTER_EMOTE     = "monster_emote",
}

local function wowMs(Util)
    if Util and Util.WowMs then
        return Util.WowMs()
    end
    if GetTime then
        local ok, t = pcall(GetTime)
        if ok and type(t) == "number" then
            return math.floor(t * 1000 + 0.5)
        end
    end
    return 0
end

local function listActiveBossUnits(Util)
    local out = {}
    if not UnitExists then
        return out
    end
    for i = 1, 5 do
        local u = "boss" .. tostring(i)
        if Util.SafeBool(UnitExists, u) then
            out[#out + 1] = u
        end
    end
    return out
end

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
        "CHAT_MSG_RAID_BOSS_EMOTE",
        "CHAT_MSG_RAID_BOSS_WHISPER",
        "CHAT_MSG_MONSTER_YELL",
        "CHAT_MSG_MONSTER_EMOTE",
        "START_TIMER",
        "START_PLAYER_COUNTDOWN",
        "CANCEL_PLAYER_COUNTDOWN",
        "INSTANCE_ENCOUNTER_ENGAGE_UNIT",
    }
    for i = 1, #eventList do
        pcall(evFrame.RegisterEvent, evFrame, eventList[i])
    end

    local lastCountdownTs = -1000
    local lastCountdownDur = -1
    local function emitCountdown(timerType, durationSec, totalSec, ts)
        if durationSec == lastCountdownDur and (ts - lastCountdownTs) >= 0 and (ts - lastCountdownTs) < 300 then
            return
        end
        lastCountdownTs = ts
        lastCountdownDur = durationSec
        app:Emit("countdown", {
            timer_type = timerType,
            duration_sec = durationSec,
            total_sec = totalSec,
            wow_ms = ts,
        })
    end

    evFrame:SetScript("OnEvent", function(_, event, a1, a2, a3, a4, a5)
        local ts = wowMs(Util)
        if event == "PLAYER_REGEN_DISABLED" then
            app:Emit("combat.state", { entered = true, wow_ms = ts })
        elseif event == "PLAYER_REGEN_ENABLED" then
            app:Emit("combat.state", { entered = false, wow_ms = ts })
        elseif event == "ENCOUNTER_START" then
            app:Emit("encounter", {
                phase = "start",
                encounter_id = tonumber(Util.SafeVal(a1, 0)) or 0,
                name = tostring(Util.SafeVal(a2, "")),
                difficulty_id = tonumber(Util.SafeVal(a3, 0)) or 0,
                group_size = tonumber(Util.SafeVal(a4, 0)) or 0,
                wow_ms = ts,
            })
        elseif event == "ENCOUNTER_END" then
            app:Emit("encounter", {
                phase = "end",
                encounter_id = tonumber(Util.SafeVal(a1, 0)) or 0,
                name = tostring(Util.SafeVal(a2, "")),
                difficulty_id = tonumber(Util.SafeVal(a3, 0)) or 0,
                group_size = tonumber(Util.SafeVal(a4, 0)) or 0,
                success = (tonumber(Util.SafeVal(a5, 0)) or 0) == 1,
                wow_ms = ts,
            })
        elseif event == "PLAYER_DEAD" then
            app:Emit("player.dead", { alive = false, wow_ms = ts })
        elseif event == "PLAYER_ALIVE" or event == "PLAYER_UNGHOST" then
            app:Emit("player.dead", {
                alive = not Util.SafeBool(UnitIsDeadOrGhost, "player"),
                wow_ms = ts,
            })
        elseif BOSS_ALERT_KIND[event] then
            local msg = tostring(Util.SafeVal(a1, ""))
            local sender = tostring(Util.SafeVal(a2, ""))
            if msg ~= "" then
                app:Emit("boss.alert", {
                    kind = BOSS_ALERT_KIND[event],
                    sender = string.sub(sender, 1, 64),
                    text = string.sub(msg, 1, 200),
                    wow_ms = ts,
                })
            end
        elseif event == "START_TIMER" then
            emitCountdown(
                tonumber(Util.SafeVal(a1, 0)) or 0,
                tonumber(Util.SafeVal(a2, 0)) or 0,
                tonumber(Util.SafeVal(a3, 0)) or 0,
                ts
            )
        elseif event == "START_PLAYER_COUNTDOWN" then
            -- Payload: (initiatedBy, timeRemaining, totalTime, informChat, initiatedByName)
            emitCountdown(
                3,
                tonumber(Util.SafeVal(a2, 0)) or 0,
                tonumber(Util.SafeVal(a3, 0)) or 0,
                ts
            )
        elseif event == "CANCEL_PLAYER_COUNTDOWN" then
            emitCountdown(3, 0, 0, ts)
        elseif event == "INSTANCE_ENCOUNTER_ENGAGE_UNIT" then
            app:Emit("boss.engage", {
                active_units = listActiveBossUnits(Util),
                wow_ms = ts,
            })
        end
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

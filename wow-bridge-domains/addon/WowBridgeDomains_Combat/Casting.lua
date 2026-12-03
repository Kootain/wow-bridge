-- WowDomains_Combat: Capability `combat.casting` (real-time cast/channel/empower State + cast Event).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Casting = {}
NS.Casting = Casting

local function readUnitCast(Util, unit)
    -- 1. Check regular cast (UnitCastingInfo)
    if UnitCastingInfo then
        local ok, name, _, _, startMs, endMs, isTradeSkill, _, notInterruptible, spellId = pcall(UnitCastingInfo, unit)
        if ok and name ~= nil then
            return {
                casting = true,
                channeling = false,
                empowered = false,
                spell_name = tostring(Util.SafeVal(name, "")),
                spell_id = tonumber(Util.SafeVal(spellId, -1)) or -1,
                start_ms = tonumber(Util.SafeVal(startMs, 0)) or 0,
                end_ms = tonumber(Util.SafeVal(endMs, 0)) or 0,
                is_trade_skill = not not Util.SafeVal(isTradeSkill, false),
                not_interruptible = not not Util.SafeVal(notInterruptible, false),
            }
        end
    end

    -- 2. Check channel / empower cast (UnitChannelInfo)
    if UnitChannelInfo then
        local ok, name, _, _, startMs, endMs, isTradeSkill, notInterruptible, spellId, isEmpowered = pcall(UnitChannelInfo, unit)
        if ok and name ~= nil then
            return {
                casting = false,
                channeling = true,
                empowered = not not Util.SafeVal(isEmpowered, false),
                spell_name = tostring(Util.SafeVal(name, "")),
                spell_id = tonumber(Util.SafeVal(spellId, -1)) or -1,
                start_ms = tonumber(Util.SafeVal(startMs, 0)) or 0,
                end_ms = tonumber(Util.SafeVal(endMs, 0)) or 0,
                is_trade_skill = not not Util.SafeVal(isTradeSkill, false),
                not_interruptible = not not Util.SafeVal(notInterruptible, false),
            }
        end
    end

    return {
        casting = false,
        channeling = false,
        empowered = false,
        spell_name = "",
        spell_id = 0,
        start_ms = 0,
        end_ms = 0,
        is_trade_skill = false,
        not_interruptible = false,
    }
end

local EVENT_KIND_MAP = {
    UNIT_SPELLCAST_START         = "start",
    UNIT_SPELLCAST_STOP          = "stop",
    UNIT_SPELLCAST_SUCCEEDED     = "succeeded",
    UNIT_SPELLCAST_INTERRUPTED   = "interrupted",
    UNIT_SPELLCAST_FAILED        = "failed",
    UNIT_SPELLCAST_CHANNEL_START = "channel_start",
    UNIT_SPELLCAST_CHANNEL_STOP  = "channel_stop",
    UNIT_SPELLCAST_EMPOWER_START = "empower_start",
    UNIT_SPELLCAST_EMPOWER_STOP  = "empower_stop",
}

function Casting.Mount(app)
    local Util = getUtil()
    local cached = {}

    local function refreshState()
        local p = readUnitCast(Util, "player")
        local t = Util.SafeBool(UnitExists, "target") and readUnitCast(Util, "target") or {
            casting = false,
            channeling = false,
            spell_id = 0,
            spell_name = "",
            not_interruptible = false,
        }
        -- Positional array: [flags_mask, spell_id, spell_name, start_ms, end_ms, target_spell_id, target_spell_name] (~14B idle)
        local flags = 0
        if p.casting           then flags = flags + 1 end
        if p.channeling        then flags = flags + 2 end
        if p.empowered         then flags = flags + 4 end
        if p.not_interruptible then flags = flags + 8 end
        if p.is_trade_skill    then flags = flags + 16 end
        if t.casting           then flags = flags + 32 end
        if t.channeling        then flags = flags + 64 end
        if t.not_interruptible then flags = flags + 128 end
        cached = {
            flags,
            p.spell_id,
            string.sub(p.spell_name, 1, 48),
            p.start_ms,
            p.end_ms,
            t.spell_id,
            string.sub(t.spell_name, 1, 48),
        }
    end

    refreshState()

    app:State("casting", function()
        return cached
    end)

    local evFrame = CreateFrame("Frame")
    local events = {
        "UNIT_SPELLCAST_START",
        "UNIT_SPELLCAST_STOP",
        "UNIT_SPELLCAST_FAILED",
        "UNIT_SPELLCAST_INTERRUPTED",
        "UNIT_SPELLCAST_DELAYED",
        "UNIT_SPELLCAST_SUCCEEDED",
        "UNIT_SPELLCAST_CHANNEL_START",
        "UNIT_SPELLCAST_CHANNEL_STOP",
        "UNIT_SPELLCAST_CHANNEL_UPDATE",
        "UNIT_SPELLCAST_EMPOWER_START",
        "UNIT_SPELLCAST_EMPOWER_STOP",
        "UNIT_SPELLCAST_EMPOWER_UPDATE",
        "UNIT_SPELLCAST_INTERRUPTIBLE",
        "UNIT_SPELLCAST_NOT_INTERRUPTIBLE",
        "PLAYER_TARGET_CHANGED",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end

    evFrame:SetScript("OnEvent", function(_, event, unit, _, spellId)
        if event == "PLAYER_TARGET_CHANGED" then
            refreshState()
            return
        end
        if unit ~= "player" and unit ~= "target" then
            return
        end
        refreshState()

        local kind = EVENT_KIND_MAP[event]
        if kind then
            local safeSpellId = tonumber(Util.SafeVal(spellId, -1)) or -1
            local spellName = ""
            if safeSpellId > 0 and C_Spell and C_Spell.GetSpellName then
                spellName = Util.SafeStr(C_Spell.GetSpellName, safeSpellId)
            end
            app:Emit("cast", {
                unit = unit,
                kind = kind,
                spell_id = safeSpellId,
                spell_name = spellName,
            })
        end
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

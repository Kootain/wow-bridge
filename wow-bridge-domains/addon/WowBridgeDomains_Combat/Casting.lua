-- WowBridgeDomains_Combat: Capability `combat.casting` (real-time cast/channel/empower State + cast Event).
-- Resilient against WoW 12.x Secret values on `UnitCastingInfo` / `UnitChannelInfo`:
--   * Captures `start_ms`, `end_ms`, `spell_id`, `spell_name` from UnitCastingInfo/UnitChannelInfo
--     when plain, falling back to `UNIT_SPELLCAST_*` event metadata + `GetTime()*1000` + cached
--     spell cast times when 12.x marks cast fields as Secret in combat.
--   * Emits monotonic `elapsed_ms`, `remaining_ms`, and `total_cast_ms` (updated on events and at
--     50ms intervals strictly while casting/channeling/empowering; 0 overhead when idle).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Casting = {}
NS.Casting = Casting

local PROGRESS_TICK_SEC = 0.05

local function nowMs()
    if GetTime then
        local ok, t = pcall(GetTime)
        if ok and type(t) == "number" then
            return math.floor(t * 1000 + 0.5)
        end
    end
    return 0
end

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
    local spellCastTimeCache = {} -- spellId -> castTimeMs (populated out-of-combat or when plain)
    local spellNameCache = {}     -- spellId -> localized spell name
    local progressTicker = nil

    -- Fallback tracker for 12.x Secret cast fields
    local track = {
        active = false,
        isChannel = false,
        isEmpower = false,
        spellId = 0,
        spellName = "",
        startMs = 0,
        endMs = 0,
        totalMs = 0,
    }

    local function lookupSpellMeta(spellId)
        if not spellId or spellId <= 0 then
            return "", 0
        end
        local name = spellNameCache[spellId]
        local castMs = spellCastTimeCache[spellId]
        if (not name or name == "") and C_Spell and C_Spell.GetSpellName then
            local n = Util.SafeStr(C_Spell.GetSpellName, spellId)
            if n ~= "" then
                name = n
                spellNameCache[spellId] = n
            end
        end
        if C_Spell and C_Spell.GetSpellInfo then
            local ok, info = pcall(C_Spell.GetSpellInfo, spellId)
            if ok and type(info) == "table" then
                if (not name or name == "") and info.name and not Util.IsSecret(info.name) then
                    name = tostring(info.name)
                    spellNameCache[spellId] = name
                end
                local ct = Util.SafeVal(info.castTime, nil)
                if type(ct) == "number" and ct >= 0 then
                    castMs = ct
                    spellCastTimeCache[spellId] = ct
                end
            end
        elseif GetSpellInfo then
            local ok, n, _, _, ct = pcall(GetSpellInfo, spellId)
            if ok then
                if (not name or name == "") and n and not Util.IsSecret(n) then
                    name = tostring(n)
                    spellNameCache[spellId] = name
                end
                local safeCt = Util.SafeVal(ct, nil)
                if type(safeCt) == "number" and safeCt >= 0 then
                    castMs = safeCt
                    spellCastTimeCache[spellId] = safeCt
                end
            end
        end
        return name or "", castMs or 0
    end

    local function stopProgressTicker()
        if progressTicker and progressTicker.Cancel then
            pcall(progressTicker.Cancel, progressTicker)
        end
        progressTicker = nil
    end

    local function buildAndCacheState()
        local now = nowMs()
        local p = readUnitCast(Util, "player")
        local pActive = p.casting or p.channeling or p.empowered

        if pActive then
            -- Reconcile plain UnitCastingInfo/UnitChannelInfo with fallback tracker
            if p.spell_id > 0 then
                track.spellId = p.spell_id
            elseif track.active and track.spellId > 0 then
                p.spell_id = track.spellId
            end

            if p.spell_name ~= "" then
                track.spellName = p.spell_name
            elseif track.active and track.spellName ~= "" then
                p.spell_name = track.spellName
            elseif p.spell_id > 0 then
                local resolved = lookupSpellMeta(p.spell_id)
                if resolved ~= "" then
                    p.spell_name = resolved
                    track.spellName = resolved
                end
            end

            if p.start_ms > 0 and p.end_ms > p.start_ms then
                track.startMs = p.start_ms
                track.endMs = p.end_ms
                track.totalMs = p.end_ms - p.start_ms
            elseif track.active and track.startMs > 0 then
                p.start_ms = track.startMs
                if track.endMs > track.startMs then
                    p.end_ms = track.endMs
                end
            end
            track.active = true
            track.isChannel = p.channeling
            track.isEmpower = p.empowered
        elseif track.active then
            -- UnitCastingInfo/UnitChannelInfo returned nil: cast finished or canceled
            track.active = false
            track.spellId = 0
            track.spellName = ""
            track.startMs = 0
            track.endMs = 0
            track.totalMs = 0
        end

        local elapsedMs = 0
        local remainingMs = 0
        local totalCastMs = 0
        if pActive then
            if p.start_ms > 0 and p.end_ms > p.start_ms then
                totalCastMs = p.end_ms - p.start_ms
                elapsedMs = math.max(0, math.min(totalCastMs, now - p.start_ms))
                remainingMs = math.max(0, p.end_ms - now)
            elseif track.startMs > 0 then
                totalCastMs = track.totalMs
                elapsedMs = math.max(0, now - track.startMs)
                if totalCastMs > 0 then
                    if elapsedMs > totalCastMs then
                        elapsedMs = totalCastMs
                    end
                    remainingMs = math.max(0, totalCastMs - elapsedMs)
                end
            end
        end

        local t = Util.SafeBool(UnitExists, "target") and readUnitCast(Util, "target") or {
            casting = false,
            channeling = false,
            spell_id = 0,
            spell_name = "",
            not_interruptible = false,
        }

        -- Positional array (10 elements; indices 1..7 backward-compatible):
        -- [flags_mask, spell_id, spell_name, start_ms, end_ms,
        --  target_spell_id, target_spell_name, elapsed_ms, remaining_ms, total_cast_ms]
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
            elapsedMs,
            remainingMs,
            totalCastMs,
        }

        if pActive then
            if not progressTicker and C_Timer and C_Timer.NewTicker then
                progressTicker = C_Timer.NewTicker(PROGRESS_TICK_SEC, function()
                    buildAndCacheState()
                end)
            end
        else
            stopProgressTicker()
        end
    end

    buildAndCacheState()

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
            buildAndCacheState()
            return
        end
        if unit ~= "player" and unit ~= "target" then
            return
        end

        local safeSpellId = tonumber(Util.SafeVal(spellId, -1)) or -1
        local spellName, estCastMs = "", 0
        if safeSpellId > 0 then
            spellName, estCastMs = lookupSpellMeta(safeSpellId)
        end

        if unit == "player" then
            if event == "UNIT_SPELLCAST_START"
                or event == "UNIT_SPELLCAST_CHANNEL_START"
                or event == "UNIT_SPELLCAST_EMPOWER_START" then
                local now = nowMs()
                track.active = true
                track.isChannel = (event == "UNIT_SPELLCAST_CHANNEL_START" or event == "UNIT_SPELLCAST_EMPOWER_START")
                track.isEmpower = (event == "UNIT_SPELLCAST_EMPOWER_START")
                track.spellId = safeSpellId > 0 and safeSpellId or 0
                track.spellName = spellName
                track.startMs = now
                track.totalMs = estCastMs
                track.endMs = (estCastMs > 0) and (now + estCastMs) or 0
            elseif event == "UNIT_SPELLCAST_STOP"
                or event == "UNIT_SPELLCAST_INTERRUPTED"
                or event == "UNIT_SPELLCAST_FAILED"
                or event == "UNIT_SPELLCAST_CHANNEL_STOP"
                or event == "UNIT_SPELLCAST_EMPOWER_STOP" then
                track.active = false
            end
        end

        buildAndCacheState()

        local kind = EVENT_KIND_MAP[event]
        if kind then
            app:Emit("cast", {
                unit = unit,
                kind = kind,
                spell_id = safeSpellId,
                spell_name = spellName,
            })
        end
    end)

    return function()
        stopProgressTicker()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

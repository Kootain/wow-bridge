-- WowBridgeDomains_Combat: Capability `combat.meter`
-- Wraps Blizzard's native WoW 12.x `C_DamageMeter` API:
--   * Real-time `State("meter")` on FAST channel (ReadOnly, works in-combat AND out-of-combat):
--     exposes `available`, `in_combat`, `cvar_enabled`, `current_session_id`,
--     `last_completed_session_id`, `session_count`, and `current_session_name` so callers can
--     read the active combat `session_id` at any moment.
--   * Discrete events: `meter.updated` (on session id / combat completion transitions) and
--     `meter.reset` (on `DAMAGE_METER_RESET`) to trigger daemon query cache invalidation.
--   * On-demand Queries (DATA channel):
--       - `meter.sessions`: list available sessions (works anytime, including in combat).
--       - `meter.session`:  out-of-combat aggregated breakdown for a session_id / session_type.
--       - `meter.source`:   out-of-combat per-spell & per-target breakdown for one unit.
--       - `meter.summary`:  out-of-combat multi-metric post-combat report in a single RPC.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Meter = {}
NS.Meter = Meter

local COMBAT_POLL_SEC = 0.5

local METER_TYPE_BY_NAME = {
    damage_done            = 0,
    dps                    = 1,
    healing_done           = 2,
    hps                    = 3,
    absorbs                = 4,
    interrupts             = 5,
    dispels                = 6,
    damage_taken           = 7,
    avoidable_damage_taken = 8,
    deaths                 = 9,
    enemy_damage_taken     = 10,
}

local METER_NAME_BY_ID = {
    [0]  = "damage_done",
    [1]  = "dps",
    [2]  = "healing_done",
    [3]  = "hps",
    [4]  = "absorbs",
    [5]  = "interrupts",
    [6]  = "dispels",
    [7]  = "damage_taken",
    [8]  = "avoidable_damage_taken",
    [9]  = "deaths",
    [10] = "enemy_damage_taken",
}

local SESSION_TYPE_BY_NAME = {
    overall = 0,
    current = 1,
    expired = 2,
}

local SESSION_NAME_BY_ID = {
    [0] = "overall",
    [1] = "current",
    [2] = "expired",
}

local DEFAULT_SUMMARY_TYPES = {
    "damage_done",
    "healing_done",
    "damage_taken",
    "interrupts",
    "dispels",
    "deaths",
}

local function resolveMeterType(raw)
    if type(raw) == "number" then
        local id = math.floor(raw)
        local name = METER_NAME_BY_ID[id]
        if name then
            return id, name
        end
        return nil, nil
    end
    if type(raw) == "string" and raw ~= "" then
        local key = string.lower(raw)
        local id = METER_TYPE_BY_NAME[key]
        if id ~= nil then
            return id, key
        end
        local n = tonumber(raw)
        if n and METER_NAME_BY_ID[math.floor(n)] then
            local fid = math.floor(n)
            return fid, METER_NAME_BY_ID[fid]
        end
        return nil, nil
    end
    return 0, "damage_done"
end

local function resolveSessionType(raw)
    if type(raw) == "number" then
        local id = math.floor(raw)
        local name = SESSION_NAME_BY_ID[id]
        if name then
            return id, name
        end
        return nil, nil
    end
    if type(raw) == "string" and raw ~= "" then
        local key = string.lower(raw)
        local id = SESSION_TYPE_BY_NAME[key]
        if id ~= nil then
            return id, key
        end
        return nil, nil
    end
    return 1, "current"
end

local function isMeterAvailable(Util)
    if not (C_DamageMeter and C_DamageMeter.IsDamageMeterAvailable) then
        return false, "API_UNAVAILABLE"
    end
    local ok, avail, reason = pcall(C_DamageMeter.IsDamageMeterAvailable)
    if not ok then
        return false, "CALL_FAILED"
    end
    return not not Util.SafeVal(avail, false), tostring(Util.SafeVal(reason, ""))
end

local function readAvailableSessions(Util)
    if not (C_DamageMeter and C_DamageMeter.GetAvailableCombatSessions) then
        return {}
    end
    local ok, raw = pcall(C_DamageMeter.GetAvailableCombatSessions)
    if not ok or type(raw) ~= "table" then
        return {}
    end
    local out = {}
    for i = 1, #raw do
        local item = raw[i]
        if type(item) == "table" then
            local sid = tonumber(Util.SafeVal(item.sessionID, 0)) or 0
            local name = tostring(Util.SafeVal(item.name, ""))
            local dur = Util.SafeVal(item.durationSeconds, nil)
            if type(dur) ~= "number" then
                dur = nil
            end
            out[#out + 1] = {
                session_id = sid,
                name = string.sub(name, 1, 64),
                duration_sec = dur,
            }
        end
    end
    return out
end

local function lookupSpellName(Util, spellId)
    if not spellId or spellId <= 0 then
        return ""
    end
    if C_Spell and C_Spell.GetSpellName then
        local n = Util.SafeStr(C_Spell.GetSpellName, spellId)
        if n ~= "" then
            return n
        end
    end
    if GetSpellInfo then
        local ok, n = pcall(GetSpellInfo, spellId)
        if ok and n and not Util.IsSecret(n) then
            return tostring(n)
        end
    end
    return ""
end

local function encodeSpellEntry(Util, sp)
    if type(sp) ~= "table" then
        return nil
    end
    local spellId = tonumber(Util.SafeVal(sp.spellID, 0)) or 0
    local entry = {
        spell_id = spellId,
        spell_name = string.sub(lookupSpellName(Util, spellId), 1, 64),
        total_amount = tonumber(Util.SafeVal(sp.totalAmount, 0)) or 0,
        amount_per_second = tonumber(Util.SafeVal(sp.amountPerSecond, 0)) or 0,
        overkill_amount = tonumber(Util.SafeVal(sp.overkillAmount, 0)) or 0,
        creature_name = string.sub(tostring(Util.SafeVal(sp.creatureName, "")), 1, 48),
        is_avoidable = not not Util.SafeVal(sp.isAvoidable, false),
        is_deadly = not not Util.SafeVal(sp.isDeadly, false),
    }
    local d = sp.combatSpellDetails
    if type(d) == "table" then
        entry.details = {
            unit_name = string.sub(tostring(Util.SafeVal(d.unitName, "")), 1, 48),
            unit_class_file = tostring(Util.SafeVal(d.unitClassFilename, "")),
            classification = tostring(Util.SafeVal(d.classification, "")),
            is_pet = not not Util.SafeVal(d.isPet, false),
            is_mob = not not Util.SafeVal(d.isMob, false),
            amount = tonumber(Util.SafeVal(d.amount, 0)) or 0,
        }
    end
    return entry
end

local function fetchSourceSpells(Util, sessionId, sessionTypeId, meterTypeId, sourceGuid, sourceCreatureId)
    if not C_DamageMeter then
        return nil
    end
    local guidArg = (type(sourceGuid) == "string" and sourceGuid ~= "") and sourceGuid or nil
    local cidArg = (type(sourceCreatureId) == "number" and sourceCreatureId > 0) and sourceCreatureId or nil
    local ok, raw
    if sessionId and sessionId > 0 and C_DamageMeter.GetCombatSessionSourceFromID then
        ok, raw = pcall(C_DamageMeter.GetCombatSessionSourceFromID, sessionId, meterTypeId, guidArg, cidArg)
    elseif C_DamageMeter.GetCombatSessionSourceFromType then
        ok, raw = pcall(C_DamageMeter.GetCombatSessionSourceFromType, sessionTypeId, meterTypeId, guidArg, cidArg)
    else
        return nil
    end
    if not ok or type(raw) ~= "table" then
        return nil
    end
    local spells = {}
    local rawSpells = Util.SafeVal(raw.combatSpells, nil)
    if type(rawSpells) == "table" then
        for i = 1, #rawSpells do
            local enc = encodeSpellEntry(Util, rawSpells[i])
            if enc then
                spells[#spells + 1] = enc
            end
        end
    end
    return {
        total_amount = tonumber(Util.SafeVal(raw.totalAmount, 0)) or 0,
        max_amount = tonumber(Util.SafeVal(raw.maxAmount, 0)) or 0,
        spells = spells,
    }
end

local function fetchSessionData(Util, sessionId, sessionTypeId, meterTypeId, meterTypeName, sessionTypeName, opts)
    opts = opts or {}
    local ok, raw
    if sessionId and sessionId > 0 and C_DamageMeter.GetCombatSessionFromID then
        ok, raw = pcall(C_DamageMeter.GetCombatSessionFromID, sessionId, meterTypeId)
    elseif C_DamageMeter.GetCombatSessionFromType then
        ok, raw = pcall(C_DamageMeter.GetCombatSessionFromType, sessionTypeId, meterTypeId)
    else
        return nil, "API_UNAVAILABLE"
    end
    if not ok or type(raw) ~= "table" then
        return nil, "SESSION_NOT_FOUND"
    end

    local includeSpells = not not opts.include_spells
    local playerOnly = not not opts.player_only
    local limit = tonumber(opts.limit) or 0

    local sources = {}
    local rawSources = Util.SafeVal(raw.combatSources, nil)
    if type(rawSources) == "table" then
        for i = 1, #rawSources do
            local src = rawSources[i]
            if type(src) == "table" then
                local isLocal = not not Util.SafeVal(src.isLocalPlayer, false)
                if not playerOnly or isLocal then
                    local guid = tostring(Util.SafeVal(src.sourceGUID, ""))
                    local cid = Util.SafeVal(src.sourceCreatureID, nil)
                    if type(cid) ~= "number" then
                        cid = nil
                    end
                    local item = {
                        source_guid = guid,
                        source_creature_id = cid,
                        name = string.sub(tostring(Util.SafeVal(src.name, "")), 1, 48),
                        class_file = tostring(Util.SafeVal(src.classFilename, "")),
                        total_amount = tonumber(Util.SafeVal(src.totalAmount, 0)) or 0,
                        amount_per_second = tonumber(Util.SafeVal(src.amountPerSecond, 0)) or 0,
                        is_local_player = isLocal,
                        death_recap_id = tonumber(Util.SafeVal(src.deathRecapID, 0)) or 0,
                        death_time_sec = tonumber(Util.SafeVal(src.deathTimeSeconds, 0)) or 0,
                        classification = tostring(Util.SafeVal(src.classification, "")),
                        display_type = tonumber(Util.SafeVal(src.sourceDisplayType, 0)) or 0,
                        faction_group = tostring(Util.SafeVal(src.factionGroup, "")),
                    }
                    if includeSpells and (guid ~= "" or cid ~= nil) then
                        local spData = fetchSourceSpells(Util, sessionId, sessionTypeId, meterTypeId, guid, cid)
                        if spData then
                            item.spells = spData.spells
                        end
                    end
                    sources[#sources + 1] = item
                    if limit > 0 and #sources >= limit then
                        break
                    end
                end
            end
        end
    end

    local dur = Util.SafeVal(raw.durationSeconds, nil)
    if type(dur) ~= "number" then
        dur = nil
    end

    return {
        session_id = (sessionId and sessionId > 0) and sessionId or nil,
        session_type = sessionTypeName,
        meter_type = meterTypeName,
        meter_type_id = meterTypeId,
        total_amount = tonumber(Util.SafeVal(raw.totalAmount, 0)) or 0,
        max_amount = tonumber(Util.SafeVal(raw.maxAmount, 0)) or 0,
        duration_sec = dur,
        sources = sources,
    }, nil
end

function Meter.Mount(app)
    local Util = getUtil()
    local combatTicker = nil

    local currentSessionId = 0
    local currentSessionName = ""
    local lastCompletedSessionId = 0
    local sessionCount = 0
    local lastEmittedSessionId = 0
    local lastEmittedCompletedId = 0

    local cachedState = { 0, 0, 0, 0, "" }

    local function stopCombatTicker()
        if combatTicker and combatTicker.Cancel then
            pcall(combatTicker.Cancel, combatTicker)
        end
        combatTicker = nil
    end

    local function refreshState(hintSessionId, reason)
        local avail = isMeterAvailable(Util)
        local inCombat = Util.SafeBool(InCombatLockdown)
        local cvarOn = false
        if GetCVarBool then
            cvarOn = Util.SafeBool(GetCVarBool, "damageMeterEnabled")
        end

        local sessions = readAvailableSessions(Util)
        sessionCount = #sessions

        local newestId = 0
        local newestName = ""
        for i = 1, #sessions do
            local s = sessions[i]
            if s.session_id >= newestId then
                newestId = s.session_id
                newestName = s.name
            end
        end

        if type(hintSessionId) == "number" and hintSessionId > 0 then
            currentSessionId = hintSessionId
        elseif newestId > currentSessionId then
            currentSessionId = newestId
            currentSessionName = newestName
        elseif sessionCount == 0 and not inCombat then
            currentSessionId = 0
            currentSessionName = ""
        end

        if currentSessionId > 0 then
            for i = 1, #sessions do
                if sessions[i].session_id == currentSessionId then
                    currentSessionName = sessions[i].name
                    break
                end
            end
        end

        if reason == "combat_end" and currentSessionId > 0 then
            lastCompletedSessionId = currentSessionId
        elseif not inCombat and lastCompletedSessionId == 0 and currentSessionId > 0 then
            lastCompletedSessionId = currentSessionId
        end

        local flags = 0
        if avail    then flags = flags + 1 end
        if inCombat then flags = flags + 2 end
        if cvarOn   then flags = flags + 4 end

        -- Positional array (5 elements) on FAST channel:
        -- [flags_mask, current_session_id, last_completed_session_id, session_count, current_session_name]
        cachedState = {
            flags,
            currentSessionId,
            lastCompletedSessionId,
            sessionCount,
            string.sub(currentSessionName, 1, 48),
        }

        if inCombat then
            if not combatTicker and C_Timer and C_Timer.NewTicker then
                combatTicker = C_Timer.NewTicker(COMBAT_POLL_SEC, function()
                    refreshState(nil, "poll")
                end)
            end
        else
            stopCombatTicker()
        end

        if reason == "combat_end"
            or currentSessionId ~= lastEmittedSessionId
            or lastCompletedSessionId ~= lastEmittedCompletedId then
            lastEmittedSessionId = currentSessionId
            lastEmittedCompletedId = lastCompletedSessionId
            app:Emit("meter.updated", {
                current_session_id = currentSessionId,
                last_completed_session_id = lastCompletedSessionId,
                session_count = sessionCount,
                in_combat = inCombat,
                reason = reason or "update",
            })
        end
    end

    refreshState(nil, "mount")

    app:State("meter", function()
        return cachedState
    end)

    -- Query 1: meter.sessions (works in-combat AND out-of-combat)
    app:HandleQuery("meter.sessions", function()
        refreshState(nil, "query")
        local avail, reason = isMeterAvailable(Util)
        local inCombat = Util.SafeBool(InCombatLockdown)
        local sessions = readAvailableSessions(Util)
        return {
            available = avail,
            failure_reason = reason,
            in_combat = inCombat,
            current_session_id = currentSessionId,
            last_completed_session_id = lastCompletedSessionId,
            sessions = sessions,
        }
    end)

    -- Query 2: meter.session (post-combat aggregated stats for one meter_type)
    app:HandleQuery("meter.session", function(params)
        params = type(params) == "table" and params or {}
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT_SECRET" }, "UNREADABLE"
        end
        local avail, failReason = isMeterAvailable(Util)
        if not avail then
            return { error = failReason ~= "" and failReason or "DAMAGE_METER_UNAVAILABLE" }, "UNREADABLE"
        end

        local meterTypeId, meterTypeName = resolveMeterType(params.meter_type)
        if meterTypeId == nil then
            return { error = "INVALID_METER_TYPE" }, "BAD_PARAMS"
        end
        local sessionTypeId, sessionTypeName = resolveSessionType(params.session_type)
        if sessionTypeId == nil then
            return { error = "INVALID_SESSION_TYPE" }, "BAD_PARAMS"
        end

        local sid = tonumber(params.session_id) or 0
        local data, err = fetchSessionData(Util, sid, sessionTypeId, meterTypeId, meterTypeName, sessionTypeName, params)
        if not data then
            return { error = err or "SESSION_NOT_FOUND" }, "UNREADABLE"
        end
        return data
    end)

    -- Query 3: meter.source (post-combat per-spell & per-target breakdown for one unit)
    app:HandleQuery("meter.source", function(params)
        params = type(params) == "table" and params or {}
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT_SECRET" }, "UNREADABLE"
        end
        local avail, failReason = isMeterAvailable(Util)
        if not avail then
            return { error = failReason ~= "" and failReason or "DAMAGE_METER_UNAVAILABLE" }, "UNREADABLE"
        end

        local meterTypeId, meterTypeName = resolveMeterType(params.meter_type)
        if meterTypeId == nil then
            return { error = "INVALID_METER_TYPE" }, "BAD_PARAMS"
        end
        local sessionTypeId, sessionTypeName = resolveSessionType(params.session_type)
        if sessionTypeId == nil then
            return { error = "INVALID_SESSION_TYPE" }, "BAD_PARAMS"
        end

        local sid = tonumber(params.session_id) or 0
        local sourceGuid = type(params.source_guid) == "string" and params.source_guid or ""
        local sourceCid = tonumber(params.source_creature_id) or nil
        if (sourceGuid == "" and sourceCid == nil) or params.local_player == true then
            sourceGuid = Util.SafeStr(UnitGUID, "player")
        end

        local spData = fetchSourceSpells(Util, sid, sessionTypeId, meterTypeId, sourceGuid, sourceCid)
        if not spData then
            return { error = "SOURCE_NOT_FOUND" }, "UNREADABLE"
        end
        return {
            session_id = sid > 0 and sid or nil,
            session_type = sessionTypeName,
            meter_type = meterTypeName,
            meter_type_id = meterTypeId,
            source_guid = sourceGuid,
            source_creature_id = sourceCid,
            total_amount = spData.total_amount,
            max_amount = spData.max_amount,
            spells = spData.spells,
        }
    end)

    -- Query 4: meter.summary (post-combat multi-metric snapshot in a single RPC)
    app:HandleQuery("meter.summary", function(params)
        params = type(params) == "table" and params or {}
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT_SECRET" }, "UNREADABLE"
        end
        local avail, failReason = isMeterAvailable(Util)
        if not avail then
            return { error = failReason ~= "" and failReason or "DAMAGE_METER_UNAVAILABLE" }, "UNREADABLE"
        end

        local sessionTypeId, sessionTypeName = resolveSessionType(params.session_type)
        if sessionTypeId == nil then
            return { error = "INVALID_SESSION_TYPE" }, "BAD_PARAMS"
        end
        local sid = tonumber(params.session_id) or 0
        local reqTypes = (type(params.types) == "table" and #params.types > 0) and params.types or DEFAULT_SUMMARY_TYPES

        local metrics = {}
        local durationSec = nil
        for i = 1, #reqTypes do
            local mtId, mtName = resolveMeterType(reqTypes[i])
            if mtId ~= nil then
                local data = fetchSessionData(Util, sid, sessionTypeId, mtId, mtName, sessionTypeName, {
                    player_only = params.player_only,
                    include_spells = params.include_spells,
                    limit = params.limit,
                })
                if data then
                    metrics[mtName] = data
                    if durationSec == nil and data.duration_sec ~= nil then
                        durationSec = data.duration_sec
                    end
                end
            end
        end

        return {
            session_id = sid > 0 and sid or nil,
            session_type = sessionTypeName,
            duration_sec = durationSec,
            metrics = metrics,
        }
    end)

    local evFrame = CreateFrame("Frame")
    local events = {
        "DAMAGE_METER_COMBAT_SESSION_UPDATED",
        "DAMAGE_METER_CURRENT_SESSION_UPDATED",
        "DAMAGE_METER_RESET",
        "PLAYER_REGEN_DISABLED",
        "PLAYER_REGEN_ENABLED",
        "ENCOUNTER_START",
        "ENCOUNTER_END",
        "PLAYER_ENTERING_WORLD",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end

    evFrame:SetScript("OnEvent", function(_, event, a1, a2)
        if event == "DAMAGE_METER_COMBAT_SESSION_UPDATED" then
            local sid = tonumber(Util.SafeVal(a2, 0)) or 0
            refreshState(sid > 0 and sid or nil, "session_updated")
        elseif event == "DAMAGE_METER_CURRENT_SESSION_UPDATED" then
            refreshState(nil, "current_updated")
        elseif event == "DAMAGE_METER_RESET" then
            currentSessionId = 0
            currentSessionName = ""
            lastCompletedSessionId = 0
            sessionCount = 0
            lastEmittedSessionId = 0
            lastEmittedCompletedId = 0
            refreshState(nil, "reset")
            app:Emit("meter.reset", { reset = true })
        elseif event == "PLAYER_REGEN_DISABLED" then
            refreshState(nil, "combat_start")
        elseif event == "PLAYER_REGEN_ENABLED" then
            refreshState(nil, "combat_end")
        elseif event == "ENCOUNTER_START" then
            refreshState(nil, "encounter_start")
        elseif event == "ENCOUNTER_END" then
            refreshState(nil, "encounter_end")
        else
            refreshState(nil, "world")
        end
    end)

    return function()
        stopCombatTicker()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

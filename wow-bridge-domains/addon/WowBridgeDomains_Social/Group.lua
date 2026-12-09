-- WowBridgeDomains_Social: Capability `social.group` (strictly ReadOnly)
-- Provides zero-pixel party/raid roster state with four synchronized primitives:
--   * `State("group")` on FAST channel: `[flags_mask, size, roster_rev, updated_wow_ms]`.
--   * `Stream("roster", ..., { mode = "latest" })` on DATA channel: pushed on debounced roster/icon
--     changes AND every 8s while in a group so late-joining daemons or dropped frames self-heal
--     with zero uplink.
--   * Discrete events: `group.changed`, `raid_target.changed`, `ready_check`.
--   * On-demand `HandleQuery("group.members")` for explicit full snapshot reads.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Group = {}
NS.Group = Group

local KEEPALIVE_SEC = 8.0
local DEBOUNCE_SEC = 0.25
local MARKED_POLL_SEC = 0.30
local MAX_MARKED_ROWS = 12

local ROLE_ENUM = {
    NONE = 0,
    TANK = 1,
    HEALER = 2,
    DAMAGER = 3,
}

local RAID_ROLE_ENUM = {
    NONE = 0,
    MAINTANK = 1,
    MAINASSIST = 2,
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

local function splitShortName(fullName)
    if type(fullName) ~= "string" or fullName == "" then
        return ""
    end
    local short = fullName:match("^([^%-]+)")
    return short or fullName
end

local function safeRole(Util, unit)
    if UnitGroupRolesAssigned then
        local r = Util.SafeStr(UnitGroupRolesAssigned, unit)
        if ROLE_ENUM[r] ~= nil then
            return r
        end
    end
    return "NONE"
end

local function safeRaidIcon(Util, unit)
    if GetRaidTargetIndex then
        local idx = Util.SafeNumOrNil(GetRaidTargetIndex, unit)
        if idx and idx >= 1 and idx <= 8 then
            return math.floor(idx)
        end
    end
    return 0
end

local function readRawRaidIcon(unit)
    if not GetRaidTargetIndex then
        return nil
    end
    local ok, idx = pcall(GetRaidTargetIndex, unit)
    if ok then
        return idx
    end
    return nil
end

local function bindRawRaidIcon(mod, rowIdx, colIdx, unit)
    local idx = readRawRaidIcon(unit)
    if idx ~= nil then
        mod:SetFieldText(rowIdx, colIdx, idx)
    else
        mod:SetFieldText(rowIdx, colIdx, "")
    end
end

local function readRawUnitName(Util, unit)
    if Util and Util.SafeUnitName then
        local plain = Util.SafeUnitName(unit)
        if plain ~= "" then
            return plain
        end
    end
    if GetUnitName then
        local ok, n = pcall(GetUnitName, unit, false)
        if ok and n ~= nil then
            return n
        end
    end
    if UnitName then
        local ok, n = pcall(UnitName, unit)
        if ok and n ~= nil then
            return n
        end
    end
    return ""
end

local function isPlainSameUnit(Util, a, b)
    if a == b then
        return true
    end
    if UnitIsUnit then
        return Util.SafeBool(UnitIsUnit, a, b)
    end
    return false
end

local function isPlainGroupUnit(Util, unit)
    if isPlainSameUnit(Util, unit, "player") then
        return true
    end
    if UnitInParty and Util.SafeBool(UnitInParty, unit) then
        return true
    end
    if UnitInRaid and Util.SafeBool(UnitInRaid, unit) then
        return true
    end
    return false
end

local function safeUnitClassFile(Util, unit)
    if UnitClass then
        local ok, _, cf = pcall(UnitClass, unit)
        if ok and type(cf) == "string" and not Util.IsSecret(cf) then
            return cf
        end
    end
    return ""
end

local function safeUnitDisplayName(Util, unit)
    if Util and Util.SafeUnitName then
        local n = Util.SafeUnitName(unit)
        if n ~= "" then
            return n
        end
    end
    return Util.SafeStr(UnitName, unit)
end

local function encodeMemberCompact(m)
    local mFlags = 0
    if m.online then mFlags = mFlags + 1 end
    if m.dead   then mFlags = mFlags + 2 end
    return {
        m.unit,
        m.name,
        m.short_name,
        m.subgroup,
        m.class_file,
        ROLE_ENUM[m.role] or 0,
        RAID_ROLE_ENUM[m.raid_role] or 0,
        m.rank,
        mFlags,
        m.raid_target_icon,
        m.guid,
    }
end

function Group.Mount(app)
    local Util = getUtil()
    local rosterRev = 0
    local cachedState = { 0, 0, 0, 0 }
    local cachedNamed = {
        in_group = false,
        in_raid = false,
        size = 0,
        is_leader = false,
        is_assistant = false,
        roster_rev = 0,
        roster_synced = true,
        updated_wow_ms = 0,
        members = {},
    }
    local cachedStream = { r = 0, f = 0, s = 0, t = 0, m = {} }
    local lastTargets = {}
    local guidCacheByName = {}
    local deadCacheByUnit = {}
    local keepaliveTicker = nil
    local markedTicker = nil
    local rtMod = nil
    local rtmMod = nil
    local markedActiveRows = 0

    local function refreshMarkedUnits(mod)
        mod = mod or rtmMod
        if not mod then
            return
        end
        local candidates = {}
        local seenPlainIcons = {}
        local seenUnits = {}

        local function tryAddUnit(unit)
            if #candidates >= MAX_MARKED_ROWS then
                return
            end
            if not Util.SafeBool(UnitExists, unit) then
                return
            end
            local rawIcon = readRawRaidIcon(unit)
            if rawIcon == nil then
                return
            end
            -- Skip friendly party/raid units already covered by `dom_rt` + roster
            if isPlainGroupUnit(Util, unit) then
                return
            end
            -- Deduplicate by plain icon (when not Secret) or plain UnitIsUnit
            if not Util.IsSecret(rawIcon) then
                local num = tonumber(rawIcon)
                if not num or num < 1 or num > 8 then
                    return
                end
                local iconInt = math.floor(num)
                if seenPlainIcons[iconInt] then
                    return
                end
                seenPlainIcons[iconInt] = true
            end
            for i = 1, #seenUnits do
                if isPlainSameUnit(Util, unit, seenUnits[i]) then
                    return
                end
            end
            seenUnits[#seenUnits + 1] = unit
            candidates[#candidates + 1] = { unit = unit, icon = rawIcon }
        end

        -- Priority order: boss1..5 -> target -> focus -> visible nameplates -> teammate targets
        for i = 1, 5 do
            tryAddUnit("boss" .. tostring(i))
        end
        tryAddUnit("target")
        tryAddUnit("focus")

        local usedApiPlates = false
        if C_NamePlate and C_NamePlate.GetNamePlates then
            local ok, plates = pcall(C_NamePlate.GetNamePlates)
            if ok and type(plates) == "table" then
                usedApiPlates = true
                for i = 1, #plates do
                    local plate = plates[i]
                    local unit = plate and (plate.namePlateUnitToken or (plate.UnitFrame and plate.UnitFrame.unit))
                    if type(unit) == "string" and unit ~= "" then
                        tryAddUnit(unit)
                    end
                end
            end
        end
        if not usedApiPlates then
            for i = 1, 40 do
                tryAddUnit("nameplate" .. tostring(i))
            end
        end

        local inRaid = Util.SafeBool(IsInRaid)
        local inGroup = inRaid or Util.SafeBool(IsInGroup)
        local size = inGroup and Util.SafeNum(GetNumGroupMembers) or 0
        if inRaid and size > 0 then
            for i = 1, math.min(40, size) do
                if #candidates >= MAX_MARKED_ROWS then break end
                tryAddUnit("raid" .. tostring(i) .. "target")
            end
        elseif inGroup and size > 0 then
            for i = 1, math.min(4, math.max(0, size - 1)) do
                if #candidates >= MAX_MARKED_ROWS then break end
                tryAddUnit("party" .. tostring(i) .. "target")
            end
        end

        for r = 1, #candidates do
            local item = candidates[r]
            local u = item.unit
            local flags = 0
            if Util.SafeBool(UnitCanAttack, "player", u) then
                flags = flags + 1
            end
            if Util.SafeBool(UnitIsDeadOrGhost, u) then
                flags = flags + 2
            end
            local okHp, hp = pcall(UnitHealth, u)
            local okHpM, hpM = pcall(UnitHealthMax, u)
            mod:SetFieldText(r, 1, item.icon)
            mod:SetFieldText(r, 2, u)
            mod:SetFieldText(r, 3, readRawUnitName(Util, u))
            mod:SetFieldText(r, 4, tostring(flags))
            mod:SetFieldText(r, 5, (okHp and hp ~= nil) and hp or "")
            mod:SetFieldText(r, 6, (okHpM and hpM ~= nil) and hpM or "")
        end
        for r = #candidates + 1, MAX_MARKED_ROWS do
            for col = 1, 6 do
                mod:SetFieldText(r, col, "")
            end
        end
        markedActiveRows = #candidates
        mod:SetRowCount(markedActiveRows)
    end

    local function refreshRaidTargets(mod)
        mod = mod or rtMod
        if not mod then
            return
        end
        local inRaid = Util.SafeBool(IsInRaid)
        local inGroup = inRaid or Util.SafeBool(IsInGroup)
        local size = inGroup and Util.SafeNum(GetNumGroupMembers) or 0
        local rowIdx = 0

        if inRaid and size > 0 then
            local count = math.min(40, size)
            local chunks = math.ceil(count / 7)
            for c = 1, chunks do
                rowIdx = rowIdx + 1
                mod:SetFieldText(rowIdx, 1, "r" .. tostring(c))
                for j = 1, 7 do
                    local uIdx = (c - 1) * 7 + j
                    if uIdx <= count then
                        bindRawRaidIcon(mod, rowIdx, j + 1, "raid" .. tostring(uIdx))
                    else
                        mod:SetFieldText(rowIdx, j + 1, "")
                    end
                end
            end
        elseif inGroup and size > 0 then
            rowIdx = rowIdx + 1
            mod:SetFieldText(rowIdx, 1, "p")
            bindRawRaidIcon(mod, rowIdx, 2, "player")
            local partyCount = math.min(4, math.max(0, size - 1))
            for j = 1, 4 do
                if j <= partyCount then
                    bindRawRaidIcon(mod, rowIdx, j + 2, "party" .. tostring(j))
                else
                    mod:SetFieldText(rowIdx, j + 2, "")
                end
            end
            mod:SetFieldText(rowIdx, 7, "")
            mod:SetFieldText(rowIdx, 8, "")
        end

        local hasTarget = Util.SafeBool(UnitExists, "target")
        local hasFocus = Util.SafeBool(UnitExists, "focus")
        local soloSelfIcon = (not inGroup) and readRawRaidIcon("player") or nil
        if hasTarget or hasFocus or soloSelfIcon ~= nil then
            rowIdx = rowIdx + 1
            mod:SetFieldText(rowIdx, 1, "tf")
            if hasTarget then
                bindRawRaidIcon(mod, rowIdx, 2, "target")
            else
                mod:SetFieldText(rowIdx, 2, "")
            end
            if hasFocus then
                bindRawRaidIcon(mod, rowIdx, 3, "focus")
            else
                mod:SetFieldText(rowIdx, 3, "")
            end
            if soloSelfIcon ~= nil then
                mod:SetFieldText(rowIdx, 4, soloSelfIcon)
            else
                mod:SetFieldText(rowIdx, 4, "")
            end
            for col = 5, 8 do
                mod:SetFieldText(rowIdx, col, "")
            end
        end

        for r = rowIdx + 1, 7 do
            for col = 1, 8 do
                mod:SetFieldText(r, col, "")
            end
        end
        mod:SetRowCount(rowIdx)
    end

    local function collectMembers()
        local inRaid = Util.SafeBool(IsInRaid)
        local inGroup = inRaid or Util.SafeBool(IsInGroup)
        local size = inGroup and Util.SafeNum(GetNumGroupMembers) or 0
        local isLeader = inGroup and Util.SafeBool(UnitIsGroupLeader, "player") or false
        local isAssistant = inGroup and (isLeader or Util.SafeBool(UnitIsGroupAssistant, "player")) or false

        local members = {}
        local targets = {}

        if inRaid and size > 0 then
            for i = 1, size do
                local unit = "raid" .. tostring(i)
                local rName, rRank, rSubgroup, _, _, rFileName, _, rOnline, rIsDead, rRole = nil, 0, 1, nil, nil, "", nil, true, false, nil
                if GetRaidRosterInfo then
                    local ok, n, rk, sg, _, _, cf, _, onl, dead, rl = pcall(GetRaidRosterInfo, i)
                    if ok then
                        rName = Util.SafeVal(n, nil)
                        rRank = tonumber(Util.SafeVal(rk, 0)) or 0
                        rSubgroup = tonumber(Util.SafeVal(sg, 1)) or 1
                        rFileName = tostring(Util.SafeVal(cf, ""))
                        local onlVal = Util.SafeVal(onl, nil)
                        if onlVal ~= nil then rOnline = not not onlVal end
                        local deadVal = Util.SafeVal(dead, nil)
                        if deadVal ~= nil then rIsDead = not not deadVal end
                        rRole = Util.SafeVal(rl, nil)
                    end
                end

                local fullName = safeUnitDisplayName(Util, unit)
                if fullName == "" and type(rName) == "string" then
                    fullName = rName
                end
                if fullName ~= "" then
                    local shortName = splitShortName(fullName)
                    local classFile = rFileName ~= "" and rFileName or safeUnitClassFile(Util, unit)
                    local role = safeRole(Util, unit)
                    local raidRole = "NONE"
                    if type(rRole) == "string" then
                        local u = string.upper(rRole)
                        if RAID_ROLE_ENUM[u] ~= nil then
                            raidRole = u
                        end
                    end

                    local dead = rIsDead
                    if UnitIsDeadOrGhost then
                        local okD, d = pcall(UnitIsDeadOrGhost, unit)
                        if okD and d ~= nil and not Util.IsSecret(d) then
                            dead = not not d
                            deadCacheByUnit[unit] = dead
                        elseif deadCacheByUnit[unit] ~= nil then
                            dead = deadCacheByUnit[unit]
                        end
                    end

                    local online = rOnline
                    if UnitIsConnected then
                        local okC, c = pcall(UnitIsConnected, unit)
                        if okC and c ~= nil and not Util.IsSecret(c) then
                            online = not not c
                        end
                    end

                    local guid = ""
                    if UnitGUID then
                        local g = Util.SafeStr(UnitGUID, unit)
                        if g ~= "" then
                            guid = g
                            guidCacheByName[fullName] = g
                        elseif guidCacheByName[fullName] then
                            guid = guidCacheByName[fullName]
                        end
                    end

                    local icon = safeRaidIcon(Util, unit)
                    if icon > 0 then
                        targets[unit] = icon
                    end

                    members[#members + 1] = {
                        unit = unit,
                        name = fullName,
                        short_name = shortName,
                        subgroup = rSubgroup,
                        class_file = classFile,
                        role = role,
                        raid_role = raidRole,
                        rank = rRank,
                        online = online,
                        dead = dead,
                        raid_target_icon = icon,
                        guid = guid,
                    }
                end
            end
        elseif inGroup and size > 0 then
            local units = { "player" }
            for i = 1, math.max(0, size - 1) do
                units[#units + 1] = "party" .. tostring(i)
            end
            for idx = 1, #units do
                local unit = units[idx]
                if Util.SafeBool(UnitExists, unit) then
                    local fullName = safeUnitDisplayName(Util, unit)
                    if fullName ~= "" then
                        local isUnitLeader = Util.SafeBool(UnitIsGroupLeader, unit)
                        local online = true
                        if UnitIsConnected then
                            local okC, c = pcall(UnitIsConnected, unit)
                            if okC and c ~= nil and not Util.IsSecret(c) then
                                online = not not c
                            end
                        end
                        local dead = false
                        if UnitIsDeadOrGhost then
                            local okD, d = pcall(UnitIsDeadOrGhost, unit)
                            if okD and d ~= nil and not Util.IsSecret(d) then
                                dead = not not d
                                deadCacheByUnit[unit] = dead
                            elseif deadCacheByUnit[unit] ~= nil then
                                dead = deadCacheByUnit[unit]
                            end
                        end
                        local guid = ""
                        if UnitGUID then
                            local g = Util.SafeStr(UnitGUID, unit)
                            if g ~= "" then
                                guid = g
                                guidCacheByName[fullName] = g
                            elseif guidCacheByName[fullName] then
                                guid = guidCacheByName[fullName]
                            end
                        end
                        local icon = safeRaidIcon(Util, unit)
                        if icon > 0 then
                            targets[unit] = icon
                        end
                        members[#members + 1] = {
                            unit = unit,
                            name = fullName,
                            short_name = splitShortName(fullName),
                            subgroup = 1,
                            class_file = safeUnitClassFile(Util, unit),
                            role = safeRole(Util, unit),
                            raid_role = "NONE",
                            rank = isUnitLeader and 2 or 0,
                            online = online,
                            dead = dead,
                            raid_target_icon = icon,
                            guid = guid,
                        }
                    end
                end
            end
            size = #members
        else
            deadCacheByUnit = {}
        end

        return inGroup, inRaid, size, isLeader, isAssistant, members, targets
    end

    local function targetsDiffer(a, b)
        for k, v in pairs(a) do
            if b[k] ~= v then return true end
        end
        for k, v in pairs(b) do
            if a[k] ~= v then return true end
        end
        return false
    end

    local function pushRosterStream()
        app:Stream("roster", cachedStream, {
            mode = "latest",
            priority = "normal",
        })
    end

    local function refreshRoster(reason, emitEvents)
        local ts = wowMs(Util)
        local inGroup, inRaid, size, isLeader, isAssistant, members, targets = collectMembers()
        rosterRev = rosterRev + 1

        local flags = 0
        if inGroup     then flags = flags + 1 end
        if inRaid      then flags = flags + 2 end
        if isLeader    then flags = flags + 4 end
        if isAssistant then flags = flags + 8 end

        cachedState = { flags, size, rosterRev, ts }
        cachedNamed = {
            in_group = inGroup,
            in_raid = inRaid,
            size = size,
            is_leader = isLeader,
            is_assistant = isAssistant,
            roster_rev = rosterRev,
            roster_synced = true,
            updated_wow_ms = ts,
            members = members,
        }

        local compactMembers = {}
        for i = 1, #members do
            compactMembers[i] = encodeMemberCompact(members[i])
        end
        cachedStream = {
            r = rosterRev,
            f = flags,
            s = size,
            t = ts,
            m = compactMembers,
        }
        pushRosterStream()

        if emitEvents then
            if reason == "raid_target" then
                if targetsDiffer(lastTargets, targets) then
                    app:Emit("raid_target.changed", {
                        targets = targets,
                        wow_ms = ts,
                    })
                end
            else
                app:Emit("group.changed", {
                    in_group = inGroup,
                    in_raid = inRaid,
                    size = size,
                    roster_rev = rosterRev,
                    reason = reason or "roster_update",
                    wow_ms = ts,
                })
                if targetsDiffer(lastTargets, targets) then
                    app:Emit("raid_target.changed", {
                        targets = targets,
                        wow_ms = ts,
                    })
                end
            end
        end
        lastTargets = targets
        refreshRaidTargets()
        refreshMarkedUnits()
    end

    local debouncedRosterRefresh = Util.Debounce(DEBOUNCE_SEC, function(reason)
        refreshRoster(reason, true)
    end)

    rtMod = app:GlyphModule("dom_rt", {
        kind = "rows",
        fields = { 2, 1, 1, 1, 1, 1, 1, 1 },
        maxRows = 8, -- up to 6 raid chunks + 1 target/focus row + 1 spare row
        onRebuild = refreshRaidTargets,
    })

    rtmMod = app:GlyphModule("dom_rtm", {
        kind = "rows",
        fields = { 1, 12, 16, 1, 10, 10 },
        maxRows = MAX_MARKED_ROWS + 1, -- up to 12 marked non-group units + 1 spare row
        onRebuild = refreshMarkedUnits,
    })

    refreshRoster("mount", false)

    app:State("group", function()
        return cachedState
    end)

    app:HandleQuery("group.members", function()
        refreshRoster("query", false)
        return cachedNamed
    end)

    if C_Timer and C_Timer.NewTicker then
        keepaliveTicker = C_Timer.NewTicker(KEEPALIVE_SEC, function()
            if cachedNamed.in_group then
                pushRosterStream()
            end
        end)
        markedTicker = C_Timer.NewTicker(MARKED_POLL_SEC, function()
            if markedActiveRows > 0 then
                refreshMarkedUnits()
            end
        end)
    end

    local evFrame = CreateFrame("Frame")
    local events = {
        "GROUP_ROSTER_UPDATE",
        "RAID_TARGET_UPDATE",
        "NAME_PLATE_UNIT_ADDED",
        "NAME_PLATE_UNIT_REMOVED",
        "INSTANCE_ENCOUNTER_ENGAGE_UNIT",
        "PLAYER_TARGET_CHANGED",
        "PLAYER_FOCUS_CHANGED",
        "PARTY_LEADER_CHANGED",
        "PLAYER_ROLES_ASSIGNED",
        "UNIT_CONNECTION",
        "PLAYER_ENTERING_WORLD",
        "READY_CHECK",
        "READY_CHECK_CONFIRM",
        "READY_CHECK_FINISHED",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end

    evFrame:SetScript("OnEvent", function(_, event, a1, a2)
        local ts = wowMs(Util)
        if event == "READY_CHECK" then
            app:Emit("ready_check", {
                phase = "start",
                initiator = tostring(Util.SafeVal(a1, "")),
                duration_sec = tonumber(Util.SafeVal(a2, 0)) or 0,
                wow_ms = ts,
            })
        elseif event == "READY_CHECK_CONFIRM" then
            local unit = tostring(Util.SafeVal(a1, ""))
            app:Emit("ready_check", {
                phase = "confirm",
                unit = unit,
                name = unit ~= "" and safeUnitDisplayName(Util, unit) or "",
                ready = not not Util.SafeVal(a2, false),
                wow_ms = ts,
            })
        elseif event == "READY_CHECK_FINISHED" then
            app:Emit("ready_check", {
                phase = "finished",
                wow_ms = ts,
            })
        elseif event == "PLAYER_TARGET_CHANGED" or event == "PLAYER_FOCUS_CHANGED" then
            refreshRaidTargets()
            refreshMarkedUnits()
        elseif event == "NAME_PLATE_UNIT_ADDED" or event == "NAME_PLATE_UNIT_REMOVED" or event == "INSTANCE_ENCOUNTER_ENGAGE_UNIT" then
            refreshMarkedUnits()
        elseif event == "RAID_TARGET_UPDATE" then
            refreshRaidTargets()
            refreshMarkedUnits()
            -- In instances GetRaidTargetIndex returns Secret Values; only refresh roster
            -- stream/events when plain-text targets actually differ outside Secret scope.
            local _, _, _, _, _, _, plainTargets = collectMembers()
            if targetsDiffer(lastTargets, plainTargets) then
                debouncedRosterRefresh("raid_target")
            end
        elseif event == "UNIT_CONNECTION" then
            local u = tostring(Util.SafeVal(a1, ""))
            if u:match("^raid%d+$") or u:match("^party%d+$") or u == "player" then
                debouncedRosterRefresh("unit_connection")
            end
        else
            debouncedRosterRefresh(string.lower(event))
        end
    end)

    return function()
        if keepaliveTicker and keepaliveTicker.Cancel then
            pcall(keepaliveTicker.Cancel, keepaliveTicker)
        end
        keepaliveTicker = nil
        if markedTicker and markedTicker.Cancel then
            pcall(markedTicker.Cancel, markedTicker)
        end
        markedTicker = nil
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        if rtMod and rtMod.Unregister then
            pcall(rtMod.Unregister, rtMod)
        end
        rtMod = nil
        if rtmMod and rtmMod.Unregister then
            pcall(rtmMod.Unregister, rtmMod)
        end
        rtmMod = nil
    end
end

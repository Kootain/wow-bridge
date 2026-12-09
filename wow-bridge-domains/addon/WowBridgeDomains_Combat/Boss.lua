-- WowBridgeDomains_Combat: Capability `combat.boss`
-- Real-time WoW 12.x Secret-piercing perception for `boss1`..`boss5`:
--   * `State("boss_meta")` on FAST channel: compact positional array (< 80B) with
--     exists/dead/cast_kind/not_interruptible masks, power types, alt power, and wow_ms.
--   * `GlyphModule("dom_boss")` (5 active rows + 1 spare): `[tag, name, target_name, hp, hp_max, power, power_max]`.
--   * `GlyphModule("dom_bcast")` (5 active rows + 1 spare): `[tag, spell_name, remaining_text]`
--     supporting both plain cast timers and 12.x Secret `UnitCastingDuration`/`UnitChannelDuration`.
--   * 5 independent `AuraContainer` modules (`dom_ba1`..`dom_ba5` -> groups `dom_b1b`/`dom_b1d`..`dom_b5b`/`dom_b5d`)
--     using two-frame `none` -> `bossN` rebinding to avoid stale buttons on engage/death.
--   * Outside boss fights, all rows & aura containers are hidden (`0` rendered pixels).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Boss = {}
NS.Boss = Boss

local MAX_BOSSES = 5
local BOSS_UNITS = { "boss1", "boss2", "boss3", "boss4", "boss5" }
local BOSS_TAGS  = { "b1", "b2", "b3", "b4", "b5" }
local ALT_POWER_TYPE = (Enum and Enum.PowerType and Enum.PowerType.Alternate) or 10
local POLL_SEC = 0.15

local sharedFormatter = nil

local function getFormatter()
    if sharedFormatter then
        return sharedFormatter
    end
    if not (C_StringUtil and C_StringUtil.CreateSecondsFormatter) then
        return nil
    end
    local ok, f = pcall(C_StringUtil.CreateSecondsFormatter)
    if not ok or not f then
        return nil
    end
    local E = Enum or {}
    if f.SetDefaultAbbreviation and E.SecondsFormatterAbbreviation then
        pcall(f.SetDefaultAbbreviation, f, E.SecondsFormatterAbbreviation.OneLetter)
    end
    if f.SetStripIntervalWhitespace and E.SecondsFormatterIntervalWhitespace then
        pcall(f.SetStripIntervalWhitespace, f, E.SecondsFormatterIntervalWhitespace.Strip)
    end
    if f.SetMillisecondsThreshold then
        pcall(f.SetMillisecondsThreshold, f, 10)
    end
    sharedFormatter = f
    return f
end

local function createDurationBinding(fs, formatter)
    if not (fs and C_DurationUtil and C_DurationUtil.CreateDurationTextBinding) then
        return nil
    end
    local ok, b = pcall(C_DurationUtil.CreateDurationTextBinding)
    if not ok or not b then
        return nil
    end
    pcall(b.SetFontString, b, fs)
    if b.SetExpiredText then pcall(b.SetExpiredText, b, "") end
    if b.SetZeroDurationText then pcall(b.SetZeroDurationText, b, "") end
    if formatter and b.SetFormatter then pcall(b.SetFormatter, b, formatter) end
    pcall(b.SetEnabled, b, false)
    return b
end

local function formatRemainingSec(rem)
    if not rem or rem <= 0.05 then
        return ""
    end
    if rem < 10.0 then
        return string.format("%.1fs", rem)
    elseif rem < 60.0 then
        return string.format("%ds", math.ceil(rem))
    else
        return string.format("%.1fm", rem / 60.0)
    end
end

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

local function unitDisplayNameRaw(Util, unit)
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

local function readBossCast(Util, unit, nowMsVal)
    if UnitCastingInfo then
        local ok, name, _, _, _, endMs, _, _, notInt = pcall(UnitCastingInfo, unit)
        if ok and name ~= nil then
            local remText = ""
            local durObj = nil
            local safeEnd = Util.SafeVal(endMs, nil)
            if type(safeEnd) == "number" and safeEnd > nowMsVal then
                remText = formatRemainingSec((safeEnd - nowMsVal) / 1000.0)
            elseif UnitCastingDuration then
                local okD, d = pcall(UnitCastingDuration, unit)
                if okD and d then
                    durObj = d
                end
            end
            local niKnown = (notInt ~= nil and not Util.IsSecret(notInt))
            local niVal = niKnown and (not not notInt) or false
            return 1, name, remText, durObj, niKnown, niVal
        end
    end
    if UnitChannelInfo then
        local ok, name, _, _, _, endMs, _, notInt = pcall(UnitChannelInfo, unit)
        if ok and name ~= nil then
            local remText = ""
            local durObj = nil
            local safeEnd = Util.SafeVal(endMs, nil)
            if type(safeEnd) == "number" and safeEnd > nowMsVal then
                remText = formatRemainingSec((safeEnd - nowMsVal) / 1000.0)
            elseif UnitChannelDuration then
                local okD, d = pcall(UnitChannelDuration, unit)
                if okD and d then
                    durObj = d
                end
            end
            local niKnown = (notInt ~= nil and not Util.IsSecret(notInt))
            local niVal = niKnown and (not not notInt) or false
            return 2, name, remText, durObj, niKnown, niVal
        end
    end
    return 0, "", "", nil, false, false
end

function Boss.Mount(app)
    local Util = getUtil()
    local formatter = getFormatter()

    local bossMod = nil
    local castMod = nil
    local castBindings = {}
    local auraMods = {}
    local auraAliveState = {}
    local auraRebindGen = {}
    for i = 1, MAX_BOSSES do
        auraAliveState[i] = false
        auraRebindGen[i] = 0
    end

    local cachedMeta = {
        0, 0, 0, 0, 0,
        { 0, 0, 0, 0, 0 },
        { -1, -1, -1, -1, -1 },
        { -1, -1, -1, -1, -1 },
        0,
    }

    local function disableCastBindings()
        for _, b in pairs(castBindings) do
            pcall(b.SetEnabled, b, false)
        end
        castBindings = {}
    end

    local function rebuildCastBindings(mod)
        disableCastBindings()
        if not mod then return end
        for r = 1, MAX_BOSSES do
            local fs = mod:GetField(r, 3)
            if fs then
                castBindings[r] = createDurationBinding(fs, formatter)
            end
        end
    end

    local function setCastRowDuration(mod, rowIdx, durObj, plainText)
        local b = castBindings[rowIdx]
        if durObj and b then
            pcall(b.SetDuration, b, durObj)
            pcall(b.SetEnabled, b, true)
        else
            if b then
                pcall(b.SetEnabled, b, false)
            end
            mod:SetFieldText(rowIdx, 3, plainText or "")
        end
    end

    local function isBossAlive(unit)
        if not Util.SafeBool(UnitExists, unit) then
            return false
        end
        if UnitIsDeadOrGhost then
            local ok, d = pcall(UnitIsDeadOrGhost, unit)
            if ok and d ~= nil and not Util.IsSecret(d) and d then
                return false
            end
        end
        return true
    end

    local function detachAura(i)
        local mod = auraMods[i]
        if not mod then return end
        if mod.SetVisible then
            mod:SetVisible(false)
        end
        if mod.SetUnit then
            local ok = mod:SetUnit("none")
            if not ok then
                mod:SetUnit(nil)
            end
        end
    end

    local function syncAuraContainer(i, forceRebind)
        local mod = auraMods[i]
        if not mod then return end
        local unit = BOSS_UNITS[i]
        local alive = isBossAlive(unit)
        if not forceRebind and alive == auraAliveState[i] then
            return
        end
        auraAliveState[i] = alive
        auraRebindGen[i] = auraRebindGen[i] + 1
        local myGen = auraRebindGen[i]

        detachAura(i)
        if not alive then
            return
        end

        local function attach()
            if not auraMods[i] or myGen ~= auraRebindGen[i] then
                return
            end
            if not isBossAlive(unit) then
                auraAliveState[i] = false
                detachAura(i)
                return
            end
            if auraMods[i].SetUnit then
                auraMods[i]:SetUnit(unit)
            end
            if auraMods[i].SetVisible then
                auraMods[i]:SetVisible(true)
            end
        end

        if C_Timer and C_Timer.After then
            C_Timer.After(0, attach)
        else
            attach()
        end
    end

    local function refreshAll(forceAuraRebind)
        local nowMsVal = wowMs(Util)
        local existsMask = 0
        local deadMask = 0
        local castKindMask = 0
        local niKnownMask = 0
        local niValMask = 0
        local powerTypes = { 0, 0, 0, 0, 0 }
        local altPowers = { -1, -1, -1, -1, -1 }
        local altPowerMaxes = { -1, -1, -1, -1, -1 }

        local bossRowIdx = 0
        local castRowIdx = 0

        for i = 1, MAX_BOSSES do
            local unit = BOSS_UNITS[i]
            local tag = BOSS_TAGS[i]
            local bitFlag = 2 ^ (i - 1)
            local exists = Util.SafeBool(UnitExists, unit)
            if exists then
                existsMask = existsMask + bitFlag
                local dead = false
                if UnitIsDeadOrGhost then
                    local okD, d = pcall(UnitIsDeadOrGhost, unit)
                    if okD and d ~= nil and not Util.IsSecret(d) and d then
                        dead = true
                        deadMask = deadMask + bitFlag
                    end
                end

                if UnitPowerType then
                    local okPt, pt = pcall(UnitPowerType, unit)
                    if okPt and type(pt) == "number" and not Util.IsSecret(pt) then
                        powerTypes[i] = pt
                    end
                end

                local apMax = Util.SafeNumOrNil(UnitPowerMax, unit, ALT_POWER_TYPE)
                if apMax ~= nil and apMax > 0 then
                    altPowerMaxes[i] = apMax
                    local ap = Util.SafeNumOrNil(UnitPower, unit, ALT_POWER_TYPE)
                    if ap ~= nil then
                        altPowers[i] = ap
                    end
                end

                if bossMod then
                    bossRowIdx = bossRowIdx + 1
                    bossMod:SetFieldText(bossRowIdx, 1, tag)
                    bossMod:SetFieldText(bossRowIdx, 2, unitDisplayNameRaw(Util, unit))
                    local targetUnit = unit .. "target"
                    local targetNameRaw = Util.SafeBool(UnitExists, targetUnit) and unitDisplayNameRaw(Util, targetUnit) or ""
                    bossMod:SetFieldText(bossRowIdx, 3, targetNameRaw)
                    local okHp, hp = pcall(UnitHealth, unit)
                    local okHpM, hpM = pcall(UnitHealthMax, unit)
                    local okPw, pw = pcall(UnitPower, unit)
                    local okPwM, pwM = pcall(UnitPowerMax, unit)
                    local okIcon, icon = false, nil
                    if GetRaidTargetIndex then
                        okIcon, icon = pcall(GetRaidTargetIndex, unit)
                    end
                    bossMod:SetFieldText(bossRowIdx, 4, (okHp and hp ~= nil) and hp or "")
                    bossMod:SetFieldText(bossRowIdx, 5, (okHpM and hpM ~= nil) and hpM or "")
                    bossMod:SetFieldText(bossRowIdx, 6, (okPw and pw ~= nil) and pw or "")
                    bossMod:SetFieldText(bossRowIdx, 7, (okPwM and pwM ~= nil) and pwM or "")
                    bossMod:SetFieldText(bossRowIdx, 8, (okIcon and icon ~= nil) and icon or "")
                end

                if not dead then
                    local cKind, cName, cRem, cDur, niKnown, niVal = readBossCast(Util, unit, nowMsVal)
                    if cKind > 0 then
                        castKindMask = castKindMask + cKind * (4 ^ (i - 1))
                        if niKnown then
                            niKnownMask = niKnownMask + bitFlag
                            if niVal then
                                niValMask = niValMask + bitFlag
                            end
                        end
                        if castMod then
                            castRowIdx = castRowIdx + 1
                            castMod:SetFieldText(castRowIdx, 1, tag)
                            castMod:SetFieldText(castRowIdx, 2, cName)
                            setCastRowDuration(castMod, castRowIdx, cDur, cRem)
                        end
                    end
                end
            end
            syncAuraContainer(i, forceAuraRebind)
        end

        if bossMod then
            for r = bossRowIdx + 1, MAX_BOSSES do
                for col = 1, 8 do
                    bossMod:SetFieldText(r, col, "")
                end
            end
            bossMod:SetRowCount(bossRowIdx)
        end

        if castMod then
            for r = castRowIdx + 1, MAX_BOSSES do
                castMod:SetFieldText(r, 1, "")
                castMod:SetFieldText(r, 2, "")
                setCastRowDuration(castMod, r, nil, "")
            end
            castMod:SetRowCount(castRowIdx)
        end

        -- Positional array (9 elements) on FAST channel:
        -- [exists_mask, dead_mask, cast_kind_mask, ni_known_mask, ni_val_mask,
        --  power_types[5], alt_powers[5], alt_power_maxes[5], wow_ms]
        cachedMeta = {
            existsMask,
            deadMask,
            castKindMask,
            niKnownMask,
            niValMask,
            powerTypes,
            altPowers,
            altPowerMaxes,
            nowMsVal,
        }
    end

    bossMod = app:GlyphModule("dom_boss", {
        kind = "rows",
        fields = { 2, 14, 14, 10, 10, 8, 8, 1 },
        maxRows = MAX_BOSSES + 1,
        onRebuild = function()
            refreshAll(false)
        end,
    })

    castMod = app:GlyphModule("dom_bcast", {
        kind = "rows",
        fields = { 2, 16, 6 },
        maxRows = MAX_BOSSES + 1,
        onRebuild = function(mod)
            rebuildCastBindings(mod)
            refreshAll(false)
        end,
    })
    rebuildCastBindings(castMod)

    for i = 1, MAX_BOSSES do
        local mod = app:GlyphModule("dom_ba" .. tostring(i), {
            kind = "aura",
            unit = "none",
            fields = { 12, 2, 5 },
            groups = {
                { modId = "dom_b" .. tostring(i) .. "b", filter = "HELPFUL", maxRows = 6 },
                { modId = "dom_b" .. tostring(i) .. "d", filter = "HARMFUL", maxRows = 8 },
            },
        })
        auraMods[i] = mod
        detachAura(i)
    end

    refreshAll(true)

    app:State("boss_meta", function()
        return cachedMeta
    end)

    local evFrame = CreateFrame("Frame")
    local events = {
        "INSTANCE_ENCOUNTER_ENGAGE_UNIT",
        "ENCOUNTER_START",
        "ENCOUNTER_END",
        "RAID_TARGET_UPDATE",
        "UNIT_HEALTH",
        "UNIT_MAXHEALTH",
        "UNIT_POWER_UPDATE",
        "UNIT_MAXPOWER",
        "UNIT_DISPLAYPOWER",
        "UNIT_TARGET",
        "UNIT_FLAGS",
        "UNIT_SPELLCAST_START",
        "UNIT_SPELLCAST_STOP",
        "UNIT_SPELLCAST_FAILED",
        "UNIT_SPELLCAST_INTERRUPTED",
        "UNIT_SPELLCAST_DELAYED",
        "UNIT_SPELLCAST_SUCCEEDED",
        "UNIT_SPELLCAST_CHANNEL_START",
        "UNIT_SPELLCAST_CHANNEL_STOP",
        "UNIT_SPELLCAST_CHANNEL_UPDATE",
        "UNIT_SPELLCAST_INTERRUPTIBLE",
        "UNIT_SPELLCAST_NOT_INTERRUPTIBLE",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end

    local function isBossUnit(u)
        return u == "boss1" or u == "boss2" or u == "boss3" or u == "boss4" or u == "boss5"
    end

    evFrame:SetScript("OnEvent", function(_, event, unit)
        if event == "INSTANCE_ENCOUNTER_ENGAGE_UNIT" or event == "ENCOUNTER_START" or event == "ENCOUNTER_END" then
            refreshAll(true)
            return
        end
        if event == "RAID_TARGET_UPDATE" then
            if cachedMeta[1] > 0 then
                refreshAll(false)
            end
            return
        end
        if unit and not isBossUnit(unit) then
            return
        end
        refreshAll(false)
    end)

    local ticker = nil
    if C_Timer and C_Timer.NewTicker then
        ticker = C_Timer.NewTicker(POLL_SEC, function()
            if cachedMeta[1] > 0 then
                refreshAll(false)
            end
        end)
    end

    return function()
        if ticker and ticker.Cancel then
            pcall(ticker.Cancel, ticker)
        end
        ticker = nil
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        disableCastBindings()
        for i = 1, MAX_BOSSES do
            auraRebindGen[i] = auraRebindGen[i] + 1
            if auraMods[i] and auraMods[i].Unregister then
                pcall(auraMods[i].Unregister, auraMods[i])
            end
            auraMods[i] = nil
        end
        if bossMod and bossMod.Unregister then
            pcall(bossMod.Unregister, bossMod)
        end
        if castMod and castMod.Unregister then
            pcall(castMod.Unregister, castMod)
        end
        bossMod = nil
        castMod = nil
    end
end

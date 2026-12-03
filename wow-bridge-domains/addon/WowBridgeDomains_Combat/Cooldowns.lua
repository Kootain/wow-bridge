-- WowBridgeDomains_Combat: Capability `combat.cooldowns`
-- Adapted from finsher/WowkitBeacon battle-tested WoW 12.x cooldown logic:
--   * Row 1 is always `gcd` (falls back from 61304 to active GCD / wand-lock spell on _forever_).
--   * Rows 2..N list ONLY spells actively on their own cooldown (ready spells are NOT listed).
--   * Filters out GCD-only spells (`isOnGCD == 1` in SPELL_UPDATE_COOLDOWN).
--   * Filters out Wand Shoot / shared-lock bursts (`#fresh >= LOCK_MIN` or nil `ownDuration`),
--     borrowing the lock duration for the `gcd` row instead of spamming the cooldown list.
--   * Uses `C_DurationUtil.CreateDurationTextBinding()` + `C_StringUtil.CreateSecondsFormatter()`
--     for native 12.x Secret cooldown duration rendering.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Cooldowns = {}
NS.Cooldowns = Cooldowns

local GCD_SPELL = 61304
local MAX_CD_SPELLS = 12
local LOCK_MIN = 5
local TICK_INTERVAL_SEC = 0.5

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

local function plainNumber(Util, v)
    if v == nil or Util.IsSecret(v) or type(v) ~= "number" then
        return nil
    end
    return v
end

local function cooldownInfo(Util, id)
    if not (C_Spell and C_Spell.GetSpellCooldown) then
        return nil, nil
    end
    local ok, info = pcall(C_Spell.GetSpellCooldown, id)
    if not ok or type(info) ~= "table" then
        return nil, nil
    end
    local active = plainNumber(Util, info.isActive ~= nil and (info.isActive and 1 or 0) or nil)
    local onGcd = plainNumber(Util, info.isOnGCD ~= nil and (info.isOnGCD and 1 or 0) or nil)
    return active, onGcd
end

local function ownDuration(id)
    if not (C_Spell and C_Spell.GetSpellCooldownDuration) then
        return nil
    end
    local ok, d = pcall(C_Spell.GetSpellCooldownDuration, id, true)
    return ok and d or nil
end

local function readCharges(Util, spellId)
    if C_Spell and C_Spell.GetSpellCharges then
        local ok, info = pcall(C_Spell.GetSpellCharges, spellId)
        if ok and type(info) == "table" then
            local cur = Util.SafeVal(info.currentCharges, nil)
            if cur ~= nil then
                return tostring(cur)
            end
        end
    end
    return ""
end

local function createRowBinding(fs, formatter)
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

function Cooldowns.Mount(app)
    local Util = getUtil()
    local formatter = getFormatter()

    local glyphMod = nil
    local bindings = {}         -- rowIdx (1..MAX_CD_SPELLS+1) -> DurationTextBinding
    local candidates = {}       -- { { id, name, cd=false, lock=false }, ... }
    local pendingScan = false
    local gcdSpell = nil

    local function disableAllBindings()
        for _, b in pairs(bindings) do
            pcall(b.SetEnabled, b, false)
        end
        bindings = {}
    end

    local function rebuildBindings(mod)
        disableAllBindings()
        if not mod then return end
        for r = 1, MAX_CD_SPELLS + 1 do
            local fs = mod:GetField(r, 3)
            if fs then
                bindings[r] = createRowBinding(fs, formatter)
            end
        end
    end

    local function setRowDuration(mod, rowIdx, durObj)
        local b = bindings[rowIdx]
        if b then
            if durObj then
                pcall(b.SetDuration, b, durObj)
                pcall(b.SetEnabled, b, true)
            else
                pcall(b.SetEnabled, b, false)
                mod:SetFieldText(rowIdx, 3, "")
            end
        else
            mod:SetFieldText(rowIdx, 3, "")
        end
    end

    local function scanSpellbook()
        if Util.SafeBool(InCombatLockdown) then
            pendingScan = true
            return
        end
        pendingScan = false
        local book = C_SpellBook
        if not (book and book.GetSpellBookItemInfo) then
            return
        end
        local bank = (Enum and Enum.SpellBookSpellBank and Enum.SpellBookSpellBank.Player) or 0
        local old = {}
        for i = 1, #candidates do
            old[candidates[i].id] = candidates[i]
        end

        local list = {}
        for i = 1, 600 do
            local ok, info = pcall(book.GetSpellBookItemInfo, i, bank)
            if not ok or type(info) ~= "table" then
                break
            end
            local id = plainNumber(Util, info.spellID or info.actionID)
            local passive = info.isPassive
            if id and id ~= GCD_SPELL
                and not (passive and not Util.IsSecret(passive))
                and type(info.name) == "string" and not Util.IsSecret(info.name) then
                -- Deduplicate multi-rank spells sharing the same name (keep highest/last rank)
                local at = nil
                for k = 1, #list do
                    if list[k].name == info.name then
                        at = k
                        break
                    end
                end
                local entry = old[id] or { id = id, name = info.name, cd = false, lock = false }
                entry.name = info.name
                if at then
                    list[at] = entry
                else
                    list[#list + 1] = entry
                end
            end
        end
        table.sort(list, function(a, b) return a.id < b.id end)
        candidates = list
    end

    local function getGcdDuration()
        if not (C_Spell and C_Spell.GetSpellCooldownDuration) then
            return nil
        end
        local active = cooldownInfo(Util, GCD_SPELL)
        if active == 1 then
            local ok, d = pcall(C_Spell.GetSpellCooldownDuration, GCD_SPELL, false)
            if ok and d then
                return d
            end
        end
        if gcdSpell and cooldownInfo(Util, gcdSpell) == 1 then
            local ok, d = pcall(C_Spell.GetSpellCooldownDuration, gcdSpell, false)
            if ok and d then
                return d
            end
        end
        gcdSpell = nil
        return nil
    end

    local function renderCooldowns(mod)
        mod = mod or glyphMod
        if not mod then return end

        -- Row 1: fixed GCD row
        mod:SetFieldText(1, 1, "gcd")
        mod:SetFieldText(1, 2, "GCD")
        setRowDuration(mod, 1, getGcdDuration())
        mod:SetFieldText(1, 4, "")

        -- Rows 2..N: ONLY spells actively on their own cooldown (`c.cd == true`)
        local rowIdx = 1
        for i = 1, #candidates do
            local c = candidates[i]
            if c.cd and rowIdx < MAX_CD_SPELLS + 1 then
                rowIdx = rowIdx + 1
                mod:SetFieldText(rowIdx, 1, tostring(c.id))
                mod:SetFieldText(rowIdx, 2, c.name)
                setRowDuration(mod, rowIdx, ownDuration(c.id))
                mod:SetFieldText(rowIdx, 4, readCharges(Util, c.id))
            end
        end

        -- Clear & disable bindings on unused hidden rows
        for r = rowIdx + 1, MAX_CD_SPELLS + 1 do
            setRowDuration(mod, r, nil)
            mod:SetFieldText(r, 1, "")
            mod:SetFieldText(r, 2, "")
            mod:SetFieldText(r, 4, "")
        end
        mod:SetRowCount(rowIdx)
    end

    local function onCooldownEvent()
        -- Only trust `isOnGCD` inside SPELL_UPDATE_COOLDOWN (WoW 12.x behavior)
        local detectedGcd = nil
        local fresh = {}
        for i = 1, #candidates do
            local c = candidates[i]
            local active, onGcd = cooldownInfo(Util, c.id)
            if active == 1 and onGcd == 1 and not detectedGcd then
                detectedGcd = c.id
            end
            if active ~= nil then
                local isOwnCd = (active == 1 and onGcd ~= 1)
                if isOwnCd and not c.cd and not c.lock then
                    fresh[#fresh + 1] = c
                end
                if not isOwnCd then
                    c.cd = false
                    c.lock = false
                end
            end
        end

        -- Shared lock detection (e.g., Wand Shoot locking >= 5 unrelated spells at once)
        local lockAll = (#fresh >= LOCK_MIN)
        for i = 1, #fresh do
            local c = fresh[i]
            if lockAll or ownDuration(c.id) == nil then
                c.lock = true
                detectedGcd = detectedGcd or c.id
            else
                c.cd = true
            end
        end
        gcdSpell = detectedGcd or gcdSpell
        renderCooldowns(glyphMod)
    end

    local function tickCooldowns()
        -- Periodically clear spells whose cooldown finished (`isActive == 0`) & refresh GCD row
        for i = 1, #candidates do
            local c = candidates[i]
            if (c.cd or c.lock) and cooldownInfo(Util, c.id) == 0 then
                c.cd = false
                c.lock = false
            end
        end
        renderCooldowns(glyphMod)
    end

    scanSpellbook()

    local function onGlyphRebuild(mod)
        rebuildBindings(mod)
        renderCooldowns(mod)
    end

    -- 4 columns: [spell_id_or_gcd, spell_name, remaining_text, charges]
    glyphMod = app:GlyphModule("dom_cd", {
        kind = "rows",
        fields = { 8, 12, 6, 3 },
        maxRows = MAX_CD_SPELLS + 1,
        onRebuild = onGlyphRebuild,
    })
    onGlyphRebuild(glyphMod)
    -- Run initial cooldown pass in case some spells are already on cooldown at mount time
    onCooldownEvent()

    local evFrame = CreateFrame("Frame")
    local events = {
        "SPELL_UPDATE_COOLDOWN",
        "SPELL_UPDATE_CHARGES",
        "SPELLS_CHANGED",
        "PLAYER_REGEN_ENABLED",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event)
        if event == "SPELL_UPDATE_COOLDOWN" then
            onCooldownEvent()
        elseif event == "SPELL_UPDATE_CHARGES" then
            renderCooldowns(glyphMod)
        elseif event == "SPELLS_CHANGED" then
            scanSpellbook()
            renderCooldowns(glyphMod)
        elseif event == "PLAYER_REGEN_ENABLED" then
            if pendingScan then
                scanSpellbook()
            end
            renderCooldowns(glyphMod)
        end
    end)

    local ticker = nil
    if C_Timer and C_Timer.NewTicker then
        ticker = C_Timer.NewTicker(TICK_INTERVAL_SEC, tickCooldowns)
    end

    return function()
        if ticker and ticker.Cancel then
            pcall(ticker.Cancel, ticker)
        end
        ticker = nil
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        disableAllBindings()
        if glyphMod and glyphMod.Unregister then
            pcall(glyphMod.Unregister, glyphMod)
        end
        glyphMod = nil
        candidates = {}
        gcdSpell = nil
    end
end

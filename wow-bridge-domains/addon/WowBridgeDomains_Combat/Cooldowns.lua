-- WowBridgeDomains_Combat: Capability `combat.cooldowns`
-- Adapted from finsher/WowkitBeacon battle-tested WoW 12.x cooldown logic, enhanced for R1.3:
--   * Row 1 is always `gcd` (falls back from 61304 to active GCD / wand-lock spell on _forever_).
--   * Rows 2..N list ONLY spells & usable items actively on their own cooldown (`kind: spell | item`).
--     - Spells use numeric tag `"<spell_id>"`.
--     - Items (equipped active trinkets/weapons + actionbar consumables/items) use tag `"i:<item_id>"`.
--   * Filters out GCD-only spells (`isOnGCD == 1` in SPELL_UPDATE_COOLDOWN) and shared-lock bursts.
--   * 80ms active cooldown cleanup ticker (`<= 100ms` SLA) with 0.1s precision under 10s.
--   * Capacity: up to 20 simultaneous active cooldown rows + 1 GCD row + 1 spare row (`maxRows = 22`)
--     so `wb-glyph` never flags cap-hit as `INCOMPLETE`.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Cooldowns = {}
NS.Cooldowns = Cooldowns

local GCD_SPELL = 61304
local MAX_CD_ENTRIES = 20
local MAX_GLYPH_ROWS = MAX_CD_ENTRIES + 2 -- Row 1 (gcd) + 20 active entries + 1 spare row
local LOCK_MIN = 5
local TICK_INTERVAL_SEC = 0.08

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

local function formatRemainingSec(rem)
    if not rem or rem <= 0.05 then
        return ""
    end
    if rem < 10.0 then
        return string.format("%.1fs", rem)
    elseif rem < 60.0 then
        return string.format("%ds", math.ceil(rem))
    elseif rem < 3600.0 then
        return string.format("%.1fm", rem / 60.0)
    else
        return string.format("%.1fh", rem / 3600.0)
    end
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

local function getItemSpellId(Util, itemId)
    local fn = (C_Item and C_Item.GetItemSpell) or GetItemSpell
    if not fn then
        return nil, nil
    end
    local ok, spName, spId = pcall(fn, itemId)
    if not ok then
        return nil, nil
    end
    local safeName = Util.SafeVal(spName, nil)
    local safeId = plainNumber(Util, spId)
    return safeName, safeId
end

local function getItemDisplayName(Util, itemId)
    if C_Item and C_Item.GetItemNameByID then
        local n = Util.SafeStr(C_Item.GetItemNameByID, itemId)
        if n ~= "" then
            return n
        end
    end
    if GetItemInfo then
        local ok, n = pcall(GetItemInfo, itemId)
        if ok and type(n) == "string" and not Util.IsSecret(n) and n ~= "" then
            return n
        end
    end
    return "Item" .. tostring(itemId)
end

local function readItemCooldown(Util, item)
    local startTime, duration, enable = nil, nil, nil
    if item.slotId and GetInventoryItemCooldown then
        local ok, s, d, e = pcall(GetInventoryItemCooldown, "player", item.slotId)
        if ok then
            startTime, duration, enable = s, d, e
        end
    end
    if startTime == nil then
        local cdFn = (C_Container and C_Container.GetItemCooldown) or (C_Item and C_Item.GetItemCooldown) or GetItemCooldown
        if cdFn then
            local ok, s, d, e = pcall(cdFn, item.id)
            if ok then
                startTime, duration, enable = s, d, e
            end
        end
    end

    local sNum = plainNumber(Util, startTime)
    local dNum = plainNumber(Util, duration)
    local eNum = plainNumber(Util, enable)
    if sNum ~= nil and dNum ~= nil then
        if (eNum == nil or eNum ~= 0) and sNum > 0 and dNum > 1.55 then
            local now = (GetTime and GetTime()) or 0
            local rem = (sNum + dNum) - now
            if rem > 0.05 then
                return true, formatRemainingSec(rem), nil
            end
        end
        return false, "", nil
    end

    -- Fallback for 12.x Secret item cooldowns: bind the item's underlying useSpellId DurationObject
    if item.useSpellId then
        local active, onGcd = cooldownInfo(Util, item.useSpellId)
        if active == 1 and onGcd ~= 1 then
            local durObj = ownDuration(item.useSpellId)
            if durObj then
                return true, "", durObj
            end
        end
    end
    return false, "", nil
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
    local bindings = {}         -- rowIdx (1..MAX_CD_ENTRIES+1) -> DurationTextBinding
    local candidates = {}       -- { { id, name, cd=false, lock=false }, ... }
    local itemCandidates = {}   -- { { id, name, slotId?, useSpellId?, cd=false, remText="", durObj=nil }, ... }
    local pendingScan = false
    local pendingItemScan = false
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
        for r = 1, MAX_CD_ENTRIES + 1 do
            local fs = mod:GetField(r, 3)
            if fs then
                bindings[r] = createRowBinding(fs, formatter)
            end
        end
    end

    local function setRowDuration(mod, rowIdx, durObj, plainText)
        local b = bindings[rowIdx]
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

    local function scanTrackableItems()
        if Util.SafeBool(InCombatLockdown) then
            pendingItemScan = true
            return
        end
        pendingItemScan = false

        local byId = {}
        local function upsert(itemId, slotId)
            if not itemId or itemId <= 0 then
                return
            end
            local existing = byId[itemId]
            if existing then
                if slotId and not existing.slotId then
                    existing.slotId = slotId
                end
                return
            end
            local spName, spId = getItemSpellId(Util, itemId)
            -- Equipped non-trinket slots only tracked if they have an active use effect
            if slotId and slotId ~= 13 and slotId ~= 14 and not spName and not spId then
                return
            end
            byId[itemId] = {
                id = itemId,
                name = getItemDisplayName(Util, itemId),
                slotId = slotId,
                useSpellId = spId,
                cd = false,
                remText = "",
                durObj = nil,
            }
        end

        -- 1. Equipped slots 1..19 (trinkets 13/14, on-use weapons/armor like Headmaster's Charge)
        if GetInventoryItemID then
            for slot = 1, 19 do
                local itemId = plainNumber(Util, select(2, pcall(GetInventoryItemID, "player", slot)))
                if itemId and itemId > 0 then
                    upsert(itemId, slot)
                end
            end
        end

        -- 2. Action bar items & macros referencing items (consumables, mana gems, potions, engineering)
        if GetActionInfo then
            for slot = 1, 180 do
                local ok, kind, id = pcall(GetActionInfo, slot)
                if ok then
                    if kind == "item" then
                        local itemId = plainNumber(Util, id)
                        if itemId and itemId > 0 then
                            upsert(itemId, nil)
                        end
                    elseif kind == "macro" and GetMacroItem then
                        local macroIdx = plainNumber(Util, id)
                        if macroIdx then
                            local okM, _, itemLink = pcall(GetMacroItem, macroIdx)
                            if okM and type(itemLink) == "string" and not Util.IsSecret(itemLink) then
                                local parsed = tonumber(itemLink:match("item:(%d+)"))
                                if parsed and parsed > 0 then
                                    upsert(parsed, nil)
                                end
                            end
                        end
                    end
                end
            end
        end

        local list = {}
        for _, entry in pairs(byId) do
            list[#list + 1] = entry
        end
        table.sort(list, function(a, b) return a.id < b.id end)
        itemCandidates = list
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

    local function refreshItemCooldownStates()
        for i = 1, #itemCandidates do
            local item = itemCandidates[i]
            local onCd, remText, durObj = readItemCooldown(Util, item)
            item.cd = onCd
            item.remText = remText
            item.durObj = durObj
        end
    end

    local function renderCooldowns(mod)
        mod = mod or glyphMod
        if not mod then return end

        -- Row 1: fixed GCD row
        mod:SetFieldText(1, 1, "gcd")
        mod:SetFieldText(1, 2, "GCD")
        setRowDuration(mod, 1, getGcdDuration(), "")
        mod:SetFieldText(1, 4, "")

        local rowIdx = 1
        local maxContentRow = MAX_CD_ENTRIES + 1

        -- Rows 2..N: spells actively on their own cooldown (`c.cd == true`)
        for i = 1, #candidates do
            local c = candidates[i]
            if c.cd and rowIdx < maxContentRow then
                rowIdx = rowIdx + 1
                mod:SetFieldText(rowIdx, 1, tostring(c.id))
                mod:SetFieldText(rowIdx, 2, c.name)
                setRowDuration(mod, rowIdx, ownDuration(c.id), "")
                mod:SetFieldText(rowIdx, 4, readCharges(Util, c.id))
            end
        end

        -- Followed by active item / trinket / consumable cooldowns (`i:<item_id>`)
        for i = 1, #itemCandidates do
            local item = itemCandidates[i]
            if item.cd and rowIdx < maxContentRow then
                rowIdx = rowIdx + 1
                mod:SetFieldText(rowIdx, 1, "i:" .. tostring(item.id))
                mod:SetFieldText(rowIdx, 2, item.name)
                setRowDuration(mod, rowIdx, item.durObj, item.remText)
                mod:SetFieldText(rowIdx, 4, "")
            end
        end

        -- Clear & disable bindings on unused hidden rows
        for r = rowIdx + 1, MAX_CD_ENTRIES + 1 do
            setRowDuration(mod, r, nil, "")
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
        refreshItemCooldownStates()
        renderCooldowns(glyphMod)
    end

    local function tickCooldowns()
        -- High-frequency (80ms) cleanup of finished spell/item cooldowns & GCD refresh
        for i = 1, #candidates do
            local c = candidates[i]
            if (c.cd or c.lock) and cooldownInfo(Util, c.id) == 0 then
                c.cd = false
                c.lock = false
            end
        end
        refreshItemCooldownStates()
        renderCooldowns(glyphMod)
    end

    scanSpellbook()
    scanTrackableItems()

    local function onGlyphRebuild(mod)
        rebuildBindings(mod)
        renderCooldowns(mod)
    end

    -- 4 columns: [spell_id_or_i:item_id_or_gcd, name, remaining_text, charges]
    glyphMod = app:GlyphModule("dom_cd", {
        kind = "rows",
        fields = { 10, 12, 6, 3 },
        maxRows = MAX_GLYPH_ROWS,
        onRebuild = onGlyphRebuild,
    })
    onGlyphRebuild(glyphMod)
    onCooldownEvent()

    local evFrame = CreateFrame("Frame")
    local events = {
        "SPELL_UPDATE_COOLDOWN",
        "SPELL_UPDATE_CHARGES",
        "BAG_UPDATE_COOLDOWN",
        "ACTIONBAR_UPDATE_COOLDOWN",
        "SPELLS_CHANGED",
        "PLAYER_EQUIPMENT_CHANGED",
        "ACTIONBAR_SLOT_CHANGED",
        "BAG_UPDATE_DELAYED",
        "PLAYER_REGEN_ENABLED",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event)
        if event == "SPELL_UPDATE_COOLDOWN" then
            onCooldownEvent()
        elseif event == "BAG_UPDATE_COOLDOWN" or event == "ACTIONBAR_UPDATE_COOLDOWN" then
            refreshItemCooldownStates()
            renderCooldowns(glyphMod)
        elseif event == "SPELL_UPDATE_CHARGES" then
            renderCooldowns(glyphMod)
        elseif event == "SPELLS_CHANGED" then
            scanSpellbook()
            renderCooldowns(glyphMod)
        elseif event == "PLAYER_EQUIPMENT_CHANGED" or event == "ACTIONBAR_SLOT_CHANGED" or event == "BAG_UPDATE_DELAYED" then
            scanTrackableItems()
            refreshItemCooldownStates()
            renderCooldowns(glyphMod)
        elseif event == "PLAYER_REGEN_ENABLED" then
            if pendingScan then
                scanSpellbook()
            end
            if pendingItemScan then
                scanTrackableItems()
            end
            refreshItemCooldownStates()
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
        itemCandidates = {}
        gcdSpell = nil
    end
end

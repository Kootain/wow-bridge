-- WowBridgeDomains_Character: Capability `character.spellbook`
-- Out-of-combat spellbook dictionary (`spell_id <-> localized name`, cast time, range, power cost)
-- plus arbitrary batch `spell.resolve_names` for triggered buffs/debuffs not in the spellbook.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Spellbook = {}
NS.Spellbook = Spellbook

local function parseRankNumber(subtext)
    if type(subtext) ~= "string" or subtext == "" then
        return 0
    end
    local num = subtext:match("(%d+)")
    return num and tonumber(num) or 0
end

local function readSpellDetails(Util, spellId)
    local name = ""
    local castTimeMs = 0
    local minRange = 0
    local maxRange = 0

    if C_Spell and C_Spell.GetSpellInfo then
        local ok, info = pcall(C_Spell.GetSpellInfo, spellId)
        if ok and type(info) == "table" then
            name = tostring(Util.SafeVal(info.name, ""))
            castTimeMs = tonumber(Util.SafeVal(info.castTime, 0)) or 0
            minRange = tonumber(Util.SafeVal(info.minRange, 0)) or 0
            maxRange = tonumber(Util.SafeVal(info.maxRange, 0)) or 0
        end
    elseif GetSpellInfo then
        local ok, n, _, _, ct, minR, maxR = pcall(GetSpellInfo, spellId)
        if ok then
            name = tostring(Util.SafeVal(n, ""))
            castTimeMs = tonumber(Util.SafeVal(ct, 0)) or 0
            minRange = tonumber(Util.SafeVal(minR, 0)) or 0
            maxRange = tonumber(Util.SafeVal(maxR, 0)) or 0
        end
    end

    if name == "" and C_Spell and C_Spell.GetSpellName then
        name = Util.SafeStr(C_Spell.GetSpellName, spellId)
    end

    local subtext = ""
    if C_Spell and C_Spell.GetSpellSubtext then
        subtext = Util.SafeStr(C_Spell.GetSpellSubtext, spellId)
    elseif GetSpellSubtext then
        subtext = Util.SafeStr(GetSpellSubtext, spellId)
    end

    local powerCost = nil
    local costFn = (C_Spell and C_Spell.GetSpellPowerCost) or GetSpellPowerCost
    if costFn then
        local okC, costs = pcall(costFn, spellId)
        if okC and type(costs) == "table" and #costs > 0 then
            for i = 1, #costs do
                local c = costs[i]
                if type(c) == "table" then
                    local val = tonumber(Util.SafeVal(c.cost, nil))
                    if val == nil then
                        val = tonumber(Util.SafeVal(c.minCost, nil))
                    end
                    if val ~= nil then
                        powerCost = val
                        break
                    end
                end
            end
        end
    end

    return name, subtext, castTimeMs, minRange, maxRange, powerCost
end

local function scanSpellbook(Util, highestRankOnly)
    local rawList = {}
    local seenId = {}

    if C_SpellBook and C_SpellBook.GetSpellBookItemInfo then
        local bank = (Enum and Enum.SpellBookSpellBank and Enum.SpellBookSpellBank.Player) or 0
        for i = 1, 800 do
            local ok, info = pcall(C_SpellBook.GetSpellBookItemInfo, i, bank)
            if not ok or type(info) ~= "table" then
                break
            end
            local sid = tonumber(Util.SafeVal(info.spellID or info.actionID, 0)) or 0
            if sid > 0 and not seenId[sid] then
                seenId[sid] = true
                local isPassive = not not Util.SafeVal(info.isPassive, false)
                local name, subtext, castTimeMs, minRange, maxRange, powerCost = readSpellDetails(Util, sid)
                if name == "" then
                    name = tostring(Util.SafeVal(info.name, ""))
                end
                if subtext == "" and info.subName then
                    subtext = tostring(Util.SafeVal(info.subName, ""))
                end
                if name ~= "" then
                    local entry = {
                        spell_id = sid,
                        name = name,
                        subtext = subtext,
                        rank = parseRankNumber(subtext),
                        is_passive = isPassive,
                        is_highest_rank = false,
                        cast_time_ms = castTimeMs,
                        min_range = minRange,
                        max_range = maxRange,
                    }
                    if powerCost ~= nil then
                        entry.power_cost = powerCost
                    end
                    rawList[#rawList + 1] = entry
                end
            end
        end
    elseif GetNumSpellTabs and GetSpellTabInfo and GetSpellBookItemInfo then
        local numTabs = Util.SafeNum(GetNumSpellTabs)
        for tab = 1, numTabs do
            local okT, _, _, offset, numSlots = pcall(GetSpellTabInfo, tab)
            if okT then
                local startSlot = (tonumber(offset) or 0) + 1
                local endSlot = (tonumber(offset) or 0) + (tonumber(numSlots) or 0)
                for slot = startSlot, endSlot do
                    local okI, itemType, id = pcall(GetSpellBookItemInfo, slot, "spell")
                    local sid = okI and tonumber(Util.SafeVal(id, 0)) or 0
                    if sid > 0 and itemType == "SPELL" and not seenId[sid] then
                        seenId[sid] = true
                        local isPassive = IsPassiveSpell and Util.SafeBool(IsPassiveSpell, sid) or false
                        local name, subtext, castTimeMs, minRange, maxRange, powerCost = readSpellDetails(Util, sid)
                        if name ~= "" then
                            local entry = {
                                spell_id = sid,
                                name = name,
                                subtext = subtext,
                                rank = parseRankNumber(subtext),
                                is_passive = isPassive,
                                is_highest_rank = false,
                                cast_time_ms = castTimeMs,
                                min_range = minRange,
                                max_range = maxRange,
                            }
                            if powerCost ~= nil then
                                entry.power_cost = powerCost
                            end
                            rawList[#rawList + 1] = entry
                        end
                    end
                end
            end
        end
    end

    -- Determine highest rank per localized spell name (rank number first, spell_id tie-breaker)
    local bestByName = {}
    for i = 1, #rawList do
        local e = rawList[i]
        local cur = bestByName[e.name]
        if not cur or e.rank > cur.rank or (e.rank == cur.rank and e.spell_id > cur.spell_id) then
            bestByName[e.name] = e
        end
    end
    for _, best in pairs(bestByName) do
        best.is_highest_rank = true
    end

    local out = rawList
    if highestRankOnly then
        out = {}
        for i = 1, #rawList do
            if rawList[i].is_highest_rank then
                out[#out + 1] = rawList[i]
            end
        end
    end

    table.sort(out, function(a, b)
        return a.spell_id < b.spell_id
    end)
    return out
end

local function resolveSpellName(Util, spellId)
    if C_Spell and C_Spell.GetSpellName then
        local n = Util.SafeStr(C_Spell.GetSpellName, spellId)
        if n ~= "" then
            return n
        end
    end
    if C_Spell and C_Spell.GetSpellInfo then
        local ok, info = pcall(C_Spell.GetSpellInfo, spellId)
        if ok and type(info) == "table" then
            local n = tostring(Util.SafeVal(info.name, ""))
            if n ~= "" then
                return n
            end
        end
    end
    if GetSpellInfo then
        local ok, n = pcall(GetSpellInfo, spellId)
        if ok and type(n) == "string" and not Util.IsSecret(n) and n ~= "" then
            return n
        end
    end
    return nil
end

function Spellbook.Mount(app)
    local Util = getUtil()
    local cachedSpells = nil
    local revision = 0

    local emitChanged = Util.Debounce(0.25, function(reason)
        revision = revision + 1
        if not Util.SafeBool(InCombatLockdown) then
            cachedSpells = scanSpellbook(Util, false)
        end
        app:Emit("spellbook.changed", {
            reason = reason or "changed",
            revision = revision,
        })
    end)

    app:HandleQuery("spellbook.snapshot", function(params)
        local highestOnly = type(params) == "table" and params.highest_rank_only == true
        if Util.SafeBool(InCombatLockdown) then
            if cachedSpells then
                local list = cachedSpells
                if highestOnly then
                    list = {}
                    for i = 1, #cachedSpells do
                        if cachedSpells[i].is_highest_rank then
                            list[#list + 1] = cachedSpells[i]
                        end
                    end
                end
                return { revision = revision, spells = list }
            end
            return { error = "in combat lockdown" }, "BUSY"
        end

        local list = scanSpellbook(Util, false)
        cachedSpells = list
        if highestOnly then
            local filtered = {}
            for i = 1, #list do
                if list[i].is_highest_rank then
                    filtered[#filtered + 1] = list[i]
                end
            end
            return { revision = revision, spells = filtered }
        end
        return { revision = revision, spells = list }
    end)

    -- Batch resolve arbitrary spell/aura IDs (including triggered buffs/debuffs not in spellbook)
    app:HandleQuery("spell.resolve_names", function(params)
        if type(params) ~= "table" or type(params.spell_ids) ~= "table" then
            return { error = "spell_ids list required" }, "BAD_PARAMS"
        end
        local names = {}
        local missing = {}
        local seen = {}
        for i = 1, #params.spell_ids do
            local sid = tonumber(params.spell_ids[i])
            if sid and sid > 0 and not seen[sid] then
                seen[sid] = true
                local resolved = resolveSpellName(Util, sid)
                if resolved then
                    names[tostring(sid)] = resolved
                else
                    missing[#missing + 1] = sid
                end
            end
        end
        return {
            names = names,
            missing = missing,
        }
    end)

    if not Util.SafeBool(InCombatLockdown) then
        pcall(function()
            cachedSpells = scanSpellbook(Util, false)
        end)
    end

    local evFrame = CreateFrame("Frame")
    local events = {
        "SPELLS_CHANGED",
        "LEARNED_SPELL_IN_TAB",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event)
        emitChanged(event)
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        cachedSpells = nil
    end
end

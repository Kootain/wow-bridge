-- WowBridgeDomains_Character: Capability `character.profile`
-- Out-of-combat snapshot of player identity, talents (_forever_ classic tree + Retail C_Traits fallback),
-- equipped items (slots 1..19 with active use_spell_id), and spell haste / base GCD estimate.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Profile = {}
NS.Profile = Profile

local function roundN(val, decimals)
    local mult = 10 ^ (decimals or 2)
    return math.floor(val * mult + 0.5) / mult
end

local function scanClassicTalents(Util, includeUnlearned)
    if not (GetNumTalentTabs and GetNumTalents and GetTalentInfo) then
        return nil, nil, nil
    end
    local numTabs = Util.SafeNum(GetNumTalentTabs)
    if numTabs <= 0 then
        return nil, nil, nil
    end

    local talents = {}
    local bestTabIdx = 0
    local bestTabName = ""
    local bestPoints = -1

    for tab = 1, numTabs do
        if GetTalentTabInfo then
            local ok, a1, a2, a3, a4, a5 = pcall(GetTalentTabInfo, tab)
            if ok then
                local tabName = ""
                local pts = 0
                -- Classic Era: (name, texture, pointsSpent, fileName)
                -- Cata/MoP/some modern classic: (id, name, description, icon, pointsSpent, ...)
                if type(a1) == "string" and not Util.IsSecret(a1) then
                    tabName = a1
                    pts = tonumber(Util.SafeVal(a3, 0)) or 0
                elseif type(a2) == "string" and not Util.IsSecret(a2) then
                    tabName = a2
                    pts = tonumber(Util.SafeVal(a5, 0)) or 0
                end
                if pts > bestPoints then
                    bestPoints = pts
                    bestTabIdx = tab
                    bestTabName = tabName
                end
            end
        end

        local numTalents = Util.SafeNum(GetNumTalents, tab)
        for idx = 1, numTalents do
            local ok, tName, _, _, _, rank, maxRank, _, _, _, _, spellId = pcall(GetTalentInfo, tab, idx)
            if ok and type(tName) == "string" and not Util.IsSecret(tName) and tName ~= "" then
                local r = tonumber(Util.SafeVal(rank, 0)) or 0
                local mr = tonumber(Util.SafeVal(maxRank, 0)) or 0
                if includeUnlearned or r > 0 then
                    local entry = {
                        tab_idx = tab,
                        talent_idx = idx,
                        name = tName,
                        rank = r,
                        max_rank = mr,
                    }
                    local sid = tonumber(Util.SafeVal(spellId, 0)) or 0
                    if sid > 0 then
                        entry.spell_id = sid
                    end
                    talents[#talents + 1] = entry
                end
            end
        end
    end

    return talents, bestTabIdx, bestTabName
end

local function scanTraitTalents(Util, includeUnlearned)
    if not (C_ClassTalents and C_ClassTalents.GetActiveConfigID and C_Traits) then
        return {}
    end
    local okCfg, configId = pcall(C_ClassTalents.GetActiveConfigID)
    if not okCfg or not configId or Util.IsSecret(configId) then
        return {}
    end
    local okInfo, cfgInfo = pcall(C_Traits.GetConfigInfo, configId)
    if not okInfo or type(cfgInfo) ~= "table" or type(cfgInfo.treeIDs) ~= "table" then
        return {}
    end

    local talents = {}
    for tIdx = 1, #cfgInfo.treeIDs do
        local treeId = cfgInfo.treeIDs[tIdx]
        local okNodes, nodeIds = pcall(C_Traits.GetTreeNodes, treeId)
        if okNodes and type(nodeIds) == "table" then
            for nIdx = 1, #nodeIds do
                local okNode, nodeInfo = pcall(C_Traits.GetNodeInfo, configId, nodeIds[nIdx])
                if okNode and type(nodeInfo) == "table" then
                    local rank = tonumber(Util.SafeVal(nodeInfo.currentRank, 0)) or 0
                    local maxRank = tonumber(Util.SafeVal(nodeInfo.maxRanks, 0)) or 0
                    if includeUnlearned or rank > 0 then
                        local entryId = nodeInfo.activeEntry and nodeInfo.activeEntry.entryID
                        local spellId = nil
                        local name = ""
                        if entryId and C_Traits.GetEntryInfo then
                            local okE, eInfo = pcall(C_Traits.GetEntryInfo, configId, entryId)
                            if okE and type(eInfo) == "table" and eInfo.definitionID and C_Traits.GetDefinitionInfo then
                                local okD, dInfo = pcall(C_Traits.GetDefinitionInfo, eInfo.definitionID)
                                if okD and type(dInfo) == "table" then
                                    local sid = tonumber(Util.SafeVal(dInfo.spellID, 0)) or 0
                                    if sid > 0 then
                                        spellId = sid
                                        if C_Spell and C_Spell.GetSpellName then
                                            name = Util.SafeStr(C_Spell.GetSpellName, sid)
                                        end
                                    end
                                    if name == "" and type(dInfo.overrideName) == "string" then
                                        name = dInfo.overrideName
                                    end
                                end
                            end
                        end
                        if name ~= "" or spellId then
                            local item = {
                                tab_idx = tIdx,
                                talent_idx = nIdx,
                                name = name,
                                rank = rank,
                                max_rank = maxRank,
                            }
                            if spellId then
                                item.spell_id = spellId
                            end
                            talents[#talents + 1] = item
                        end
                    end
                end
            end
        end
    end
    return talents
end

local function scanEquipment(Util)
    local items = {}
    if not GetInventoryItemID then
        return items
    end
    local getItemSpellFn = (C_Item and C_Item.GetItemSpell) or GetItemSpell
    local getItemNameFn = C_Item and C_Item.GetItemNameByID

    for slot = 1, 19 do
        local okId, rawId = pcall(GetInventoryItemID, "player", slot)
        local itemId = okId and tonumber(Util.SafeVal(rawId, 0)) or 0
        if itemId > 0 then
            local name = ""
            if getItemNameFn then
                name = Util.SafeStr(getItemNameFn, itemId)
            end
            if name == "" and GetItemInfo then
                local okN, n = pcall(GetItemInfo, itemId)
                if okN and type(n) == "string" and not Util.IsSecret(n) then
                    name = n
                end
            end
            if name == "" and GetInventoryItemLink then
                local link = Util.SafeStr(GetInventoryItemLink, "player", slot)
                name = link:match("%[(.-)%]") or ""
            end

            local useSpellId = nil
            local isUsable = false
            if getItemSpellFn then
                local okS, spName, spId = pcall(getItemSpellFn, itemId)
                if okS then
                    local safeName = Util.SafeVal(spName, nil)
                    local safeId = tonumber(Util.SafeVal(spId, 0)) or 0
                    if safeId > 0 then
                        useSpellId = safeId
                        isUsable = true
                    elseif type(safeName) == "string" and safeName ~= "" then
                        isUsable = true
                    end
                end
            end

            local entry = {
                slot_id = slot,
                item_id = itemId,
                name = name,
                is_usable = isUsable,
            }
            if useSpellId then
                entry.use_spell_id = useSpellId
            end
            items[#items + 1] = entry
        end
    end
    return items
end

local function buildProfileSnapshot(Util, includeUnlearned)
    local realm = Util.SafeStr(GetRealmName)
    if realm == "" and GetNormalizedRealmName then
        realm = Util.SafeStr(GetNormalizedRealmName)
    end

    local className, classFile = "", ""
    if UnitClass then
        local ok, cn, cf = pcall(UnitClass, "player")
        if ok then
            className = tostring(Util.SafeVal(cn, ""))
            classFile = tostring(Util.SafeVal(cf, ""))
        end
    end

    local raceFile = ""
    if UnitRace then
        local ok, _, rf = pcall(UnitRace, "player")
        if ok then
            raceFile = tostring(Util.SafeVal(rf, ""))
        end
    end

    local talents, classicSpecId, classicSpecName = scanClassicTalents(Util, includeUnlearned)
    local specId = 0
    local specName = ""
    if GetSpecialization and GetSpecializationInfo then
        local okIdx, idx = pcall(GetSpecialization)
        local safeIdx = okIdx and tonumber(Util.SafeVal(idx, 0)) or 0
        if safeIdx > 0 then
            local okInfo, sid, sname = pcall(GetSpecializationInfo, safeIdx)
            if okInfo then
                specId = tonumber(Util.SafeVal(sid, 0)) or 0
                specName = tostring(Util.SafeVal(sname, ""))
            end
        end
    end
    if talents == nil then
        talents = scanTraitTalents(Util, includeUnlearned)
    else
        if specId == 0 and classicSpecId then
            specId = classicSpecId
        end
        if specName == "" and classicSpecName then
            specName = classicSpecName
        end
    end

    local haste = 0.0
    if UnitSpellHaste then
        local h = Util.SafeNumOrNil(UnitSpellHaste, "player")
        if h ~= nil then
            haste = h
        end
    elseif GetHaste then
        local h = Util.SafeNumOrNil(GetHaste)
        if h ~= nil then
            haste = h
        end
    end
    local baseGcd = 1.5 / (1.0 + math.max(0.0, haste) / 100.0)
    if baseGcd < 1.0 then
        baseGcd = 1.0
    end

    return {
        name = Util.SafeUnitName and Util.SafeUnitName("player") or Util.SafeStr(UnitName, "player"),
        realm = realm,
        class_file = classFile,
        class_name = className,
        spec_id = specId,
        spec_name = specName,
        race_file = raceFile,
        level = Util.SafeNum(UnitLevel, "player"),
        spell_haste_pct = roundN(haste, 2),
        base_gcd_sec = roundN(baseGcd, 3),
        talents = talents,
        equipment = scanEquipment(Util),
    }
end

function Profile.Mount(app)
    local Util = getUtil()
    local cachedSnapshot = nil
    local revision = 0

    local emitChanged = Util.Debounce(0.25, function(reason)
        revision = revision + 1
        if not Util.SafeBool(InCombatLockdown) then
            cachedSnapshot = buildProfileSnapshot(Util, false)
        end
        app:Emit("profile.changed", {
            reason = reason or "changed",
            revision = revision,
        })
    end)

    app:HandleQuery("profile.snapshot", function(params)
        local includeUnlearned = type(params) == "table" and params.include_unlearned == true
        if Util.SafeBool(InCombatLockdown) then
            if cachedSnapshot and not includeUnlearned then
                return cachedSnapshot
            end
            return { error = "in combat lockdown" }, "BUSY"
        end
        local snap = buildProfileSnapshot(Util, includeUnlearned)
        if not includeUnlearned then
            cachedSnapshot = snap
        end
        return snap
    end)

    -- Populate out-of-combat cache on mount if possible
    if not Util.SafeBool(InCombatLockdown) then
        pcall(function()
            cachedSnapshot = buildProfileSnapshot(Util, false)
        end)
    end

    local evFrame = CreateFrame("Frame")
    local events = {
        "PLAYER_EQUIPMENT_CHANGED",
        "CHARACTER_POINTS_CHANGED",
        "ACTIVE_TALENT_GROUP_CHANGED",
        "PLAYER_TALENT_UPDATE",
        "PLAYER_SPECIALIZATION_CHANGED",
        "TRAIT_CONFIG_UPDATED",
        "PLAYER_LEVEL_UP",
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
        cachedSnapshot = nil
    end
end

-- WowDomains_Inventory: Capability `inventory.items` (snapshots, item counts, equipment, currencies, changed Event).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Items = {}
NS.Items = Items

local function scanBagIndices(Util, bagIndices)
    local out = {}
    local numSlotsFn = (C_Container and C_Container.GetContainerNumSlots) or GetContainerNumSlots
    local itemInfoFn = C_Container and C_Container.GetContainerItemInfo
    if not (numSlotsFn and itemInfoFn) then
        return out
    end
    for i = 1, #bagIndices do
        local bag = bagIndices[i]
        local slots = Util.SafeNum(numSlotsFn, bag)
        for slot = 1, slots do
            local ok, info = pcall(itemInfoFn, bag, slot)
            if ok and type(info) == "table" and info.itemID then
                local ilvl = 0
                if C_Item and C_Item.GetDetailedItemLevelInfo and info.hyperlink then
                    ilvl = Util.SafeNum(C_Item.GetDetailedItemLevelInfo, info.hyperlink)
                end
                out[#out + 1] = {
                    bag = bag,
                    slot = slot,
                    item_id = tonumber(Util.SafeVal(info.itemID, 0)) or 0,
                    count = tonumber(Util.SafeVal(info.stackCount, 1)) or 1,
                    quality = tonumber(Util.SafeVal(info.quality, 1)) or 1,
                    ilvl = ilvl,
                    bound = not not Util.SafeVal(info.isBound, false),
                    locked = not not Util.SafeVal(info.isLocked, false),
                }
            end
        end
    end
    return out
end

function Items.Mount(app)
    local Util = getUtil()
    local bankOpen = false
    local guildBankOpen = false
    local revision = 0

    local emitChanged = Util.Debounce(0.15, function(source)
        revision = revision + 1
        app:Emit("changed", {
            source = source,
            revision = revision,
        })
    end)

    -- Query: bags.snapshot
    app:HandleQuery("bags.snapshot", function()
        local maxBag = (NUM_TOTAL_EQUIPPED_BAG_SLOTS) or ((NUM_BAG_SLOTS or 4) + 1)
        local indices = {}
        for bag = 0, maxBag do
            indices[#indices + 1] = bag
        end
        local items = scanBagIndices(Util, indices)
        return {
            revision = revision,
            bags = items,
        }
    end)

    -- Query: bags.item_count
    app:HandleQuery("bags.item_count", function(params)
        if type(params) ~= "table" or type(params.item_ids) ~= "table" then
            return { error = "item_ids list required" }, "BAD_PARAMS"
        end
        local includeBank = params.include_bank == true
        local includeWarband = params.include_warband == true
        local getCountFn = (C_Item and C_Item.GetItemCount) or GetItemCount
        if not getCountFn then
            return { error = "GetItemCount unavailable" }, "UNREADABLE"
        end
        local counts = {}
        for i = 1, #params.item_ids do
            local id = tonumber(params.item_ids[i])
            if id and id > 0 then
                counts[tostring(id)] = Util.SafeNum(getCountFn, id, includeBank, false, includeBank, includeWarband)
            end
        end
        return { counts = counts }
    end)

    -- Query: bank.snapshot
    app:HandleQuery("bank.snapshot", function(params)
        local scope = (type(params) == "table" and params.scope) or "character"
        if scope == "guild" then
            if not guildBankOpen then
                return { error = "guild bank closed" }, "UNREADABLE"
            end
            local items = {}
            local numTabs = Util.SafeNum(GetNumGuildBankTabs)
            for tab = 1, numTabs do
                for slot = 1, 98 do
                    local link = Util.SafeStr(GetGuildBankItemLink, tab, slot)
                    if link ~= "" then
                        local itemId = tonumber(link:match("item:(%d+)")) or 0
                        local okG, _, count = pcall(GetGuildBankItemInfo, tab, slot)
                        items[#items + 1] = {
                            bag = tab,
                            slot = slot,
                            item_id = itemId,
                            count = (okG and tonumber(Util.SafeVal(count, 1))) or 1,
                        }
                    end
                end
            end
            return { scope = scope, items = items }
        end

        if not bankOpen then
            return { error = "bank closed" }, "UNREADABLE"
        end

        local indices = {}
        if scope == "warband" then
            local first = (Enum and Enum.BagIndex and Enum.BagIndex.AccountBankTab_1) or 13
            local last = (Enum and Enum.BagIndex and Enum.BagIndex.AccountBankTab_5) or 17
            for b = first, last do
                indices[#indices + 1] = b
            end
        else
            -- Character bank main container + bank bag slots
            local mainBank = (Enum and Enum.BagIndex and Enum.BagIndex.Bank) or -1
            indices[#indices + 1] = mainBank
            local firstBag = (Enum and Enum.BagIndex and Enum.BagIndex.CharacterBankTab_1) or 6
            local lastBag = (Enum and Enum.BagIndex and Enum.BagIndex.CharacterBankTab_6) or 12
            for b = firstBag, lastBag do
                indices[#indices + 1] = b
            end
        end
        return {
            scope = scope,
            items = scanBagIndices(Util, indices),
        }
    end)

    -- Query: equipment.snapshot
    app:HandleQuery("equipment.snapshot", function()
        local avgIlvl, eqIlvl = 0, 0
        if GetAverageItemLevel then
            local ok, a, e = pcall(GetAverageItemLevel)
            if ok then
                avgIlvl = math.floor((tonumber(Util.SafeVal(a, 0)) or 0) * 10 + 0.5) / 10
                eqIlvl = math.floor((tonumber(Util.SafeVal(e, 0)) or 0) * 10 + 0.5) / 10
            end
        end
        local slots = {}
        for slotId = 1, 19 do
            local itemId = Util.SafeNum(GetInventoryItemID, "player", slotId)
            if itemId > 0 then
                local link = Util.SafeStr(GetInventoryItemLink, "player", slotId)
                local ilvl = 0
                if link ~= "" and C_Item and C_Item.GetDetailedItemLevelInfo then
                    ilvl = Util.SafeNum(C_Item.GetDetailedItemLevelInfo, link)
                end
                local dur, maxDur = 0, 0
                if GetInventoryItemDurability then
                    local okD, d, md = pcall(GetInventoryItemDurability, slotId)
                    if okD then
                        dur = tonumber(Util.SafeVal(d, 0)) or 0
                        maxDur = tonumber(Util.SafeVal(md, 0)) or 0
                    end
                end
                slots[#slots + 1] = {
                    slot_id = slotId,
                    item_id = itemId,
                    ilvl = ilvl,
                    durability = dur,
                    max_durability = maxDur,
                }
            end
        end
        return {
            avg_ilvl = avgIlvl,
            equipped_ilvl = eqIlvl,
            slots = slots,
        }
    end)

    -- Query: currencies.list
    app:HandleQuery("currencies.list", function(params)
        if not (C_CurrencyInfo and C_CurrencyInfo.GetCurrencyInfo) then
            return { error = "C_CurrencyInfo unavailable" }, "UNREADABLE"
        end
        local list = {}
        local requested = type(params) == "table" and type(params.currency_ids) == "table" and params.currency_ids or nil
        if requested then
            for i = 1, #requested do
                local cid = tonumber(requested[i])
                if cid and cid > 0 then
                    local ok, info = pcall(C_CurrencyInfo.GetCurrencyInfo, cid)
                    if ok and type(info) == "table" then
                        list[#list + 1] = {
                            id = cid,
                            name = tostring(Util.SafeVal(info.name, "")),
                            quantity = tonumber(Util.SafeVal(info.quantity, 0)) or 0,
                            max_qty = tonumber(Util.SafeVal(info.maxQuantity, 0)) or 0,
                            weekly_earned = tonumber(Util.SafeVal(info.quantityEarnedThisWeek, 0)) or 0,
                        }
                    end
                end
            end
        elseif C_CurrencyInfo.GetCurrencyListSize and C_CurrencyInfo.GetCurrencyListInfo then
            local n = Util.SafeNum(C_CurrencyInfo.GetCurrencyListSize)
            for idx = 1, n do
                local ok, info = pcall(C_CurrencyInfo.GetCurrencyListInfo, idx)
                if ok and type(info) == "table" and not info.isHeader and info.currencyID then
                    list[#list + 1] = {
                        id = tonumber(Util.SafeVal(info.currencyID, 0)) or 0,
                        name = tostring(Util.SafeVal(info.name, "")),
                        quantity = tonumber(Util.SafeVal(info.quantity, 0)) or 0,
                        max_qty = tonumber(Util.SafeVal(info.maxQuantity, 0)) or 0,
                        weekly_earned = tonumber(Util.SafeVal(info.quantityEarnedThisWeek, 0)) or 0,
                    }
                end
            end
        end
        return { currencies = list }
    end)

    local evFrame = CreateFrame("Frame")
    local events = {
        "BAG_UPDATE_DELAYED",
        "PLAYER_EQUIPMENT_CHANGED",
        "CURRENCY_DISPLAY_UPDATE",
        "PLAYERBANKSLOTS_CHANGED",
        "BANKFRAME_OPENED",
        "BANKFRAME_CLOSED",
        "GUILDBANKFRAME_OPENED",
        "GUILDBANKFRAME_CLOSED",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event)
        if event == "BANKFRAME_OPENED" then
            bankOpen = true
            emitChanged("bank")
        elseif event == "BANKFRAME_CLOSED" then
            bankOpen = false
        elseif event == "GUILDBANKFRAME_OPENED" then
            guildBankOpen = true
            emitChanged("bank")
        elseif event == "GUILDBANKFRAME_CLOSED" then
            guildBankOpen = false
        elseif event == "BAG_UPDATE_DELAYED" then
            emitChanged("bags")
        elseif event == "PLAYER_EQUIPMENT_CHANGED" then
            emitChanged("equipment")
        elseif event == "CURRENCY_DISPLAY_UPDATE" then
            emitChanged("currency")
        elseif event == "PLAYERBANKSLOTS_CHANGED" then
            emitChanged("bank")
        end
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

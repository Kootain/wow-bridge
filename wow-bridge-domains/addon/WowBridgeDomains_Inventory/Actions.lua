-- WowDomains_Inventory: Capability `inventory.actions` (guarded atomic bag/bank operations).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Actions = {}
NS.Actions = Actions

local function verifyContainerItem(Util, bag, slot, expectedItemId)
    if type(bag) ~= "number" or type(slot) ~= "number" or type(expectedItemId) ~= "number" then
        return false, "BAD_PARAMS", "bag, slot, expected_item_id required"
    end
    local infoFn = C_Container and C_Container.GetContainerItemInfo
    if not infoFn then
        return false, "UNREADABLE", "C_Container.GetContainerItemInfo unavailable"
    end
    local ok, info = pcall(infoFn, bag, slot)
    if not ok or type(info) ~= "table" or not info.itemID then
        return false, "REJECTED", "slot is empty"
    end
    if tonumber(Util.SafeVal(info.itemID, 0)) ~= expectedItemId then
        return false, "REJECTED", "item_id mismatch at slot"
    end
    if Util.SafeVal(info.isLocked, false) then
        return false, "BUSY", "item is locked"
    end
    return true, info
end

function Actions.Mount(app)
    local Util = getUtil()
    local bankOpen = false

    local evFrame = CreateFrame("Frame")
    evFrame:RegisterEvent("BANKFRAME_OPENED")
    evFrame:RegisterEvent("BANKFRAME_CLOSED")
    evFrame:SetScript("OnEvent", function(_, event)
        bankOpen = (event == "BANKFRAME_OPENED")
    end)

    -- Write: Call("bags.sort")
    app:HandleCall("bags.sort", function()
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT" }, "REJECTED"
        end
        if C_Container and C_Container.SortBags then
            C_Container.SortBags()
            return { ok = true }
        end
        return { error = "SortBags unavailable" }, "FAILED"
    end)

    -- Write: Call("item.move")
    app:HandleCall("item.move", function(params)
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT" }, "REJECTED"
        end
        if type(params) ~= "table" then
            return { error = "params table required" }, "BAD_PARAMS"
        end
        local fromBag, fromSlot = tonumber(params.from_bag), tonumber(params.from_slot)
        local toBag, toSlot = tonumber(params.to_bag), tonumber(params.to_slot)
        local expectedId = tonumber(params.expected_item_id)
        local splitQty = params.split_qty and tonumber(params.split_qty) or nil
        if not (fromBag and fromSlot and toBag and toSlot and expectedId) then
            return { error = "from_bag, from_slot, to_bag, to_slot, expected_item_id required" }, "BAD_PARAMS"
        end

        local okVerify, resOrCode, msg = verifyContainerItem(Util, fromBag, fromSlot, expectedId)
        if not okVerify then
            return { error = msg }, resOrCode
        end

        if CursorHasItem and CursorHasItem() then
            return { error = "cursor already holding an item" }, "BUSY"
        end

        local pickupFn = C_Container and C_Container.PickupContainerItem
        local splitFn = C_Container and C_Container.SplitContainerItem
        if not pickupFn then
            return { error = "PickupContainerItem unavailable" }, "FAILED"
        end

        if splitQty and splitQty > 0 and splitFn then
            splitFn(fromBag, fromSlot, splitQty)
        else
            pickupFn(fromBag, fromSlot)
        end
        pickupFn(toBag, toSlot)
        return { moved = true }
    end)

    -- Write: Call("bank.deposit_reagents")
    app:HandleCall("bank.deposit_reagents", function()
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT" }, "REJECTED"
        end
        if not bankOpen then
            return { error = "BANK_CLOSED" }, "UNREADABLE"
        end
        if C_Bank and C_Bank.AutoDepositItemsIntoBank and Enum and Enum.BankType then
            C_Bank.AutoDepositItemsIntoBank(Enum.BankType.Character)
            return { ok = true }
        elseif DepositReagentBank then
            DepositReagentBank()
            return { ok = true }
        end
        return { error = "deposit reagents API unavailable" }, "FAILED"
    end)

    -- Write: Call("bank.transfer")
    app:HandleCall("bank.transfer", function(params)
        if Util.SafeBool(InCombatLockdown) then
            return { error = "IN_COMBAT" }, "REJECTED"
        end
        if not bankOpen then
            return { error = "BANK_CLOSED" }, "UNREADABLE"
        end
        if type(params) ~= "table" then
            return { error = "params required" }, "BAD_PARAMS"
        end
        local bag = tonumber(params.bag)
        local slot = tonumber(params.slot)
        local expectedId = tonumber(params.expected_item_id)
        local okVerify, resOrCode, msg = verifyContainerItem(Util, bag, slot, expectedId)
        if not okVerify then
            return { error = msg }, resOrCode
        end
        local useFn = C_Container and C_Container.UseContainerItem
        if not useFn then
            return { error = "UseContainerItem unavailable" }, "FAILED"
        end
        useFn(bag, slot)
        return { ok = true }
    end)

    -- Write: Call("item.use") with two-stage hardware click
    app:HandleCall("item.use", function(params, ctx)
        if type(params) ~= "table" then
            return { error = "params required" }, "BAD_PARAMS"
        end
        local bag = tonumber(params.bag)
        local slot = tonumber(params.slot)
        local expectedId = tonumber(params.expected_item_id)
        if not (bag and slot and expectedId) then
            return { error = "bag, slot, expected_item_id required" }, "BAD_PARAMS"
        end

        return ctx:WithHardwareClick(
            function()
                if Util.SafeBool(InCombatLockdown) then
                    return false, "IN_COMBAT"
                end
                local okVerify, _, msg = verifyContainerItem(Util, bag, slot, expectedId)
                if not okVerify then
                    return false, msg
                end
                return true
            end,
            function()
                local useFn = C_Container and C_Container.UseContainerItem
                if not useFn then
                    return { used = false, error = "UseContainerItem unavailable" }
                end
                useFn(bag, slot)
                return { used = true, bag = bag, slot = slot, item_id = expectedId }
            end,
            { ttlSec = 8 }
        )
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

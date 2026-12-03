-- WowDomains_Inventory: Capability `inventory.summary` (lightweight State: copper, free slots, bank open).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Summary = {}
NS.Summary = Summary

function Summary.Mount(app)
    local Util = getUtil()
    local bankOpen = false
    local warbandBankOpen = false
    local guildBankOpen = false
    local cached = {}

    local function countRange(firstBag, lastBag)
        local free, total = 0, 0
        local numSlotsFn = (C_Container and C_Container.GetContainerNumSlots) or GetContainerNumSlots
        local numFreeFn = (C_Container and C_Container.GetContainerNumFreeSlots) or GetContainerNumFreeSlots
        if not (numSlotsFn and numFreeFn) then
            return 0, 0
        end
        for bag = firstBag, lastBag do
            total = total + Util.SafeNum(numSlotsFn, bag)
            free = free + Util.SafeNum(numFreeFn, bag)
        end
        return free, total
    end

    local function refresh()
        local regularMax = NUM_BAG_SLOTS or 4
        local reagentBag = (Enum and Enum.BagIndex and Enum.BagIndex.ReagentBag) or 5
        local freeSlots, totalSlots = countRange(0, regularMax)
        local reagentFree, reagentTotal = countRange(reagentBag, reagentBag)

        local flags = 0
        if bankOpen        then flags = flags + 1 end
        if warbandBankOpen then flags = flags + 2 end
        if guildBankOpen   then flags = flags + 4 end

        -- Positional array: [copper, free_slots, total_slots, reagent_free, reagent_total, flags_mask] (~16B)
        cached = {
            Util.SafeNum(GetMoney),
            freeSlots,
            totalSlots,
            reagentFree,
            reagentTotal,
            flags,
        }
    end

    refresh()

    local evFrame = CreateFrame("Frame")
    local events = {
        "PLAYER_MONEY",
        "BAG_UPDATE_DELAYED",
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
            warbandBankOpen = (C_Bank and C_Bank.CanUseBank and Enum and Enum.BankType and Enum.BankType.Account)
                and Util.SafeBool(C_Bank.CanUseBank, Enum.BankType.Account)
                or false
        elseif event == "BANKFRAME_CLOSED" then
            bankOpen = false
            warbandBankOpen = false
        elseif event == "GUILDBANKFRAME_OPENED" then
            guildBankOpen = true
        elseif event == "GUILDBANKFRAME_CLOSED" then
            guildBankOpen = false
        end
        refresh()
    end)

    app:State("summary", function()
        return cached
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

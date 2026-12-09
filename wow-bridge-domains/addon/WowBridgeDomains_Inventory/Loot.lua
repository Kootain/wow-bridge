-- WowDomains_Inventory: Capability `inventory.loot` (reliable loot item & money Events).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Loot = {}
NS.Loot = Loot

local function parseMoneyCopper(text)
    if type(text) ~= "string" then return 0 end
    -- Matches English ("12 Gold, 34 Silver, 56 Copper") and Chinese ("12金34银56铜")
    local gold = tonumber(text:match("(%d+)%s*[Gg]old") or text:match("(%d+)%s*金")) or 0
    local silver = tonumber(text:match("(%d+)%s*[Ss]ilver") or text:match("(%d+)%s*银")) or 0
    local copper = tonumber(text:match("(%d+)%s*[Cc]opper") or text:match("(%d+)%s*铜")) or 0
    return gold * 10000 + silver * 100 + copper
end

function Loot.Mount(app)
    local Util = getUtil()
    local evFrame = CreateFrame("Frame")
    evFrame:RegisterEvent("CHAT_MSG_LOOT")
    evFrame:RegisterEvent("CHAT_MSG_MONEY")

    evFrame:SetScript("OnEvent", function(_, event, rawMsg, sender)
        local text = tostring(Util.SafeVal(rawMsg, ""))
        if text == "" then return end

        if event == "CHAT_MSG_LOOT" then
            local itemId = tonumber(text:match("|Hitem:(%d+):")) or 0
            local count = tonumber(text:match("|h|rx(%d+)")) or tonumber(text:match("x(%d+)")) or 1
            local playerName = Util.SafeUnitName and Util.SafeUnitName("player") or Util.SafeStr(UnitName, "player")
            local shortPlayer = Util.SafeStr(UnitName, "player")
            local senderStr = tostring(Util.SafeVal(sender, ""))
            local isSelf = (senderStr == "" or senderStr == playerName or senderStr == shortPlayer
                or senderStr:sub(1, #playerName + 1) == (playerName .. "-")
                or senderStr:sub(1, #shortPlayer + 1) == (shortPlayer .. "-"))
            app:Emit("loot.item", {
                item_id = itemId,
                count = count,
                is_self = isSelf,
                raw_text = text,
            })
        elseif event == "CHAT_MSG_MONEY" then
            app:Emit("loot.money", {
                copper = parseMoneyCopper(text),
                raw_text = text,
            })
        end
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

local _, NS = ...

local Market = {}
NS.Market = Market

local NEUTRAL_SUBZONES = {
    ["Booty Bay"] = true, ["藏宝海湾"] = true,
    ["Gadgetzan"] = true, ["加基森"] = true,
    ["Everlook"] = true, ["永望镇"] = true,
}

local WIRE_CODES = { unknown = 0, alliance = 1, horde = 2, neutral = 3 }

local function readableString(fn, ...)
    if not fn then return nil end
    local ok, value = pcall(fn, ...)
    if ok and not WowDomains.Util.IsSecret(value) and type(value) == "string" then
        return value
    end
end

function Market.Detect()
    local subzone = readableString(GetSubZoneText)
    if subzone == nil then return "unknown" end
    if NEUTRAL_SUBZONES[subzone] then return "neutral" end

    local faction = readableString(UnitFactionGroup, "player")
    if faction == "Alliance" then return "alliance" end
    if faction == "Horde" then return "horde" end
    return "unknown"
end

function Market.Encode(house)
    return WIRE_CODES[house] or WIRE_CODES.unknown
end

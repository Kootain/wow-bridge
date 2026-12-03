-- WowDomains_World: Capability `world.zone` (low-frequency map/zone/instance state).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Zone = {}
NS.Zone = Zone

local INSTANCE_TYPE_ENUM = {
    none = 0,
    party = 1,
    raid = 2,
    pvp = 3,
    arena = 4,
    scenario = 5,
    neighborhood = 6,
}

function Zone.Mount(app)
    local Util = getUtil()
    local cached = {}

    local function refresh()
        local mapId = 0
        if C_Map and C_Map.GetBestMapForUnit then
            mapId = Util.SafeNum(C_Map.GetBestMapForUnit, "player")
        end
        local instName, instType, diffId = "", "none", 0
        if GetInstanceInfo then
            local ok, n, t, d = pcall(GetInstanceInfo)
            if ok then
                instName = Util.SafeVal(n, "")
                instType = Util.SafeVal(t, "none")
                diffId = tonumber(Util.SafeVal(d, 0)) or 0
            end
        end
        local instTypeStr = tostring(instType or "none")
        local instTypeEnc = INSTANCE_TYPE_ENUM[instTypeStr]
        if instTypeEnc == nil then instTypeEnc = instTypeStr end
        local flags = 0
        if Util.SafeBool(IsResting) then flags = flags + 1 end
        if Util.SafeBool(IsIndoors) then flags = flags + 2 end
        -- Positional array: [map_id, zone, subzone, inst_name, inst_type_enum, diff_id, flags_mask] (~52B)
        cached = {
            mapId,
            Util.SafeStr(GetZoneText),
            Util.SafeStr(GetSubZoneText),
            tostring(instName or ""),
            instTypeEnc,
            diffId,
            flags,
        }
    end

    refresh()

    local evFrame = CreateFrame("Frame")
    local events = {
        "PLAYER_ENTERING_WORLD",
        "ZONE_CHANGED",
        "ZONE_CHANGED_INDOORS",
        "ZONE_CHANGED_NEW_AREA",
        "PLAYER_UPDATE_RESTING",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", refresh)

    app:State("zone", function()
        return cached
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
    end
end

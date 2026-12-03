-- WowDomains_World: Capability `world.nav` (real-time player coordinates, facing, and movement flags).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Nav = {}
NS.Nav = Nav

function Nav.Mount(app)
    local Util = getUtil()

    local function readNav()
        local posX, posY = -1, -1
        if C_Map and C_Map.GetBestMapForUnit and C_Map.GetPlayerMapPosition then
            local mapId = Util.SafeNum(C_Map.GetBestMapForUnit, "player")
            if mapId and mapId > 0 then
                local ok, pos = pcall(C_Map.GetPlayerMapPosition, mapId, "player")
                if ok and pos and pos.GetXY then
                    local okXY, x, y = pcall(pos.GetXY, pos)
                    if okXY and type(x) == "number" and type(y) == "number"
                        and not Util.IsSecret(x) and not Util.IsSecret(y) then
                        posX = math.floor(x * 10000 + 0.5)
                        posY = math.floor(y * 10000 + 0.5)
                    end
                end
            end
        end

        local facingRaw = Util.SafeNumOrNil(GetPlayerFacing)
        local facing = facingRaw and math.floor(facingRaw * 1000 + 0.5) or -1

        local speedRaw = Util.SafeNum(GetUnitSpeed, "player")
        local speed = math.floor(math.max(0, speedRaw) * 10 + 0.5)

        local skyriding = false
        if C_PlayerInfo and C_PlayerInfo.GetGlidingInfo then
            local okG, isGliding = pcall(C_PlayerInfo.GetGlidingInfo)
            if okG and not Util.IsSecret(isGliding) then
                skyriding = not not isGliding
            end
        end

        local flags = 0
        if speed > 0                  then flags = flags + 1 end
        if Util.SafeBool(IsMounted)   then flags = flags + 2 end
        if Util.SafeBool(IsFlying)    then flags = flags + 4 end
        if skyriding                  then flags = flags + 8 end
        if Util.SafeBool(IsSwimming)  then flags = flags + 16 end
        if Util.SafeBool(IsFalling)   then flags = flags + 32 end

        -- Positional array: [pos_x, pos_y, facing, speed, flags_mask] (~15B)
        return { posX, posY, facing, speed, flags }
    end

    app:State("nav", readNav)

    return function() end
end

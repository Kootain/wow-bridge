-- WowDomains_Core: Shared Lua defensive utilities & namespace bootstrap.
local _, NS = ...
NS = NS or {}

local WowDomains = _G.WowDomains or {}
_G.WowDomains = WowDomains
WowDomains.VERSION = "0.1.0"
WowDomains.SCHEMA_VERSION = 1

local Util = {}
NS.Util = Util
WowDomains.Util = Util

local _isSecretFn = issecretvalue

function Util.IsSecret(val)
    if _isSecretFn then
        local ok, res = pcall(_isSecretFn, val)
        return ok and res == true
    end
    return false
end

function Util.SafeNum(fn, ...)
    if not fn then return 0 end
    local ok, val = pcall(fn, ...)
    if not ok or val == nil then return 0 end
    if Util.IsSecret(val) then return -1 end
    return tonumber(val) or 0
end

function Util.SafeNumOrNil(fn, ...)
    if not fn then return nil end
    local ok, val = pcall(fn, ...)
    if not ok or val == nil then return nil end
    if Util.IsSecret(val) then return nil end
    return tonumber(val)
end

function Util.SafeBool(fn, ...)
    if not fn then return false end
    local ok, val = pcall(fn, ...)
    if not ok or val == nil then return false end
    if Util.IsSecret(val) then return false end
    return not not val
end

function Util.SafeStr(fn, ...)
    if not fn then return "" end
    local ok, val = pcall(fn, ...)
    if not ok or val == nil then return "" end
    if Util.IsSecret(val) then return "" end
    return tostring(val)
end

function Util.RealmName()
    local realm = Util.SafeStr(GetRealmName)
    if realm:match("%S") then return realm end
    if GetNormalizedRealmName then
        realm = Util.SafeStr(GetNormalizedRealmName)
        if realm:match("%S") then return realm end
    end
    if UnitFullName then
        local ok, _, unitRealm = pcall(UnitFullName, "player")
        if ok and unitRealm ~= nil and not Util.IsSecret(unitRealm) then
            realm = tostring(unitRealm)
            if realm:match("%S") then return realm end
        end
    end
    if GetRealmID then
        local id = Util.SafeNumOrNil(GetRealmID)
        if id and id > 0 then
            return tostring(math.floor(id))
        end
    end
    if UnitGUID then
        local guid = Util.SafeStr(UnitGUID, "player")
        local serverId = guid:match("^Player%-(%d+)%-")
        if serverId and serverId ~= "0" then
            return serverId
        end
    end
    return ""
end

function Util.SafeVal(val, fallback)
    if val == nil or Util.IsSecret(val) then
        return fallback
    end
    return val
end

function Util.WowMs()
    if GetTime then
        local ok, t = pcall(GetTime)
        if ok and type(t) == "number" and not Util.IsSecret(t) then
            return math.floor(t * 1000 + 0.5)
        end
    end
    return 0
end

-- Resolve full unit display name (preserves multi-word names like `First Last` on Forever).
function Util.SafeUnitName(unit)
    if not unit then return "" end
    local best = ""
    if GetUnitName then
        local s = Util.SafeStr(GetUnitName, unit, false)
        if s ~= "" then
            -- Strip cross-realm marker ` (*)` appended by GetUnitName when showServerName=false
            s = s:gsub("%s*%(%*%)$", "")
            best = s
        end
    end
    if UnitFullName then
        local ok, n = pcall(UnitFullName, unit)
        if ok and type(n) == "string" and not Util.IsSecret(n) and #n > #best then
            best = n
        end
    end
    if UnitName then
        local ok, n = pcall(UnitName, unit)
        if ok and type(n) == "string" and not Util.IsSecret(n) and #n > #best then
            best = n
        end
    end
    return best
end

function Util.Print(msg)
    if DEFAULT_CHAT_FRAME then
        DEFAULT_CHAT_FRAME:AddMessage("|cff38bdf8[WowDomains]|r " .. tostring(msg))
    end
end

function Util.SplitCap(capId)
    if type(capId) ~= "string" then
        return nil, nil
    end
    local dom, cap = capId:match("^([%w_%-]+)%.([%w_%-]+)$")
    return dom, cap
end

local TIER_RANK = {
    none = 0,
    S = 1,
    M = 2,
    L = 3,
    XL = 4,
    TURBO = 5,
}

function Util.NormalizeTier(tier)
    if not tier then return "none" end
    local s = tostring(tier)
    if string.lower(s) == "none" or string.lower(s) == "off" then
        return "none"
    end
    local u = string.upper(s)
    if TIER_RANK[u] ~= nil then
        return u
    end
    return "S"
end

function Util.MaxTier(a, b)
    local na = Util.NormalizeTier(a)
    local nb = Util.NormalizeTier(b)
    if (TIER_RANK[nb] or 0) > (TIER_RANK[na] or 0) then
        return nb
    end
    return na
end

function Util.Debounce(delaySec, fn)
    local timer = nil
    return function(...)
        local args = { ... }
        if timer and timer.Cancel then
            timer:Cancel()
        end
        if C_Timer and C_Timer.NewTimer then
            timer = C_Timer.NewTimer(delaySec, function()
                timer = nil
                fn(unpack(args))
            end)
        else
            fn(unpack(args))
        end
    end
end

function Util.SortedKeys(tbl)
    local keys = {}
    for k in pairs(tbl or {}) do
        keys[#keys + 1] = k
    end
    table.sort(keys)
    return keys
end

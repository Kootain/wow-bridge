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

function Util.SafeVal(val, fallback)
    if val == nil or Util.IsSecret(val) then
        return fallback
    end
    return val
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

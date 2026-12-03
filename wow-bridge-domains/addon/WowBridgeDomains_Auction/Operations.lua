local _, NS = ...

-- One native request lane, shared by independently mounted read and trade capabilities.
-- Neither a queued write nor a finished snapshot buffer owns a native read slot.
local Operations = { nextAt = 0 }
NS.Operations = Operations

local MIN_INTERVAL = 1.0

function Operations:Throttled()
    local api = C_AuctionHouse
    if not api then return true end
    local ready = api.IsThrottledMessageSystemReady
    return ready ~= nil and not WowDomains.Util.SafeBool(ready)
end

function Operations:Defer(seconds)
    self.nextAt = math.max(self.nextAt, GetTime() + seconds)
end

function Operations:HasRead()
    return self.readOwner ~= nil
end

function Operations:HasTrade()
    return self.tradeOwner ~= nil
end

function Operations:CanRead()
    return not self:HasRead() and not self:HasTrade()
        and GetTime() >= self.nextAt and not self:Throttled()
end

function Operations:SendRead(owner, fn, ...)
    if owner == nil or not self:CanRead() then return false end
    self.readOwner = owner
    self:Defer(MIN_INTERVAL)
    local ok, result = pcall(fn, ...)
    if not ok or WowDomains.Util.SafeVal(result) == false then self:ReleaseRead(owner) end
    return true, ok, result
end

function Operations:ReleaseRead(owner)
    if self.readOwner == owner then self.readOwner = nil end
end

function Operations:HoldTrade(owner)
    if owner == nil or (self.tradeOwner and self.tradeOwner ~= owner) then return false end
    self.tradeOwner = owner
    return true
end

function Operations:ReleaseTrade(owner)
    if self.tradeOwner == owner then self.tradeOwner = nil end
end

function Operations:CanTrade(owner, continuation)
    if self:HasRead() or (self.tradeOwner and self.tradeOwner ~= owner) then return false end
    -- Confirming or releasing an already-held quote is part of the same transaction.
    if continuation then return owner ~= nil and self.tradeOwner == owner end
    return GetTime() >= self.nextAt and not self:Throttled()
end

function Operations:SendTrade(owner, continuation, fn, ...)
    if owner == nil or self.tradeOwner ~= owner or not self:CanTrade(owner, continuation) then return false end
    self:Defer(MIN_INTERVAL)
    local ok, result = pcall(fn, ...)
    return true, ok, result
end

function Operations:Status()
    return {
        version = 1,
        minimum_interval_ms = MIN_INTERVAL * 1000,
        wait_ms = math.ceil(math.max(0, self.nextAt - GetTime()) * 1000),
        read_in_flight = self:HasRead(),
        trade_pending = self:HasTrade(),
        throttled = self:Throttled(),
    }
end

local _, NS = ...

local Read = {}
NS.Read = Read
Read.__index = Read

local Job = {}
Job.__index = Job

local MAX_QUEUE_PACKETS = 64
local EVENTS = {
    "AUCTION_HOUSE_SHOW", "AUCTION_HOUSE_CLOSED",
    "AUCTION_HOUSE_THROTTLED_MESSAGE_DROPPED", "AUCTION_HOUSE_THROTTLED_SYSTEM_READY",
    "AUCTION_HOUSE_THROTTLED_MESSAGE_RESPONSE_RECEIVED",
    "REPLICATE_ITEM_LIST_UPDATE",
    "COMMODITY_SEARCH_RESULTS_UPDATED", "COMMODITY_SEARCH_RESULTS_ADDED",
    "ITEM_SEARCH_RESULTS_UPDATED", "ITEM_SEARCH_RESULTS_ADDED",
    "AUCTION_HOUSE_BROWSE_RESULTS_UPDATED", "AUCTION_HOUSE_BROWSE_RESULTS_ADDED",
    "AUCTION_HOUSE_BROWSE_FAILURE", "OWNED_AUCTIONS_UPDATED", "BIDS_UPDATED", "BID_ADDED",
    "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", "CHAT_MSG_SYSTEM", "UI_ERROR_MESSAGE",
}

local function auctionReady()
    local api = C_AuctionHouse
    if not api then return false end
    if not api.IsThrottledMessageSystemReady then return true end
    return WowDomains.Util.SafeBool(api.IsThrottledMessageSystemReady)
end

local function outboundBusy()
    return WowBridge:GetStats().queuePackets > MAX_QUEUE_PACKETS
end

function Read:Ready()
    return self.open and not NS.Trade.IsBusy() and GetTime() >= self.nextSendAt and auctionReady()
end

function Read:MarkSent(now)
    self.nextSendAt = now + 1
end

function Read:Busy()
    return self.job ~= nil or NS.Trade.IsBusy()
end

function Read:Lifecycle(kind, reason)
    self.app:Emit("ah.lifecycle", { kind = kind, reason = reason, server_ts = GetServerTime() })
end

function Job:Active()
    return self.read.job == self
end

function Job:Touch()
    self.deadline = GetTime() + (self.timeout or 8)
end

function Job:Send(fn, ...)
    if not self:Active() then return end
    if type(fn) ~= "function" then
        self:Fail("UNREADABLE:api_unavailable")
        return
    end
    self.pending = { fn = fn, args = { ... }, n = select("#", ...) }
    self:Touch()
end

function Job:Yield(value)
    if not self:Active() then return false end
    if self.output or outboundBusy() then
        self.output = self.output or { cursor = 1 }
        self.output[#self.output + 1] = value
    else
        self.ctx:Yield(value)
    end
    self:Touch()
    return true
end

function Job:Finish(value)
    if not self:Active() then return end
    if self.output then
        self.final = { value = value }
        return
    end
    self.ctx:Finish(value)
    self.read:EndJob(self)
end

function Job:FlushOutput()
    if outboundBusy() then return end
    local output = self.output
    self.ctx:Yield(output[output.cursor])
    output[output.cursor] = false -- Keep the array dense while releasing the sent batch.
    output.cursor = output.cursor + 1
    self:Touch()
    if output.cursor > #output then
        self.output = nil
        if self.final then self:Finish(self.final.value) end
    end
end

function Job:Fail(reason)
    if not self:Active() then return end
    self.read:EndJob(self)
    self.ctx:Fail(reason)
end

local function run(job, fn, ...)
    local ok, err = pcall(fn, job, ...)
    if not ok then
        WowDomains.Util.Print("auction.read: " .. tostring(err))
        job:Fail("FAILED:auction_api")
    end
end

function Read:Start(ctx, op, job)
    if not self.open then return ctx:Fail("UNREADABLE:ah_closed") end
    if not C_AuctionHouse then return ctx:Fail("UNREADABLE:api_unavailable") end
    if self:Busy() then return ctx:Fail("BUSY") end

    setmetatable(job, Job)
    job.read, job.ctx, job.op = self, ctx, op
    self.job = job
    job:Touch()
    self.scheduler:Pause(op == 1 and "dump" or "query")
end

function Read:EndJob(job)
    self.job = nil
    if job.boosted then
        self.releaseBoostAt = GetTime() + 10
    end
    if self.open then self.scheduler:Resume() end
end

function Read:UpdateJob(now)
    local job = self.job
    if not job then return end
    if now >= job.deadline then
        if job.sent then self.nextSendAt = math.max(self.nextSendAt, now + 1.05) end
        local reason = job.timeoutReason or "TIMEOUT:auction_response"
        if job.output or job.waitingForTransport or (job.op == 1 and job.pending and outboundBusy()) then
            reason = "TIMEOUT:transport_queue"
        elseif job.pending then
            reason = "BUSY:throttled"
        end
        job:Fail(reason)
        return
    end
    if not job.started then
        if self.scheduler:InFlight() then return end
        if job.boost then
            job.boosted = self.releaseBoostAt ~= nil or WowDomains.BoostDomainTier("auction", "XL")
            self.releaseBoostAt = nil
        end
        job.started = true
        run(job, job.start)
    end
    if not job:Active() then return end
    if job.output then
        run(job, job.FlushOutput)
        return
    end
    if job.pending and self:Ready() and not outboundBusy() then
        local request = job.pending
        job.pending = nil
        job.sent = true
        job:Touch()
        self:MarkSent(now)
        run(job, function()
            if request.fn(unpack(request.args, 1, request.n)) == false then
                job:Fail("REJECTED:auction_request")
            end
        end)
    end
    if job:Active() and job.update then run(job, job.update) end
end

function Read:OwnedCount()
    if not self.open then return 0 end
    local count = WowDomains.Util.SafeNum(C_AuctionHouse and C_AuctionHouse.GetNumOwnedAuctions)
    return math.max(0, count)
end

local function itemNamePattern(format)
    if type(format) ~= "string" then return nil end
    local first, last = format:find("%%s")
    if not first then first, last = format:find("%%1%$s") end
    if not first then return nil end
    local function literal(s)
        return (s:gsub("(%W)", "%%%1"))
    end
    return "^" .. literal(format:sub(1, first - 1)) .. "(.+)" .. literal(format:sub(last + 1)) .. "$"
end

function Read:PublishNotice(event, notice, item, auctionID)
    local name = item:match("|h%[(.-)%]|h") or item
    auctionID = WowDomains.Util.SafeVal(auctionID)
    if type(auctionID) ~= "number" then auctionID = nil end
    local previous = self.lastNotice
    local now = GetTime()
    if previous and previous.notice == notice and previous.name == name and previous.event ~= event
        and now - previous.time < 0.5 and (not auctionID or not previous.auctionID or auctionID == previous.auctionID) then
        return
    end
    self.lastNotice = { event = event, notice = notice, name = name, auctionID = auctionID, time = now }
    self.app:Emit(notice.topic, {
        kind = notice.kind,
        item_name = name,
        item_id = tonumber(item:match("|Hitem:(%d+)")),
        auction_id = auctionID,
    })
end

function Read:Notice(event, message, auctionID, notification)
    if WowDomains.Util.IsSecret(message) or type(message) ~= "string" or message == "" then return end
    local native = self.nativeNotices[WowDomains.Util.SafeVal(notification)]
    if native then
        -- The native notification argument is the item, which Blizzard inserts into the localized sentence.
        local item = native.pattern and message:match(native.pattern) or message
        return self:PublishNotice(event, native, item, auctionID)
    end
    for _, notice in ipairs(self.notices) do
        local item = message:match(notice.pattern)
        if item then return self:PublishNotice(event, notice, item, auctionID) end
    end
end

function Read:OnEvent(event, ...)
    if event == "AUCTION_HOUSE_SHOW" then
        self.open = true
        self.owned = self:OwnedCount()
        self.throttled = not auctionReady()
        if not NS.Trade.IsBusy() then self.scheduler:Resume() end
        self:Lifecycle("opened")
    elseif event == "AUCTION_HOUSE_CLOSED" then
        self.open, self.owned, self.throttled = false, 0, false
        self.scheduler:Pause("ah_closed")
        if self.job then self.job:Fail("UNREADABLE:ah_closed") end
        self:Lifecycle("closed")
    elseif event == "CHAT_MSG_SYSTEM" then
        local message = ...
        self:Notice(event, message)
    elseif event == "UI_ERROR_MESSAGE" then
        local _, message = ...
        self:Notice(event, message)
    elseif event == "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION" then
        local notification, text, auctionID = ...
        self:Notice(event, text, auctionID, notification)
    elseif self.open then
        if event == "OWNED_AUCTIONS_UPDATED" then self.owned = self:OwnedCount() end
        self.scheduler:Event(event, ...)
        local job = self.job
        if job and job.sent and not job.pending and not job.final then
            local handler = job.events and job.events[event]
            if handler then
                run(job, handler, ...)
            elseif event == "AUCTION_HOUSE_THROTTLED_MESSAGE_DROPPED" and not job.update then
                job:Fail("BUSY:auction_request_dropped")
            end
        end
    end
end

function Read:Update()
    local now = GetTime()
    if self.open or self.scheduler:InFlight() then self.scheduler:Update() end
    if self.open then
        self:UpdateJob(now)
        if now >= self.statusAt then
            self.throttled = not auctionReady()
            self.statusAt = now + 0.1
        end
    end
    if self.releaseBoostAt and (now >= self.releaseBoostAt or WowBridge:GetStats().queuePackets == 0) then
        self.releaseBoostAt = nil
        WowDomains.ReleaseDomainBoost("auction")
    end
end

function Read.Mount(app)
    local read = setmetatable({
        app = app,
        open = AuctionHouseFrame and AuctionHouseFrame:IsShown() or false,
        nextSendAt = 0,
        statusAt = 0,
        notices = {},
        nativeNotices = {},
    }, Read)
    Read.active = read
    read.owned = read:OwnedCount()
    read.throttled = read.open and not auctionReady()
    local function registerNotice(format, topic, kind, notification)
        local notice = { pattern = itemNamePattern(format), topic = topic, kind = kind }
        if notice.pattern then read.notices[#read.notices + 1] = notice end
        if notification ~= nil then read.nativeNotices[notification] = notice end
    end
    local notification = Enum and Enum.AuctionHouseNotification or {}
    registerNotice(ERR_AUCTION_SOLD_S, "sold", nil, notification.AuctionSold)
    registerNotice(ERR_AUCTION_OUTBID_S, "outbid", "outbid", notification.AuctionOutbid)
    registerNotice(ERR_AUCTION_EXPIRED_S, "outbid", "expired", notification.AuctionExpired)

    read.scheduler = NS.Scheduler.Install(read)
    NS.Replicate.Install(read)
    NS.Queries.Install(read)
    app:State("status", function()
        local watching, paused, cycle, cursor, round = read.scheduler:Snapshot()
        local cooldown = NS.Replicate.Cooldown()
        local busyOp = read.job and read.job.op or (NS.Trade.IsBusy() and 4 or 0)
        local flags = (read.open and 1 or 0) + (busyOp ~= 0 and 2 or 0) + (read.throttled and 4 or 0)
            + (watching and 8 or 0) + (paused and 16 or 0)
            + (C_AuctionHouse and C_AuctionHouse.ReplicateItems and cooldown == 0 and 32 or 0)
        local phase, processed, total = NS.Replicate.Progress(read.job)
        return { flags, read.owned, cooldown, cycle, cursor, round, busyOp, phase, processed, total }
    end)

    local frame = CreateFrame("Frame")
    for _, event in ipairs(EVENTS) do
        -- Older client flavors can lack events from the modern AH API.
        pcall(frame.RegisterEvent, frame, event)
    end
    frame:SetScript("OnEvent", function(_, event, ...) read:OnEvent(event, ...) end)
    frame:SetScript("OnUpdate", function() read:Update() end)
    return function()
        frame:UnregisterAllEvents()
        frame:SetScript("OnEvent", nil)
        frame:SetScript("OnUpdate", nil)
        read.open = false
        if read.job then read.job:Fail("UNREADABLE:capability_stopped") end
        read.scheduler:Cleanup()
        if read.releaseBoostAt then WowDomains.ReleaseDomainBoost("auction") end
        Read.active = nil
    end
end

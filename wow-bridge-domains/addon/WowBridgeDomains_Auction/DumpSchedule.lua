local _, NS = ...

local Schedule = {}
NS.DumpSchedule = Schedule

local INTERVAL = 15 * 60 + 30
local RETRY_DELAY = 5
local TOPIC = "dump.scheduled"
local nextAttemptAt, runSequence = 0, 0
local revision = 0

local function configuration()
    local db = _G.WowDomainsDB
    return type(db) == "table" and type(db.auctionDumpSchedule) == "table" and db.auctionDumpSchedule or nil
end

local function save(config)
    if type(_G.WowDomainsDB) ~= "table" then _G.WowDomainsDB = {} end
    _G.WowDomainsDB.auctionDumpSchedule = config
end

local function ownerFrom(params)
    local owner = type(params) == "table" and params.owner
    if type(owner) == "string" and #owner > 0 and #owner <= 512 and not owner:find("[%c/]") then
        return owner
    end
end

function Schedule.Status(read)
    local config = configuration()
    local running = read.dump and read.dump.scheduled and read.dump.dispatched == true or false
    return {
        owner = config and config.owner,
        enabled = config and config.enabled == true or false,
        mode = config and config.mode or "aggregate",
        running = running,
        finishing_in_flight = running and not (config and config.enabled),
        interval_seconds = INTERVAL,
        revision = revision,
        next_due_at = config and config.enabled and config.next_due_at or nil,
        last_dump_at = config and config.last_dump_at,
        last_error = config and config.last_error,
    }
end

local function advanceRevision(config)
    revision = math.max(revision + 1, math.floor(GetTime() * 1000))
    config.revision = revision
end

local function source(read)
    local market = read.marketHouse
    if market ~= "alliance" and market ~= "horde" and market ~= "neutral" then return end
    local realm = WowDomains.Util.SafeStr(GetRealmName)
    if realm == "" then realm = WowDomains.Util.SafeStr(GetNormalizedRealmName) end
    local character = WowDomains.Util.SafeUnitName and WowDomains.Util.SafeUnitName("player")
        or WowDomains.Util.SafeStr(UnitName, "player")
    if realm == "" or character == "" then return end
    return { market_house = market, realm = realm, character = character }
end

local function newRun(read, config)
    runSequence = runSequence + 1
    local runID = ("%d-%d-%d"):format(GetServerTime(), math.floor(GetTime() * 1000), runSequence)
    local run = { owner = config.owner, mode = config.mode, sequence = 0 }

    function run:Publish(kind, frame)
        frame.kind, frame.run_id, frame.owner, frame.sequence = kind, runID, self.owner, self.sequence
        local queued = read.app:Stream(TOPIC, frame, { mode = "ordered", priority = "normal" })
        if queued then self.sequence = self.sequence + 1 end
        return queued == true
    end

    function run:CaptureMarket()
        -- Selection is bound to the native request, which may dispatch later than creation.
        self.market = source(read)
        return self.market ~= nil
    end

    function run:Dispatched(startedAt, sentAt)
        config.next_due_at = sentAt + INTERVAL
        config.last_error = nil
        nextAttemptAt = startedAt + INTERVAL
    end

    function run:Announce()
        if self.sequence > 0 then return true end
        return self:Publish("start", {
            mode = self.mode, realm = self.market.realm, character = self.market.character,
            market_house = self.market.market_house,
        })
    end

    function run:Yield(rows)
        return self:Announce() and self:Publish("rows", { rows = rows })
    end

    function run:Finish(summary)
        if not self:Announce() or not self:Publish("finish", { summary = summary }) then return false end
        config.last_dump_at = summary.replicated_at
        return true
    end

    function run:Fail(reason)
        if reason == "REJECTED:schedule_stopped" then return end
        config.last_error = reason
        nextAttemptAt = math.max(nextAttemptAt, GetTime() + RETRY_DELAY)
        self:Publish("error", { error = reason })
    end

    return run
end

function Schedule.Tick(read, now)
    local config = configuration()
    if not config or not config.enabled or not ownerFrom(config) or now < nextAttemptAt then return end
    if not read.open or read.dump or read.job or NS.Operations:HasTrade() then return end
    if (type(config.next_due_at) == "number" and config.next_due_at > GetServerTime()) or NS.Replicate.Cooldown() > 0 then return end
    if not source(read) then return end

    local run = newRun(read, config)
    NS.Replicate.Start(read, {
        mode = run.mode, exclude_zero_buyout = run.mode ~= "raw", include_details = run.mode == "raw",
    }, run, run)
end

function Schedule.Install(read)
    local saved = configuration()
    local savedRevision = saved and saved.revision
    revision = math.max(revision, 1, math.floor(GetTime() * 1000), type(savedRevision) == "number" and savedRevision or 0)
    read.app:HandleQuery("dump.schedule.status", function() return Schedule.Status(read) end)
    read.app:HandleCall("dump.schedule.start", function(params)
        local owner = ownerFrom(params)
        if not owner or (params.mode ~= "aggregate" and params.mode ~= "raw") then
            return { error = "invalid_schedule" }, "BAD_PARAMS"
        end
        local config = configuration()
        if config and config.enabled and config.owner ~= owner then
            return { error = "schedule_owner" }, "BUSY"
        end
        local changed = not config or config.owner ~= owner or config.enabled ~= true or config.mode ~= params.mode
        if not config or config.owner ~= owner then
            config = { owner = owner, next_due_at = GetServerTime() }
            save(config)
            nextAttemptAt = 0
        end
        config.enabled, config.mode = true, params.mode
        if changed then advanceRevision(config) end
        return Schedule.Status(read)
    end)
    read.app:HandleCall("dump.schedule.stop", function(params)
        local owner = ownerFrom(params)
        if not owner then return { error = "invalid_schedule" }, "BAD_PARAMS" end
        local config = configuration()
        if config and config.enabled and config.owner ~= owner then
            return { error = "schedule_owner" }, "BUSY"
        end
        if config and config.owner == owner and config.enabled then
            config.enabled = false
            advanceRevision(config)
        end
        local job = read.dump
        if job and job.scheduled and job.scheduled.owner == owner and not job.dispatched then
            job:Fail("REJECTED:schedule_stopped")
        end
        return Schedule.Status(read)
    end)
end

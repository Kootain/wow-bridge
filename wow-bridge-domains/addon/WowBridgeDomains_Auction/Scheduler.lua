-- Weighted read-only polling of caller-selected AH item keys.
local _, NS = ...

local Scheduler = {}
Scheduler.__index = Scheduler
NS.Scheduler = Scheduler

local QUERY_TIMEOUT = 4.5
local RESPONSE_GRACE = 0.4
local MAX_BACKOFF_INTERVAL = 4
local BACKOFF_FACTOR = 1.45
local RECOVERY_FACTOR = 0.88
local RECOVERY_RESPONSES = 6
local MAX_QUEUE_PACKETS = 64
local COUNTDOWN_TOLERANCE = 3.5
local sortOrder = Enum and Enum.AuctionHouseSortOrder
local COMMODITY_SORTS = { { sortOrder = sortOrder and sortOrder.Price or 0, reverseSort = false } }
local ITEM_SORTS = { { sortOrder = sortOrder and sortOrder.Buyout or 4, reverseSort = false } }

local function integer(value, default, minimum, maximum)
    if value == nil then return default end
    if type(value) == "number" and value >= minimum and value <= maximum and value % 1 == 0 then
        return value
    end
end

local function normalizeItem(item)
    if type(item) ~= "table" then return end
    if item[1] ~= nil then
        local kind = item[3]
        if kind == 0 then kind = "commodity" end
        if kind == 1 then kind = "item" end
        item = {
            item_id = item[1],
            weight = item[2],
            kind = kind,
            top_n = item[4],
            item_level = item[5],
            item_suffix = item[6],
            battle_pet_species_id = item[7],
        }
    end
    local itemID = integer(item.item_id, nil, 1, 2147483647)
    local level = integer(item.item_level, 0, 0, 2147483647)
    local suffix = integer(item.item_suffix, 0, -2147483648, 2147483647)
    local species = integer(item.battle_pet_species_id, 0, 0, 2147483647)
    local weight = integer(item.weight, 1, 1, 5)
    local top = integer(item.top_n, 20, 1, 100)
    local kind = item.kind
    if kind == nil then kind = "commodity" end
    if not (itemID and level and suffix and species and weight and top)
        or (kind ~= "commodity" and kind ~= "item") then
        return
    end
    return {
        item_id = itemID,
        item_level = level,
        item_suffix = suffix,
        battle_pet_species_id = species,
        weight = weight,
        kind = kind,
        top_n = top,
    }, {
        itemID = itemID,
        itemLevel = level,
        itemSuffix = suffix,
        battlePetSpeciesID = species,
    }
end

local function sameKey(left, right)
    return type(right) == "table" and left.itemID == right.itemID
        and left.itemLevel == (right.itemLevel or 0) and left.itemSuffix == (right.itemSuffix or 0)
        and left.battlePetSpeciesID == (right.battlePetSpeciesID or 0)
end

local function normalize(params)
    if type(params) ~= "table" or type(params.items) ~= "table" then return end
    local size = #params.items
    local interval = integer(params.interval_ms, 1050, 1000, 2147483647)
    local heartbeat = integer(params.heartbeat_ms, 10000, 1, 2147483647)
    if size < 1 or size > 64 or not interval or not heartbeat
        or (params.diff_only ~= nil and type(params.diff_only) ~= "boolean")
        or (params.include_details ~= nil and type(params.include_details) ~= "boolean") then
        return
    end
    for index in pairs(params.items) do
        if type(index) ~= "number" or index % 1 ~= 0 or index < 1 or index > size then return end
    end
    local items, keys, seen = {}, {}, {}
    for index = 1, size do
        local item, key = normalizeItem(params.items[index])
        if not item or seen[item.item_id] then return end
        seen[item.item_id] = true
        items[index] = item
        keys[index] = key
    end
    return {
        items = items,
        keys = keys,
        interval = interval,
        heartbeat = heartbeat,
        diffOnly = params.diff_only == true,
        includeDetails = params.include_details == true,
    }
end

local function spreadCycle(items, total)
    local ranked = {}
    for index = 1, #items do ranked[index] = index end
    table.sort(ranked, function(a, b)
        if items[a].weight == items[b].weight then return a < b end
        return items[a].weight > items[b].weight
    end)
    if items[ranked[1]].weight * 2 > total then return end

    -- When the heaviest entry fits in half the cycle, laying blocks in odd
    -- slots then even slots is enough to keep equal indices apart in the ring.
    local schedule, position = {}, 1
    for _, index in ipairs(ranked) do
        for _ = 1, items[index].weight do
            schedule[position] = index
            position = position + 2
            if position > total then position = 2 end
        end
    end
    return schedule
end

local function buildSchedule(items)
    local total = 0
    local current, schedule = {}, {}
    for index, item in ipairs(items) do
        total = total + item.weight
        current[index] = 0
    end
    for step = 1, total do
        local previous = schedule[step - 1]
        local best = 1
        for index, item in ipairs(items) do
            current[index] = current[index] + item.weight
        end
        for index = 2, #items do
            local differs = index ~= previous
            local bestDiffers = best ~= previous
            if current[index] > current[best] or (current[index] == current[best]
                and ((differs and not bestDiffers)
                    or (differs == bestDiffers and items[index].weight > items[best].weight))) then
                best = index
            end
        end
        schedule[step] = best
        current[best] = current[best] - total
    end
    for step = 1, total do
        if schedule[step] == schedule[step % total + 1] then
            return spreadCycle(items, total) or schedule
        end
    end
    return schedule
end

local function canRead(api, kind)
    if kind == "commodity" then
        return api.GetNumCommoditySearchResults and api.GetCommoditySearchResultInfo
    end
    return api.GetNumItemSearchResults and api.GetItemSearchResultInfo
end

local function commodityDepth(itemID, top, includeDetails)
    local api = C_AuctionHouse
    local count = api.GetNumCommoditySearchResults(itemID) or 0
    local total = api.GetCommoditySearchResultsQuantity and api.GetCommoditySearchResultsQuantity(itemID)
    local sum, rows, byPrice = 0, {}, {}
    local details = includeDetails and {} or nil
    local detailOrder = includeDetails and {} or nil
    for index = 1, total and math.min(count, top) or count do
        local entry = api.GetCommoditySearchResultInfo(itemID, index)
        if entry then
            local price, qty = entry.unitPrice or 0, entry.quantity or 0
            sum = sum + qty
            if index <= top then
                local tier = byPrice[price]
                if not tier then
                    tier = { price, 0 }
                    byPrice[price] = tier
                    rows[#rows + 1] = tier
                end
                tier[2] = tier[2] + qty
                if details then
                    local detail = NS.Rows.Commodity(entry)
                    details[#details + 1] = detail
                    detailOrder[detail] = index
                end
            end
        end
    end
    table.sort(rows, function(a, b) return a[1] < b[1] end)
    if details then
        table.sort(details, function(a, b)
            if a[1] == b[1] then return detailOrder[a] < detailOrder[b] end
            return a[1] < b[1]
        end)
    end
    local complete = not api.HasFullCommoditySearchResults or api.HasFullCommoditySearchResults(itemID)
    return math.max(total or 0, sum), complete, rows, details
end

local function itemDepth(key, top, includeDetails)
    local api = C_AuctionHouse
    local count = api.GetNumItemSearchResults(key) or 0
    local total = api.GetItemSearchResultsQuantity and api.GetItemSearchResultsQuantity(key)
    local sum, rows = 0, {}
    local details = includeDetails and {} or nil
    for index = 1, total and math.min(count, top) or count do
        local entry = api.GetItemSearchResultInfo(key, index)
        if entry then
            local qty = entry.quantity or 1
            sum = sum + qty
            if index <= top and (entry.auctionID or 0) > 0 then
                local bid = entry.bidAmount or (not details and entry.minBid) or 0
                rows[#rows + 1] = {
                    entry.auctionID, entry.buyoutAmount or 0, bid,
                    qty, entry.timeLeft or 0, entry.itemKey and entry.itemKey.itemLevel or key.itemLevel,
                }
                if details then details[#rows] = NS.Rows.ItemDetails(entry) end
            end
        end
    end
    local complete = not api.HasFullItemSearchResults or api.HasFullItemSearchResults(key)
    return math.max(total or 0, sum), complete, rows, details
end

local function sameRows(left, right)
    if #left ~= #right then return false end
    for index, row in ipairs(left) do
        for col, value in ipairs(row) do
            if right[index][col] ~= value then return false end
        end
    end
    return true
end

local function sameFields(left, right, timeKey, age)
    for key, value in pairs(left) do
        local previous = right[key]
        if key == timeKey then
            -- Use monotonic elapsed time so normal countdowns don't defeat diff_only.
            if previous == nil or math.abs(value - math.max(0, previous - age)) > COUNTDOWN_TOLERANCE then
                return false
            end
        elseif type(value) == "table" and type(previous) == "table" then
            if not sameFields(value, previous) then return false end
        elseif value ~= previous then
            return false
        end
    end
    for key in pairs(right) do
        if left[key] == nil then return false end
    end
    return true
end

local function sameDetails(left, right, timeKey, age)
    if not left or not right then return left == right end
    if #left ~= #right then return false end
    for index, row in ipairs(left) do
        if not sameFields(row, right[index], timeKey, age) then return false end
    end
    return true
end

function Scheduler:Snapshot()
    return self.config ~= nil, self.paused, #self.schedule, self.cursor, self.round
end

function Scheduler:Status()
    local config = self.config
    return {
        watching = config ~= nil,
        paused = self.paused,
        interval_ms = config and config.interval or 0,
        cycle_len = #self.schedule,
        cursor = self.cursor,
        round = self.round,
        pushed_frames = self.pushed,
        skipped_unchanged = self.skipped,
        dropped_frames = self.dropped,
        diff_only = config and config.diffOnly or false,
        include_details = config and config.includeDetails or false,
        heartbeat_ms = config and config.heartbeat or 0,
        items = config and config.items or {},
    }
end

function Scheduler:Pause(reason)
    if not self.config or self.paused then return end
    self.paused = true
    self.read:Lifecycle("watch_paused", reason)
end

function Scheduler:Resume()
    if not self.config or not self.paused or not self.read.open or self.read:BlocksWatch() then return end
    self.paused = false
    self.read:Lifecycle("watch_resumed")
end

function Scheduler:AuctionOpened()
    self.last = {}
    self.nextAt = GetTime()
    self:Resume()
end

function Scheduler:InFlight()
    return self.inflight ~= nil
end

function Scheduler:ReleaseRequest()
    if not self.inflight then return end
    NS.Operations:ReleaseRead(self.inflight)
    self.inflight = nil
end

function Scheduler:Reset()
    self.config = nil
    self.schedule = {}
    self.last = {}
    self.nextAt = 0
    self.intervalSec = 0
    self.lastSentAt = nil
    self.healthyReplies = 0
    self.cursor = 0
    self.round = 0
    self.pushed = 0
    self.skipped = 0
    self.dropped = 0
    self.misses = 0
    self.paused = false
end

function Scheduler:Cleanup()
    self:Reset()
    self:ReleaseRequest()
end

function Scheduler:Miss(reason, backoff)
    self.misses = self.misses + 1
    if self.misses == 3 then self.read:Lifecycle("watch_timeout", reason) end
    self.healthyReplies = 0
    if backoff then
        local maximum = math.max(self.config.interval / 1000, MAX_BACKOFF_INTERVAL)
        self.intervalSec = math.min(maximum, self.intervalSec * BACKOFF_FACTOR)
        self.nextAt = self.lastSentAt + self.intervalSec
    end
end

function Scheduler:MatchedResponse()
    self.misses = 0
    local baseline = self.config.interval / 1000
    if self.intervalSec <= baseline then return end
    self.healthyReplies = self.healthyReplies + 1
    if self.healthyReplies >= RECOVERY_RESPONSES then
        self.intervalSec = math.max(baseline, self.intervalSec * RECOVERY_FACTOR)
        self.nextAt = self.lastSentAt + self.intervalSec
        self.healthyReplies = 0
    end
end

function Scheduler:Update()
    local now = GetTime()
    local inflight = self.inflight
    if inflight then
        local sameSession = inflight.auctionSession == self.read.auctionSession
        local hintExpired = sameSession and inflight.responseHintAt and now - inflight.responseHintAt >= RESPONSE_GRACE
        if not hintExpired and now < inflight.deadline then return end
        self:ReleaseRequest()
        if sameSession and not hintExpired and inflight.config == self.config and self.read.open then
            self:Miss("result_timeout", true)
        end
    end

    local config = self.config
    if not config or self.paused or not self.read.open or now < self.nextAt
        or not self.read:CanWatch() then
        return
    end

    local cursor, round = self.cursor, self.round
    local index = self.schedule[cursor]
    local key = config.keys[index]
    local kind = config.items[index].kind
    local inflight = {
        config = config, index = index, round = round, deadline = now + QUERY_TIMEOUT,
        auctionSession = self.read.auctionSession, marketHouse = self.read.marketHouse,
    }
    local started, ok, accepted = NS.Operations:SendRead(inflight, function()
        self.lastSentAt = now
        self.nextAt = now + self.intervalSec
        self.inflight = inflight
        self.cursor = cursor % #self.schedule + 1
        if self.cursor == 1 then self.round = round + 1 end
        return C_AuctionHouse.SendSearchQuery(key, kind == "item" and ITEM_SORTS or COMMODITY_SORTS, false)
    end)
    if started and (not ok or WowDomains.Util.SafeVal(accepted) == false) and self.inflight == inflight then
        self:ReleaseRequest()
        self.cursor, self.round = cursor, round
        self:Miss("query_failed", true)
    end
end

function Scheduler:Event(event, value)
    if event == "AUCTION_HOUSE_THROTTLED_SYSTEM_READY" then
        self:Update()
        return
    end

    local inflight = self.inflight
    if not inflight then return end
    local config = inflight.config
    local sameSession = inflight.auctionSession == self.read.auctionSession
    if event == "AUCTION_HOUSE_THROTTLED_MESSAGE_RESPONSE_RECEIVED" then
        if sameSession then inflight.responseHintAt = inflight.responseHintAt or GetTime() end
        return
    elseif event == "AUCTION_HOUSE_THROTTLED_MESSAGE_DROPPED" then
        if sameSession then
            self:ReleaseRequest()
            if config == self.config and self.read.open then self:Miss("throttled_message_dropped", true) end
        end
        return
    end

    local index = inflight.index
    local key = config.keys[index]
    local commodity = event == "COMMODITY_SEARCH_RESULTS_UPDATED" or event == "COMMODITY_SEARCH_RESULTS_ADDED"
    local isItem = event == "ITEM_SEARCH_RESULTS_UPDATED" or event == "ITEM_SEARCH_RESULTS_ADDED"
    if commodity then
        if key.itemID ~= value or key.itemLevel ~= 0 or key.itemSuffix ~= 0 or key.battlePetSpeciesID ~= 0 then return end
    elseif not isItem or not sameKey(key, value) then
        return
    end

    self:ReleaseRequest()
    if not sameSession or config ~= self.config or not self.read.open then return end
    if WowBridge and WowBridge.GetStats and (WowBridge:GetStats().queuePackets or 0) > MAX_QUEUE_PACKETS then
        self.dropped = self.dropped + 1
        self:MatchedResponse()
        return
    end

    local item = config.items[index]
    local ok, total, complete, rows, details
    if commodity then
        ok, total, complete, rows, details = pcall(commodityDepth, value, item.top_n, config.includeDetails)
    else
        ok, total, complete, rows, details = pcall(itemDepth, value, item.top_n, config.includeDetails)
    end
    if not ok then
        self:Miss("result_unreadable")
        return
    end

    self:MatchedResponse()
    if commodity then
        local bestAsk = rows[1] and rows[1][1]
        self.read.commodityBestAsks[value] = bestAsk and bestAsk > 0 and bestAsk or nil
    end
    -- As in wow-ah, the result event tells us the authoritative market type.
    item.kind = commodity and "commodity" or "item"
    local kind = commodity and 0 or 1
    local now = GetTime()
    local last = self.last[index]
    if config.diffOnly and last and last.kind == kind and last.total == total and last.complete == complete
        and now - last.sentAt < config.heartbeat / 1000 and sameRows(rows, last.rows)
        and sameDetails(details, last.details, commodity and 6 or "time_left_seconds", now - last.sentAt) then
        self.skipped = self.skipped + 1
        return
    end

    local payload = {
        key.itemID, kind, GetServerTime(), inflight.round, total, not not complete, rows, details or {},
        { inflight.marketHouse, inflight.auctionSession },
    }
    local queued = self.read.app:Stream("book.depth", payload, { mode = "ordered", priority = "normal" })
    if queued then
        self.pushed = self.pushed + 1
        if config.diffOnly then
            self.last[index] = {
                kind = kind, total = total, complete = complete, rows = rows, details = details, sentAt = now,
            }
        end
    else
        self.dropped = self.dropped + 1
    end
end

local function start(scheduler, params)
    local config = normalize(params)
    if not config then return { error = "BAD_PARAMS" }, "BAD_PARAMS" end
    local read = scheduler.read
    if not read.open then return { error = "ah_closed" }, "UNREADABLE" end
    local api = C_AuctionHouse
    if not api or not api.SendSearchQuery then return { error = "unsupported_api" }, "UNREADABLE" end
    for _, item in ipairs(config.items) do
        if not canRead(api, item.kind) then return { error = "unsupported_api" }, "UNREADABLE" end
    end

    scheduler:Reset()
    scheduler.config = config
    scheduler.intervalSec = config.interval / 1000
    scheduler.schedule = buildSchedule(config.items)
    scheduler.cursor = 1
    scheduler.round = 1
    scheduler.nextAt = GetTime()
    if read:BlocksWatch() then scheduler:Pause("busy") end
    local preview = {}
    for i, index in ipairs(scheduler.schedule) do preview[i] = config.items[index].item_id end
    return {
        started = true,
        item_count = #config.items,
        cycle_len = #preview,
        est_cycle_sec = #preview * config.interval / 1000,
        schedule_preview = preview,
    }
end

function Scheduler.Install(read)
    local scheduler = setmetatable({ read = read }, Scheduler)
    scheduler:Reset()
    read.app:HandleCall("watch.start", function(params) return start(scheduler, params) end)
    read.app:HandleCall("watch.stop", function()
        scheduler:Reset()
        return { stopped = true }
    end)
    read.app:HandleQuery("watch.status", function() return scheduler:Status() end)
    return scheduler
end

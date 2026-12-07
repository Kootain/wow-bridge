-- Frame-budgeted full AH snapshot over CallStream.
local _, NS = ...

local Replicate = {}
NS.Replicate = Replicate

local COOLDOWN_SECONDS = 15 * 60
local RESPONSE_TIMEOUT = 90
local PROGRESS_TIMEOUT = 20
local MAX_ROWS_PER_FRAME = 600
local MAX_FRAME_MS = 4
local MAX_QUEUE_PACKETS = 64
local MAX_AGGREGATE_BATCH_BYTES = 12 * 1024
local DEPTH_SPREAD = 0.02
local MAX_DEPTH_BUCKETS = 32
local lastDispatch
local calibratedBuyoutPerUnit

function Replicate.Cooldown()
    if lastDispatch then
        return math.max(0, math.ceil(lastDispatch + COOLDOWN_SECONDS - GetTime()))
    end
    local db = _G.WowDomainsDB
    local saved = type(db) == "table" and db.auctionLastReplicateAt
    local now = GetServerTime()
    if type(saved) ~= "number" or type(now) ~= "number" or saved <= 0 or saved > now then return 0 end
    return math.max(0, math.ceil(saved + COOLDOWN_SECONDS - now))
end

function Replicate.Progress(job)
    if not job or job.op ~= 1 then return end
    if not job.dispatched then return 1, 0, 0 end
    if not job.total then return 2, 0, 0 end
    local sending = job.waitingForTransport or job.index >= job.total
    return sending and 4 or 3, job.index, job.total
end

local function option(params, key, default, minimum, maximum)
    local value = params[key]
    if value == nil then return default end
    if type(value) == "number" and value >= minimum and value <= maximum and value % 1 == 0 then
        return value
    end
end

local function optionsFromParams(params)
    if params == nil then params = {} end
    if type(params) ~= "table" then return end
    local mode = params.mode
    if mode == nil then mode = "aggregate" end
    if mode ~= "aggregate" and mode ~= "raw" then return end
    local top = option(params, "top_levels", 5, 0, 20)
    local minQty = option(params, "min_qty", 1, 1, 4294967295)
    local batchSize = option(params, "batch_size", mode == "raw" and 250 or 150, 1, 250)
    if not (top and minQty and batchSize) then return end
    if params.exclude_zero_buyout ~= nil and type(params.exclude_zero_buyout) ~= "boolean" then return end
    if params.exclude_pets ~= nil and type(params.exclude_pets) ~= "boolean" then return end
    if params.include_details ~= nil and type(params.include_details) ~= "boolean" then return end

    local whitelist
    if params.item_ids ~= nil then
        if type(params.item_ids) ~= "table" then return end
        whitelist = {}
        local count = 0
        for index, itemID in pairs(params.item_ids) do
            if type(index) ~= "number" or index % 1 ~= 0 or index < 1 or index > #params.item_ids
                or type(itemID) ~= "number" or itemID % 1 ~= 0 or itemID <= 0 or itemID > 2147483647 then
                return
            end
            whitelist[itemID] = true
            count = count + 1
        end
        if count ~= #params.item_ids then return end
    end
    return {
        raw = mode == "raw",
        top = top,
        minQty = minQty,
        batchSize = batchSize,
        excludeZero = params.exclude_zero_buyout ~= false,
        excludePets = params.exclude_pets == true,
        includeDetails = params.include_details == true,
        whitelist = whitelist,
    }
end

local function replicateRow(index)
    -- Replicate uses zero-based indices, unlike ordinary AH search results.
    local _, _, quantity, _, _, _, _, minBid, _, buyout, _, _, _, owner, ownerFullName, _, itemID =
        C_AuctionHouse.GetReplicateItemInfo(index)
    return itemID, quantity, buyout, minBid, owner, ownerFullName
end

local function calibratePriceConvention(job, frameStart)
    local probe = job.priceProbe
    local processed = 0
    while probe.index < job.total and probe.unit + probe.stack < 12
        and processed < MAX_ROWS_PER_FRAME and debugprofilestop() - frameStart < MAX_FRAME_MS do
        local itemID, quantity, buyout = replicateRow(probe.index)
        local reference = probe.bestAsks[itemID]
        if reference and quantity and quantity > 1 and buyout and buyout > 0 then
            local directRatio = buyout / reference
            local stackRatio = directRatio / quantity
            local directError = math.abs(math.log(math.max(0.0001, directRatio)))
            local stackError = math.abs(math.log(math.max(0.0001, stackRatio)))
            if directError < stackError then
                probe.unit = probe.unit + 1
            else
                probe.stack = probe.stack + 1
            end
        end
        probe.index = probe.index + probe.step
        processed = processed + 1
    end
    if processed > 0 then job:Touch() end
    if probe.index < job.total and probe.unit + probe.stack < 12 then return end
    if probe.unit + probe.stack >= 2 then
        calibratedBuyoutPerUnit = probe.unit >= probe.stack
        if type(_G.WowDomainsDB) ~= "table" then _G.WowDomainsDB = {} end
        _G.WowDomainsDB.auctionReplicateBuyoutPerUnit = calibratedBuyoutPerUnit
    end
    job.buyoutPerUnit = calibratedBuyoutPerUnit ~= false
    job.priceProbe = nil
    return processed
end

local function collect(job, index)
    local itemID, quantity, buyout, minBid, owner, ownerFullName = replicateRow(index)
    local options = job.options
    if not itemID or itemID <= 0 or not quantity or quantity <= 0 or not buyout or buyout < 0
        or (buyout == 0 and options.excludeZero) or (options.excludePets and itemID == 82800)
        or (options.whitelist and not options.whitelist[itemID]) then
        return
    end
    if options.raw then
        if quantity >= options.minQty then
            local row = {
                itemID, quantity, buyout, minBid or 0, C_AuctionHouse.GetReplicateItemTimeLeft(index) or 0,
            }
            if options.includeDetails then
                row[6] = WowDomains.Util.SafeVal(owner, "")
                row[7] = WowDomains.Util.SafeVal(ownerFullName, "")
            end
            job.batch[#job.batch + 1] = row
        end
        return
    end

    local price = math.floor(job.buyoutPerUnit and buyout or (buyout / quantity))
    if price == 0 and options.excludeZero then return end
    local item = job.byID[itemID]
    if not item then
        item = { id = itemID, quantity = 0, auctions = 0, priceQuantity = {} }
        job.byID[itemID] = item
        job.rows[#job.rows + 1] = item
    end
    item.quantity = item.quantity + quantity
    item.auctions = item.auctions + 1
    item.priceQuantity[price] = (item.priceQuantity[price] or 0) + quantity
end

local function depthQ25(prices, quantities, target)
    local depth, covered, index = {}, 0, 1
    while index <= #prices and covered < target and #depth < MAX_DEPTH_BUCKETS do
        local ceiling = math.floor(prices[index] * (1 + DEPTH_SPREAD))
        local quantity, cost = 0, 0
        repeat
            local price = prices[index]
            local atPrice = quantities[price]
            quantity = quantity + atPrice
            cost = cost + price * atPrice
            index = index + 1
        until index > #prices or prices[index] > ceiling
        depth[#depth + 1] = { math.floor(cost / quantity + 0.5), quantity }
        covered = covered + quantity
    end
    return depth
end

local function aggregate(item, top)
    local quantities, prices = item.priceQuantity, {}
    for price in pairs(quantities) do prices[#prices + 1] = price end
    table.sort(prices)

    local target25 = math.ceil(item.quantity * 0.25)
    local target50 = math.ceil(item.quantity * 0.50)
    local tiers, counted, p25, median = {}, 0
    for i, price in ipairs(prices) do
        local quantity = quantities[price]
        if i <= top then tiers[i] = { price, quantity } end
        counted = counted + quantity
        if not p25 and counted >= target25 then p25 = price end
        if not median and counted >= target50 then median = price end
        if median and i >= top then break end
    end
    local minimum = prices[1]
    return { item.id, minimum, item.quantity, item.auctions, tiers,
        p25, median, quantities[minimum], depthQ25(prices, quantities, target25) }
end

local function finish(job)
    job:Finish({
        raw_count = job.total,
        item_count = job.outputCount,
        elapsed_ms = math.floor((GetTime() - job.startedAt) * 1000),
        replicated_at = job.replicatedAt,
    })
end

local function currentQueuePackets()
    return WowBridge and WowBridge.GetStats and (WowBridge:GetStats().queuePackets or 0) or 0
end

local function queuedTooMuch()
    return currentQueuePackets() > MAX_QUEUE_PACKETS
end

local function update(job)
    if not job.total then return end
    local options = job.options
    local collecting = job.index < job.total
    local qPackets = currentQueuePackets()
    job.waitingForTransport = (options.raw or not collecting) and qPackets > MAX_QUEUE_PACKETS
    if job.waitingForTransport then
        if job.lastWaitQueuePackets and qPackets < job.lastWaitQueuePackets then
            job:Touch()
        end
        job.lastWaitQueuePackets = qPackets
        return
    end
    job.lastWaitQueuePackets = nil

    local frameStart = debugprofilestop()
    local processed = 0
    if job.priceProbe then
        processed = calibratePriceConvention(job, frameStart)
        if not processed then return end
    end
    if collecting then
        while job.index < job.total and #job.batch < options.batchSize
            and processed < MAX_ROWS_PER_FRAME and debugprofilestop() - frameStart < MAX_FRAME_MS do
            collect(job, job.index)
            job.index = job.index + 1
            processed = processed + 1
        end
        if job.index >= job.total then job.byID = nil end
    elseif not options.raw then
        while job.outputIndex <= #job.rows and #job.batch < options.batchSize
            and job.batchBytes < MAX_AGGREGATE_BATCH_BYTES
            and processed < MAX_ROWS_PER_FRAME and debugprofilestop() - frameStart < MAX_FRAME_MS do
            local item = job.rows[job.outputIndex]
            if item.quantity >= options.minQty then
                local row = aggregate(item, options.top)
                job.batch[#job.batch + 1] = row
                -- Upper bound for MiniPack arrays and numeric fields. Keep wide depth batches fragmentable.
                job.batchBytes = job.batchBytes + 72 + 20 * (#row[5] + #row[9])
            end
            job.rows[job.outputIndex] = false
            job.outputIndex = job.outputIndex + 1
            processed = processed + 1
        end
    end
    if processed > 0 then job:Touch() end

    local done = job.index >= job.total and (options.raw or job.outputIndex > #job.rows)
    if #job.batch >= options.batchSize or job.batchBytes >= MAX_AGGREGATE_BATCH_BYTES or (done and #job.batch > 0) then
        job.outputCount = job.outputCount + #job.batch
        if not job:Yield(job.batch) then return end
        job.batch = {}
        job.batchBytes = 0
        -- Keep the final summary on a separate frame from the last data batch.
        return
    end
    if done then finish(job) end
end

local function onReplicate(job)
    if not job.dispatched or job.total then return end
    job.total = C_AuctionHouse.GetNumReplicateItems()
    job.replicatedAt = GetServerTime()
    if not job.options.raw then
        if calibratedBuyoutPerUnit == nil then
            local db = _G.WowDomainsDB
            if type(db) == "table" and type(db.auctionReplicateBuyoutPerUnit) == "boolean" then
                calibratedBuyoutPerUnit = db.auctionReplicateBuyoutPerUnit
            end
        end
        job.buyoutPerUnit = calibratedBuyoutPerUnit ~= false
        local livePrices = job.read.commodityBestAsks
        if calibratedBuyoutPerUnit == nil and job.total > 0 and next(livePrices) then
            local bestAsks = {}
            for itemID, price in pairs(livePrices) do bestAsks[itemID] = price end
            job.priceProbe = { bestAsks = bestAsks, index = 0, unit = 0, stack = 0,
                step = math.max(1, math.floor(job.total / math.min(job.total, 8000))) }
        end
    end
    job.timeout = PROGRESS_TIMEOUT
    job.timeoutReason = "TIMEOUT:replicate_processing"
    job:ReleaseRequest()
    job:Touch()
end

function Replicate.Start(read, params, ctx, scheduled)
    local options = optionsFromParams(params)
    if not options then return ctx:Fail("BAD_PARAMS") end
    if not read.open then return ctx:Fail("UNREADABLE:ah_closed") end
    if not C_AuctionHouse or not C_AuctionHouse.ReplicateItems or not C_AuctionHouse.GetNumReplicateItems
        or not C_AuctionHouse.GetReplicateItemInfo or (options.raw and not C_AuctionHouse.GetReplicateItemTimeLeft) then
        return ctx:Fail("UNREADABLE:unsupported_api")
    end
    local cooldown = Replicate.Cooldown()
    if cooldown > 0 then return ctx:Fail("REJECTED:replicate_cooldown:" .. cooldown) end

    return read:Start(ctx, 1, {
        options = options,
        scheduled = scheduled,
        boost = true,
        timeout = PROGRESS_TIMEOUT,
        timeoutReason = "TIMEOUT:replicate_dispatch",
        index = 0,
        outputIndex = 1,
        outputCount = 0,
        byID = {},
        rows = {},
        batch = {},
        batchBytes = 0,
        start = function(job)
            job:Send(function()
                local remaining = Replicate.Cooldown()
                if remaining > 0 then return job:Fail("REJECTED:replicate_cooldown:" .. remaining) end
                if scheduled and not scheduled:CaptureMarket() then
                    return job:Fail("UNREADABLE:market_unknown")
                end
                job.startedAt = GetTime()
                job.dispatched = true
                job.timeout = RESPONSE_TIMEOUT
                job.timeoutReason = "TIMEOUT:replicate_response"
                job:Touch()
                if C_AuctionHouse.ReplicateItems() == false then
                    job.dispatched = false
                    return false
                end
                -- The native API confirms delivery asynchronously. Persist local dispatch across /reload.
                lastDispatch = job.startedAt
                if type(_G.WowDomainsDB) ~= "table" then _G.WowDomainsDB = {} end
                local sentAt = GetServerTime()
                _G.WowDomainsDB.auctionLastReplicateAt = sentAt
                if scheduled then scheduled:Dispatched(job.startedAt, sentAt) end
            end)
        end,
        events = { REPLICATE_ITEM_LIST_UPDATE = onReplicate },
        update = update,
    })
end

function Replicate.Install(read)
    read.app:HandleStreamCall("dump.market", function(params, ctx)
        return Replicate.Start(read, params, ctx)
    end)
end

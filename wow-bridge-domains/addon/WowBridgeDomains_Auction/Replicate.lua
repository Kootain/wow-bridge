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
local lastDispatch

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

-- Keep only the lowest price levels while still counting every matching auction.
-- Once a price leaves this fixed-size array it cannot qualify again.
local function addLevel(levels, limit, price, quantity)
    local highest = levels[limit]
    if limit == 0 or (highest and price > highest[1]) then return end
    for i = 1, math.min(#levels + 1, limit) do
        local level = levels[i]
        if level and level[1] == price then
            level[2] = level[2] + quantity
            return
        end
        if not level or level[1] > price then
            table.insert(levels, i, { price, quantity })
            levels[limit + 1] = nil
            return
        end
    end
end

local function collect(job, index)
    -- Replicate uses zero-based indices, unlike ordinary AH search results.
    local _, _, quantity, _, _, _, _, minBid, _, buyout, _, _, _, owner, ownerFullName, _, itemID =
        C_AuctionHouse.GetReplicateItemInfo(index)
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

    local price = math.floor(buyout / quantity)
    local row = job.byID[itemID]
    if not row then
        row = { itemID, price, 0, 0, {} }
        job.byID[itemID] = row
        job.rows[#job.rows + 1] = row
    end
    row[2] = math.min(row[2], price)
    row[3] = row[3] + quantity
    row[4] = row[4] + 1
    addLevel(row[5], options.top, price, quantity)
end

local function finish(job)
    job:Finish({
        raw_count = job.total,
        item_count = job.outputCount,
        elapsed_ms = math.floor((GetTime() - job.startedAt) * 1000),
        replicated_at = job.replicatedAt,
    })
end

local function queuedTooMuch()
    return WowBridge and WowBridge.GetStats and (WowBridge:GetStats().queuePackets or 0) > MAX_QUEUE_PACKETS
end

local function update(job)
    if not job.total then return end
    local options = job.options
    local collecting = job.index < job.total
    job.waitingForTransport = (options.raw or not collecting) and queuedTooMuch()
    if job.waitingForTransport then return end

    local frameStart = debugprofilestop()
    local processed = 0
    if collecting then
        while job.index < job.total and #job.batch < options.batchSize
            and processed < MAX_ROWS_PER_FRAME and debugprofilestop() - frameStart < MAX_FRAME_MS do
            collect(job, job.index)
            job.index = job.index + 1
            processed = processed + 1
        end
    elseif not options.raw then
        while job.outputIndex <= #job.rows and #job.batch < options.batchSize
            and processed < MAX_ROWS_PER_FRAME and debugprofilestop() - frameStart < MAX_FRAME_MS do
            local row = job.rows[job.outputIndex]
            if row[3] >= options.minQty then
                job.batch[#job.batch + 1] = row
            end
            job.outputIndex = job.outputIndex + 1
            processed = processed + 1
        end
    end
    if processed > 0 then job:Touch() end

    local done = job.index >= job.total and (options.raw or job.outputIndex > #job.rows)
    if #job.batch >= options.batchSize or (done and #job.batch > 0) then
        job.outputCount = job.outputCount + #job.batch
        job:Yield(job.batch)
        job.batch = {}
        -- Keep the final summary on a separate frame from the last data batch.
        return
    end
    if done then finish(job) end
end

local function onReplicate(job)
    if not job.dispatched or job.total then return end
    job.total = C_AuctionHouse.GetNumReplicateItems()
    job.replicatedAt = GetServerTime()
    job.timeout = PROGRESS_TIMEOUT
    job.timeoutReason = "TIMEOUT:replicate_processing"
    job:Touch()
end

function Replicate.Install(read)
    read.app:HandleStreamCall("dump.market", function(params, ctx)
        local options = optionsFromParams(params)
        if not options then return ctx:Fail("BAD_PARAMS") end
        if not read.open then return ctx:Fail("UNREADABLE:ah_closed") end
        if not C_AuctionHouse or not C_AuctionHouse.ReplicateItems or not C_AuctionHouse.GetNumReplicateItems
            or not C_AuctionHouse.GetReplicateItemInfo or (options.raw and not C_AuctionHouse.GetReplicateItemTimeLeft) then
            return ctx:Fail("UNREADABLE:unsupported_api")
        end
        local cooldown = Replicate.Cooldown()
        if cooldown > 0 then return ctx:Fail("REJECTED:replicate_cooldown:" .. cooldown) end

        read:Start(ctx, 1, {
            options = options,
            boost = true,
            timeout = PROGRESS_TIMEOUT,
            timeoutReason = "TIMEOUT:replicate_dispatch",
            index = 0,
            outputIndex = 1,
            outputCount = 0,
            byID = {},
            rows = {},
            batch = {},
            start = function(job)
                job:Send(function()
                    job.startedAt = GetTime()
                    job.dispatched = true
                    job.timeout = RESPONSE_TIMEOUT
                    job.timeoutReason = "TIMEOUT:replicate_response"
                    job:Touch()
                    if C_AuctionHouse.ReplicateItems() == false then return false end
                    -- The native API confirms delivery asynchronously. Persist local dispatch across /reload.
                    lastDispatch = job.startedAt
                    if type(_G.WowDomainsDB) ~= "table" then _G.WowDomainsDB = {} end
                    _G.WowDomainsDB.auctionLastReplicateAt = GetServerTime()
                end)
            end,
            events = { REPLICATE_ITEM_LIST_UPDATE = onReplicate },
            update = update,
        })
    end)
end

-- One-shot auction house reads. Read.lua owns request arbitration and lifecycle.
local _, NS = ...

local Queries = {}
NS.Queries = Queries

local ROWS_PER_BATCH = 50
local MAX_COMMODITY_DETAIL_ROWS = 1000
local MAX_ACTIVE_BIDS = 100

local function integer(value, default, minimum, maximum)
    if value == nil then return default end
    if type(value) == "number" and value >= minimum and value <= maximum and value % 1 == 0 then
        return value
    end
end

local function itemKey(params)
    local id = integer(params.item_id, nil, 1, 2147483647)
    local level = integer(params.item_level, 0, 0, 2147483647)
    local suffix = integer(params.item_suffix, 0, -2147483648, 2147483647)
    local species = integer(params.battle_pet_species_id, 0, 0, 2147483647)
    if id and level and suffix and species then
        return { itemID = id, itemLevel = level, itemSuffix = suffix, battlePetSpeciesID = species }
    end
end

local function keyMatches(expected, actual)
    return type(actual) == "table" and expected.itemID == actual.itemID
        and expected.itemLevel == (actual.itemLevel or 0)
        and expected.itemSuffix == (actual.itemSuffix or 0)
        and expected.battlePetSpeciesID == (actual.battlePetSpeciesID or 0)
end

local function wireItemKey(key)
    return {
        item_id = key.itemID,
        item_level = key.itemLevel or 0,
        item_suffix = key.itemSuffix or 0,
        battle_pet_species_id = key.battlePetSpeciesID or 0,
    }
end

local function sortBy(name)
    local orders = Enum and Enum.AuctionHouseSortOrder
    local order = orders and orders[name]
    return order and { { sortOrder = order, reverseSort = false } } or {}
end

local function hasAPI(ah, ...)
    if not ah then return false end
    for i = 1, select("#", ...) do
        if type(ah[select(i, ...)]) ~= "function" then return false end
    end
    return true
end

local function readCommodity(read, params, ctx)
    local key = itemKey(params)
    local limit = integer(params.max_tiers, 50, 1, 1000)
    local includeDetails = params.include_details
    if not key or not limit or (includeDetails ~= nil and type(includeDetails) ~= "boolean") then
        return ctx:Fail("BAD_PARAMS")
    end
    local ah = C_AuctionHouse
    if not hasAPI(ah, "SendSearchQuery", "GetNumCommoditySearchResults", "GetCommoditySearchResultInfo") then
        return ctx:Fail("UNREADABLE:unsupported")
    end

    local function collect(job, id)
        if id ~= key.itemID then return end
        local count = ah.GetNumCommoditySearchResults(id) or 0
        local total = ah.GetCommoditySearchResultsQuantity and ah.GetCommoditySearchResultsQuantity(id)
        local tiers, visibleTotal = {}, 0
        local details = includeDetails and {}
        local reachedNextPrice, detailsMissing = false, false

        for i = 1, count do
            local row = ah.GetCommoditySearchResultInfo(id, i)
            if row then
                local price, qty = row.unitPrice or 0, row.quantity or 0
                local last = tiers[#tiers]
                visibleTotal = visibleTotal + qty
                if last and last[1] == price then
                    last[2] = last[2] + qty
                elseif #tiers < limit then
                    tiers[#tiers + 1] = { price, qty }
                else
                    reachedNextPrice = true
                    if total then break end
                end
                if details and not reachedNextPrice then
                    if #details < MAX_COMMODITY_DETAIL_ROWS then
                        details[#details + 1] = NS.Rows.Commodity(row)
                    else
                        detailsMissing = true
                    end
                end
            elseif not reachedNextPrice then
                detailsMissing = true
            end
        end

        local full = not ah.HasFullCommoditySearchResults or ah.HasFullCommoditySearchResults(id)
        -- The next page can still contain rows at the last requested price.
        if not full and (not reachedNextPrice or not total) and ah.RequestMoreCommoditySearchResults then
            job:Send(function()
                if ah.RequestMoreCommoditySearchResults(id) and job:Active() then collect(job, id) end
            end)
            return
        end

        local summary = { id, GetServerTime and GetServerTime() or 0, math.max(total or 0, visibleTotal), tiers }
        if details then
            for start = 1, #details, ROWS_PER_BATCH do
                local batch = {}
                for i = start, math.min(start + ROWS_PER_BATCH - 1, #details) do
                    batch[#batch + 1] = details[i]
                end
                if not job:Yield({ levels = batch }) then return end
            end
            summary[5] = #details
            summary[6] = (full or reachedNextPrice) and not detailsMissing
        end
        job:Finish(summary)
    end

    read:Start(ctx, 2, {
        start = function(job) job:Send(ah.SendSearchQuery, key, sortBy("Price"), false) end,
        events = {
            COMMODITY_SEARCH_RESULTS_UPDATED = collect,
            COMMODITY_SEARCH_RESULTS_ADDED = collect,
            ITEM_SEARCH_RESULTS_UPDATED = function(job, actual)
                if keyMatches(key, actual) then job:Fail("UNREADABLE:not_commodity") end
            end,
        },
    })
end

local function bonusIDs(raw)
    local bonuses = {}
    if raw == "" then return bonuses end
    local fields = {}
    for field in (raw .. ":"):gmatch("([^:]*):") do
        fields[#fields + 1] = field
    end
    for i = 14, math.min(#fields, 13 + (tonumber(fields[13]) or 0)) do
        local id = tonumber(fields[i])
        if id and id > 0 then bonuses[#bonuses + 1] = id end
    end
    return bonuses
end

local function itemListing(row, key, serverTime)
    local listing = NS.Rows.ItemDetails(row)
    listing.auction_id = row.auctionID
    listing.buyout = row.buyoutAmount or 0
    listing.bid = row.bidAmount or 0
    listing.qty = row.quantity or 1
    listing.time_left = row.timeLeft or 0
    listing.ilvl = (row.itemKey or key).itemLevel or 0
    listing.bonus_ids = bonusIDs(listing.bonus_sig)
    listing.server_ts = serverTime
    return listing
end

local function readItem(read, params, ctx)
    local key = itemKey(params)
    local limit = integer(params.max_results, 100, 1, 10000)
    if not key or not limit then return ctx:Fail("BAD_PARAMS") end
    local ah = C_AuctionHouse
    if not hasAPI(ah, "SendSearchQuery", "GetNumItemSearchResults", "GetItemSearchResultInfo") then
        return ctx:Fail("UNREADABLE:unsupported")
    end

    local offset, sent = 0, 0
    local seen = {}
    local function collect(job, actual)
        if not keyMatches(key, actual) then return end

        local count = ah.GetNumItemSearchResults(key) or 0
        local full = not ah.HasFullItemSearchResults or ah.HasFullItemSearchResults(key)
        -- Both UPDATED and ADDED can report the same cache. Wait for growth, or the final page.
        if offset > 0 and count <= offset and not full then return end

        local serverTime = GetServerTime and GetServerTime() or 0
        local listings = {}
        for i = offset + 1, count do
            if sent >= limit then break end
            local row = ah.GetItemSearchResultInfo(key, i)
            local id = row and row.auctionID
            if id and id > 0 and not seen[id] then
                seen[id] = true
                sent = sent + 1
                listings[#listings + 1] = itemListing(row, key, serverTime)
                if #listings == ROWS_PER_BATCH then
                    if not job:Yield({ listings = listings }) then return end
                    listings = {}
                end
            end
        end
        if #listings > 0 and not job:Yield({ listings = listings }) then return end

        offset = count
        if sent >= limit or full then
            job:Finish({ total_rows = sent })
        elseif ah.RequestMoreItemSearchResults then
            job:Send(function()
                if ah.RequestMoreItemSearchResults(key) and job:Active() then collect(job, key) end
            end)
        else
            job:Fail("UNREADABLE:item_pagination_unsupported")
        end
    end

    read:Start(ctx, 2, {
        start = function(job) job:Send(ah.SendSearchQuery, key, sortBy("Buyout"), false) end,
        events = {
            ITEM_SEARCH_RESULTS_UPDATED = collect,
            ITEM_SEARCH_RESULTS_ADDED = collect,
            COMMODITY_SEARCH_RESULTS_UPDATED = function(job, id)
                if id == key.itemID then job:Fail("UNREADABLE:commodity") end
            end,
        },
    })
end

local function browseFilters(raw)
    if raw == nil then return {} end
    if type(raw) ~= "table" or #raw > 32 then return end
    local filters = {}
    for index, value in pairs(raw) do
        if not integer(index, nil, 1, #raw) or not integer(value, nil, 0, 255) then return end
        filters[index] = value
    end
    if #filters == #raw then return filters end
end

local function classFilters(raw)
    if raw == nil then return {} end
    if type(raw) == "number" then raw = { class_id = raw } end
    if type(raw) ~= "table" then return end
    local class = integer(raw.class_id, nil, 0, 255)
    local subclass = integer(raw.subclass_id, nil, 0, 255)
    local inventory = integer(raw.inventory_type, nil, 0, 255)
    if not class or (raw.subclass_id ~= nil and not subclass) or (raw.inventory_type ~= nil and not inventory) then
        return
    end
    return { { classID = class, subClassID = subclass, inventoryType = inventory } }
end

local function readBrowse(read, params, ctx)
    local search = params.search_text
    if search == nil then search = "" end
    local filters = browseFilters(params.filters)
    local classes = classFilters(params.category)
    local limit = integer(params.max_pages, 5, 0, 1000)
    if type(search) ~= "string" or #search > 255 or not filters or not classes or not limit then
        return ctx:Fail("BAD_PARAMS")
    end
    if limit == 0 then limit = nil end -- The SDK uses 0 to request all pages.
    local ah = C_AuctionHouse
    if not hasAPI(ah, "SendBrowseQuery", "GetBrowseResults", "HasFullBrowseResults", "RequestMoreBrowseResults") then
        return ctx:Fail("UNREADABLE:unsupported")
    end

    local page, offset, sent = 0, 0, 0
    local seen = {}
    local function collect(job, added)
        local rows = added or ah.GetBrowseResults() or {}
        local full = ah.HasFullBrowseResults() == true
        local first = added and 1 or offset + 1
        local results = {}

        for i = first, #rows do
            local row = rows[i]
            local key = row and row.itemKey
            if key and key.itemID then
                local out = wireItemKey(key)
                local signature = ("%d:%d:%d:%d"):format(out.item_id, out.item_level, out.item_suffix, out.battle_pet_species_id)
                if not seen[signature] then
                    seen[signature] = true
                    results[#results + 1] = { item_key = out, min_price = row.minPrice or 0, total_qty = row.totalQuantity or 0 }
                end
            end
        end

        if not added then
            offset = math.max(offset, #rows)
        end
        if page > 0 and #results == 0 then
            if full then job:Finish({ total_rows = sent, complete = true }) end
            return
        end

        page = page + 1
        sent = sent + #results
        if not job:Yield({ page = page, results = results }) then return end
        if full or (limit and page >= limit) then
            job:Finish({ total_rows = sent, complete = full })
        else
            job:Send(ah.RequestMoreBrowseResults)
        end
    end

    read:Start(ctx, 2, {
        boost = true,
        start = function(job)
            job:Send(ah.SendBrowseQuery, {
                searchString = search,
                sorts = sortBy("Name"),
                filters = filters,
                itemClassFilters = classes,
            })
        end,
        events = {
            AUCTION_HOUSE_BROWSE_RESULTS_UPDATED = collect,
            AUCTION_HOUSE_BROWSE_RESULTS_ADDED = collect,
            AUCTION_HOUSE_BROWSE_FAILURE = function(job) job:Fail("UNREADABLE:browse_failed") end,
        },
    })
end

local function readAuctionList(read, params, ctx, owned)
    local refresh = params.refresh
    if refresh ~= nil and type(refresh) ~= "boolean" then return ctx:Fail("BAD_PARAMS") end
    local ah = C_AuctionHouse or {}
    local count, info, query, hasFullResults, event
    if owned then
        count, info, query = ah.GetNumOwnedAuctions, ah.GetOwnedAuctionInfo, ah.QueryOwnedAuctions
        hasFullResults, event = ah.HasFullOwnedAuctionResults, "OWNED_AUCTIONS_UPDATED"
    else
        count, info, query = ah.GetNumBids, ah.GetBidInfo, ah.QueryBids
        hasFullResults, event = ah.HasFullBidResults, "BIDS_UPDATED"
    end
    if not count or not info or (refresh ~= false and not query) then
        return ctx:Fail("UNREADABLE:unsupported")
    end

    local function collect(job)
        local complete = not hasFullResults or hasFullResults()
        if refresh ~= false and not complete then return end

        local auctions, sent = {}, 0
        for i = 1, count() or 0 do
            local row = info(i)
            local key = row and row.itemKey
            if row and row.auctionID and key and key.itemID then
                auctions[#auctions + 1] = {
                    row.auctionID, key.itemID, row.quantity or 0,
                    row.buyoutAmount or row.unitPrice or 0, row.bidAmount or 0, row.timeLeft or 0,
                    row.status or 0, wireItemKey(key), row.timeLeftSeconds,
                }
                sent = sent + 1
                if #auctions == ROWS_PER_BATCH then
                    if not job:Yield({ auctions = auctions }) then return end
                    auctions = {}
                end
            end
        end
        if #auctions > 0 and not job:Yield({ auctions = auctions }) then return end
        job:Finish({ total_rows = sent, complete = complete })
    end

    local function start(job)
        if refresh == false then
            collect(job)
        elseif owned then
            job:Send(query, {})
        else
            -- The client sends up to 100 known bid IDs alongside the query.
            local ids = {}
            for i = 1, math.min(count() or 0, MAX_ACTIVE_BIDS) do
                local row = info(i)
                if row and row.auctionID then ids[#ids + 1] = row.auctionID end
            end
            job:Send(query, {}, ids)
        end
    end

    read:Start(ctx, 3, { start = start, events = { [event] = collect } })
end

function Queries.Install(read)
    local function bind(method, fn, owned)
        read.app:HandleStreamCall(method, function(params, ctx)
            if params == nil then params = {} end
            if type(params) ~= "table" then return ctx:Fail("BAD_PARAMS") end
            fn(read, params, ctx, owned)
        end)
    end
    bind("scan.commodity", readCommodity)
    bind("scan.item", readItem)
    bind("scan.browse", readBrowse)
    bind("owned.list", readAuctionList, true)
    bind("bids.list", readAuctionList, false)
end

-- From the repository root: lua sdk/python/tests/lua/test_auction.lua
-- Or pass the repository root as the first argument.
local root = ((arg and arg[1]) or ".") .. "/addon/"
unpack = unpack or table.unpack
local NS = {}
local time, frames, boosts, queued = 100, {}, 0, 0
local money, combat, ready = 50000, false, true
local nativeQuoteShown, bagItemGUID = false, "Item-original"
local subzone, faction = "Orgrimmar", "Horde"
local logs = {}
function GetTime() return time end
function GetServerTime() return 777 end
function GetMoney() return money end
function GetSubZoneText() return subzone end
function UnitFactionGroup(unit) assert(unit == "player"); return faction end
function InCombatLockdown() return combat end
function debugprofilestop() return 0 end
function CreateFrame()
    local frame = { events = {} }
    function frame:RegisterEvent(key) self.events[key] = true end
    function frame:SetScript(key, fn) self[key] = fn end
    function frame:UnregisterAllEvents() self.events = {} end
    frames[#frames+1] = frame
    return frame
end
DEFAULT_CHAT_FRAME = { AddMessage = function(_, msg) logs[#logs+1] = msg end }
assert(loadfile(root .. "WowBridgeDomains_Core/Util.lua"))("WowBridgeDomains_Core", {})
WowDomains.BoostDomainTier = function(_, tier) assert(tier == "XL"); boosts = boosts+1; return true end
WowDomains.ReleaseDomainBoost = function() boosts = boosts-1 end
WowBridge = { GetStats = function() return { queuePackets = queued } end }
AuctionHouseFrame = {
    IsShown = function() return true end,
    BuyDialog = { IsShown = function() return nativeQuoteShown end },
}
Enum = {
    AuctionHouseSortOrder = { Price = 0, Buyout = 1, Name = 4 },
    AuctionHouseNotification = { AuctionOutbid = 3, AuctionSold = 4, AuctionExpired = 5 },
    ItemCommodityStatus = { Unknown = 0, Item = 1, Commodity = 2 },
}
ERR_AUCTION_SOLD_S = "Sold %s."
ERR_AUCTION_OUTBID_S = "Outbid %s."
ERR_AUCTION_EXPIRED_S = "Expired %s."
ItemLocation = { CreateFromBagAndSlot = function(_, bag, slot) return { bag = bag, slot = slot } end }
C_Container = { GetContainerItemInfo = function(bag, slot)
    return { itemID = slot == 1 and 12 or 15, stackCount = 20, isLocked = false, isBound = false }
end }
C_Item = { GetItemGUID = function() return bagItemGUID end }
local streams, calls, queries, events, states, pushed = {}, {}, {}, {}, {}, {}
local scheduledFrames, rejectScheduledRows = {}, false
local app = {
    HandleStreamCall = function(_, key, fn) streams[key] = fn end,
    HandleCall = function(_, key, fn) calls[key] = fn end,
    HandleQuery = function(_, key, fn) queries[key] = fn end,
    State = function(_, key, fn) states[key] = fn end,
    Emit = function(_, key, payload) events[#events+1] = { key, payload } end,
    Stream = function(_, key, payload, opts)
        if key == "dump.scheduled" then
            assert(opts.mode == "ordered")
            if payload.kind == "rows" and rejectScheduledRows then return false end
            scheduledFrames[#scheduledFrames + 1] = payload
            return true
        end
        assert(key == "book.depth" and opts.mode == "ordered")
        pushed[#pushed+1] = payload
        return true
    end,
}

local lastSearch, searchCount, cancels, confirmations = nil, 0, 0, 0
local quoteStarts = 0
local postCount, postConfirmCount, buyCount, cancelCount = 0, 0, 0, 0
local commodityRows = { { unitPrice = 5, quantity = 5 }, { unitPrice = 6, quantity = 4 } }
local ownedRows = { { auctionID = 123, itemKey = { itemID = 15 }, quantity = 4, status = 0 } }
local itemInfo = { itemKey = { itemID = 15 }, buyoutAmount = 1500 }
local auction = {
    IsThrottledMessageSystemReady = function() return ready end,
    GetNumOwnedAuctions = function() return #ownedRows end,
    GetOwnedAuctionInfo = function(i) return ownedRows[i] end,
    GetNumCommoditySearchResults = function() return #commodityRows end,
    GetCommoditySearchResultInfo = function(_, i) return commodityRows[i] end,
    GetCommoditySearchResultsQuantity = function() return 9 end,
    HasFullCommoditySearchResults = function() return true end,
    SendSearchQuery = function(key, _, split)
        assert(split == false)
        lastSearch = key
        searchCount = searchCount+1
    end,
    StartCommoditiesPurchase = function(item, qty, unitPrice)
        assert(item == 12 and qty == 3 and unitPrice == 100)
        quoteStarts = quoteStarts + 1
    end,
    CancelCommoditiesPurchase = function() cancels = cancels+1 end,
    ConfirmCommoditiesPurchase = function(...)
        assert(select("#", ...) == 2)
        local item, qty = ...
        assert(item == 12 and qty == 3)
        confirmations = confirmations+1
    end,
    IsSellItemValid = function(location) return location.bag == 0 end,
    GetItemCommodityStatus = function(location) return location.slot == 1 and 2 or 1 end,
    CalculateCommodityDeposit = function(_, _, _) return 100 end,
    CalculateItemDeposit = function(_, _, _) return 100 end,
    SupportsCopperValues = function() return false end,
    PostCommodity = function(location, duration, qty, price)
        assert(location.slot == 1 and duration == 2 and qty == 3 and price == 100)
        postCount = postCount+1
        return true
    end,
    ConfirmPostCommodity = function(...)
        assert(select("#", ...) == 4)
        local location, duration, qty, price = ...
        assert(location.slot == 1 and duration == 2 and qty == 3 and price == 100)
        postConfirmCount = postConfirmCount+1
    end,
    GetAuctionInfoByID = function(id) return id == 123 and itemInfo end,
    CanCancelAuction = function(id) return id == 123 end,
    CancelAuction = function(id) assert(id == 123); cancelCount = cancelCount+1 end,
    PlaceBid = function(id, amount)
        assert(id == 123 and amount == 1500)
        buyCount = buyCount+1
    end,
}
C_AuctionHouse = auction
for _, file in ipairs({ "Rows.lua", "Market.lua", "Operations.lua", "Scheduler.lua", "Replicate.lua", "DumpSchedule.lua", "Queries.lua", "Read.lua", "Trade.lua" }) do
    assert(loadfile(root .. "WowBridgeDomains_Auction/" .. file))("WowBridgeDomains_Auction", NS)
end

do
    local operations = NS.Operations
    local readOwner, tradeOwner, other = {}, {}, {}
    local sent = 0
    local function send()
        sent = sent + 1
    end
    assert(operations:SendRead(readOwner, send))
    assert(operations:HoldTrade(tradeOwner) and not operations:HoldTrade(other))
    assert(not operations:CanTrade(tradeOwner, false) and not operations:CanRead())
    operations:ReleaseRead(other)
    assert(operations:HasRead())
    operations:ReleaseRead(readOwner)
    assert(not operations:CanTrade(tradeOwner, false))
    time = time + 1
    assert(operations:SendTrade(tradeOwner, false, send))
    assert(not operations:SendTrade(tradeOwner, false, send))
    assert(operations:SendTrade(tradeOwner, true, send))
    operations:ReleaseTrade(tradeOwner)
    assert(not operations:CanRead() and sent == 3)
    time = time + 1
    ready = false
    assert(not operations:CanRead())
    ready = true
    local dispatched, ok, response = operations:SendRead(readOwner, function() return false end)
    assert(dispatched and ok and response == false and not operations:HasRead())
    time = time + 1
end

local cleanRead, cleanTrade = NS.Read.Mount(app), NS.Trade.Mount(app)
local function step(dt)
    time = time + (dt or 1.1)
    for _, frame in ipairs(frames) do if frame.OnUpdate then frame:OnUpdate() end end
end
local function event(name, ...)
    for _, frame in ipairs(frames) do if frame.events[name] then frame:OnEvent(name, ...) end end
end

do
    assert(states.status()[11] == 2)  -- Mounted while the Horde auction house was open.
    local mounted = states.status()
    assert(mounted[12] > 0)
    assert(not mounted[13].enabled and mounted[13].interval_seconds == 930 and mounted[13].revision > 0)
    for index = 1, 13 do assert(mounted[index] ~= nil, "auction FAST state must encode as a dense array") end
    faction = "Alliance"
    for _, area in ipairs({ "Booty Bay", "藏宝海湾", "Gadgetzan", "加基森", "Everlook", "永望镇" }) do
        subzone = area
        event("AUCTION_HOUSE_SHOW")
        assert(states.status()[11] == 3)
    end
    subzone = "Trade District"
    event("AUCTION_HOUSE_SHOW")
    assert(states.status()[11] == 1)
    event("AUCTION_HOUSE_CLOSED")
    assert(states.status()[11] == 0 and states.status()[12] == 0)

    faction = "Neutral"
    event("AUCTION_HOUSE_SHOW")
    assert(states.status()[11] == 0)
    local secret, wasSecret = {}, WowDomains.Util.IsSecret
    WowDomains.Util.IsSecret = function(value) return value == secret or wasSecret(value) end
    subzone, faction = secret, "Alliance"
    assert(NS.Market.Detect() == "unknown")
    subzone, faction = "Trade District", secret
    assert(NS.Market.Detect() == "unknown")
    WowDomains.Util.IsSecret = wasSecret

    subzone, faction = "Orgrimmar", "Horde"
    event("AUCTION_HOUSE_SHOW")
    assert(states.status()[11] == 2)
end
local function call(method, args)
    local ctx = {
        batches = {},
        Yield = function(self, value) self.batches[#self.batches+1] = value end,
        Finish = function(self, value) self.final = value end,
        Fail = function(self, reason) self.error = reason end,
    }
    streams[method](args, ctx)
    return ctx
end
local function waitForSpacing()
    local operations = NS.Operations
    if not operations:HasRead() and not operations:HasTrade() then
        time = math.max(time, operations.nextAt + 0.001)
    end
end
local function receipt(key, params)
    waitForSpacing()
    local result, status = calls[key](params, {})
    assert(not status, (status or "") .. ":" .. tostring(result.error))
    return result
end
local function checkError(key, params, wantedStatus, wantedReason)
    waitForSpacing()
    local result, status = calls[key](params, {})
    assert(status == wantedStatus and result.error == wantedReason,
        key .. " returned " .. tostring(status) .. ":" .. tostring(result.error))
end
local function quote(id, prepareHardware)
    waitForSpacing()
    return call("buy.commodity.quote", { order_id = id, item_id = 12, qty = 3, max_unit_price = 100,
        max_total_price = 200, prepare_hardware = prepareHardware })
end

-- Control-plane reads and a non-blocking, ordered watch stream.
local watch = receipt("watch.start", { items = {
    { item_id = 12, weight = 5 }, { item_id = 13, weight = 3 }, { item_id = 14, weight = 2 }, { item_id = 15, weight = 1 },
} })
assert(watch.cycle_len == 11 and #watch.schedule_preview == 11)
for i = 1, 11 do assert(watch.schedule_preview[i] ~= watch.schedule_preview[i % 11 + 1]) end
step()
assert(lastSearch.itemID == 12)
local legacy = quote("legacy-while-watch-inflight")
assert(legacy.error == "BUSY:auction_query" and quoteStarts == 0)
local preparedPrice = quote("while-watch-inflight", true)
assert(not preparedPrice.final and not preparedPrice.error and quoteStarts == 0)
assert(queries["watch.status"]().paused)
event("COMMODITY_PRICE_UPDATED", 20, 60)
assert(not preparedPrice.final, "a price event before starting the quote must not be accepted")
step(0.1)
assert(quoteStarts == 0 and searchCount == 1)
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
assert(#pushed == 1 and #pushed[1] == 9 and pushed[1][1] == 12 and pushed[1][5] == 9)
assert(#pushed[1][8] == 0 and pushed[1][9][1] == "horde" and pushed[1][9][2] == states.status()[12])

-- Read/watch remain paused for an open quote. Quotes respect both price ceilings.
assert(not preparedPrice.final and not preparedPrice.error)
assert(states.status()[7] == 4 and queries["watch.status"]().paused)
local blocked = call("scan.commodity", { item_id = 12 })
assert(blocked.error and blocked.error:find("BUSY"))
step()
assert(preparedPrice.final.ready_for_click and quoteStarts == 0)
assert(receipt("buy.commodity.start", { order_id = "while-watch-inflight" }).started)
assert(searchCount == 1 and quoteStarts == 1)
local expensive = quote("while-watch-inflight")
event("COMMODITY_PRICE_UPDATED", 99, 201)
assert(expensive.error == "REJECTED:price_slippage" and cancels == 1)
assert(not queries["watch.status"]().paused)

local low = quote("cheap")
event("COMMODITY_PRICE_UPDATED", 50, 150)
assert(low.final.unit_price == 50 and low.final.total_price == 150)
local amend = call("buy.commodity.quote", { order_id = "cheap", item_id = 12, qty = 4, max_unit_price = 100 })
assert(amend.error == "REJECTED:order_id_mismatch")
local confirmation = { order_id = "cheap", quote_token = low.final.quote_token }
local purchase = receipt("buy.commodity.confirm", confirmation)
assert(purchase.submitted and confirmations == 1)
event("COMMODITY_PURCHASE_SUCCEEDED")
event("COMMODITY_PURCHASED", 13, 3)
event("COMMODITY_PURCHASED", 12, 4)
step(0.35)
assert(purchase.settled == nil)
event("COMMODITY_PURCHASED", 12, 3)
assert(purchase.settled.ok and events[#events][2].order_id == "cheap")
assert(receipt("buy.commodity.confirm", confirmation).settled.ok and confirmations == 1)
assert(quote("cheap").final.settled.ok and confirmations == 1)

-- Quote expiration, changed price, and fail-safe cleanup.
nativeQuoteShown = true
assert(quote("native-quote").error == "BUSY:manual_quote")
nativeQuoteShown = false
local stale = quote("stale")
event("COMMODITY_PRICE_UPDATED", 50, 150)
local staleConfirm = { order_id = "stale", quote_token = stale.final.quote_token }
step(5.1)
checkError("buy.commodity.confirm", staleConfirm, "REJECTED", "invalid_or_expired_token")
local changed = quote("changed")
event("COMMODITY_PRICE_UPDATED", 50, 150)
event("COMMODITY_PRICE_UPDATED", 250, 750)
checkError("buy.commodity.confirm", { order_id = "changed", quote_token = changed.final.quote_token },
    "REJECTED", "invalid_or_expired_token")
assert(confirmations == 1)
local manual = quote("manual-overlap")
event("COMMODITY_PRICE_UPDATED", 50, 150)
nativeQuoteShown = true
checkError("buy.commodity.confirm", { order_id = "manual-overlap", quote_token = manual.final.quote_token },
    "REJECTED", "price_changed")
assert(confirmations == 1 and not queries["watch.status"]().paused)
nativeQuoteShown = false

-- The payloadless success signal can settle only a submitted order, once.
local generic = quote("generic-success")
event("COMMODITY_PURCHASE_SUCCEEDED")
event("COMMODITY_PRICE_UPDATED", 50, 150)
event("COMMODITY_PURCHASE_SUCCEEDED")
local genericConfirm = { order_id = "generic-success", quote_token = generic.final.quote_token }
local genericPurchase = receipt("buy.commodity.confirm", genericConfirm)
assert(genericPurchase.submitted and confirmations == 2)
step(0.35)
assert(not genericPurchase.settled and queries["watch.status"]().paused)
event("COMMODITY_PURCHASE_SUCCEEDED")
step(0.1)
assert(not receipt("buy.commodity.confirm", genericConfirm).settled and confirmations == 2)
step(0.25)
local genericSettlement = genericPurchase.settled
assert(genericSettlement and genericSettlement.ok and genericSettlement.order_id == "generic-success",
    "the payloadless success event must settle the active commodity order")
assert(genericSettlement.item_id == 12 and genericSettlement.qty == 3 and genericSettlement.total_price == 150)
assert(events[#events][1] == "trade.settled" and events[#events][2] == genericSettlement)
assert(not queries["watch.status"]().paused)
local eventCount = #events
event("COMMODITY_PURCHASE_SUCCEEDED")
event("COMMODITY_PURCHASED", 12, 3)
assert(receipt("buy.commodity.confirm", genericConfirm).settled == genericSettlement)
assert(quote("generic-success").final.settled == genericSettlement and confirmations == 2 and #events == eventCount)

-- A native purchase dialog observed during the grace period makes success ambiguous.
local overlap = quote("generic-overlap")
event("COMMODITY_PRICE_UPDATED", 50, 150)
local overlapConfirm = { order_id = "generic-overlap", quote_token = overlap.final.quote_token }
local overlapPurchase = receipt("buy.commodity.confirm", overlapConfirm)
assert(overlapPurchase.submitted and confirmations == 3)
event("COMMODITY_PURCHASE_SUCCEEDED")
nativeQuoteShown = true
step(0.35)
assert(not overlapPurchase.settled)
nativeQuoteShown = false
step(0.35)
assert(not overlapPurchase.settled)
step(8)
assert(overlapPurchase.settled.reason == "TIMEOUT_UNCERTAIN" and overlapPurchase.settled.ok == false)
assert(receipt("buy.commodity.confirm", overlapConfirm).settled == overlapPurchase.settled and confirmations == 3)

-- A posting confirmation uses the original verified order inputs.
local p = { order_id = "post-1", bag = 0, slot = 1, expected_item_id = 12, qty = 3, unit_price = 100 }
local posted = receipt("post.commodity", p)
assert(posted.needs_confirm and posted.confirm_token and postCount == 1 and queries["watch.status"]().paused)
assert(receipt("post.commodity", p).confirm_token == posted.confirm_token and postCount == 1)
p.unit_price = 200
checkError("post.commodity", p, "REJECTED", "order_id_mismatch")
local postConfirmation = { order_id = "post-1", confirm_token = posted.confirm_token, unit_price = 999700 }
bagItemGUID = "Item-replacement"
checkError("post.commodity.confirm", postConfirmation, "REJECTED", "item_changed")
bagItemGUID = "Item-original"
local postResult = receipt("post.commodity.confirm", postConfirmation)
assert(postResult.submitted and postConfirmCount == 1)
event("AUCTION_HOUSE_AUCTION_CREATED", 123)
assert(not postResult.settled)
event("AUCTION_HOUSE_AUCTION_CREATED", 125)
assert(not postResult.settled)
ownedRows[2] = { auctionID = 125, itemKey = { itemID = 12 }, quantity = 3, buyoutAmount = 100 }
event("OWNED_AUCTIONS_UPDATED")
assert(postResult.settled.ok and postResult.settled.auction_id == 125)
assert(receipt("post.commodity.confirm", postConfirmation).settled.ok and postConfirmCount == 1)

-- An ID-only post searches carried bags and binds its confirmation to a single stack.
do
    local function bagItem(id, qty, kind, guid)
        return {
            itemID = id, stackCount = qty, kind = kind, guid = guid,
            hyperlink = "item:" .. id .. ":" .. guid, isLocked = false, isBound = false, sellable = true,
        }
    end
    local carried = {
        [0] = {
            bagItem(12, 2, 2, "small-a"), bagItem(12, 2, 2, "small-b"),
            bagItem(12, 3, 2, "locked"), bagItem(12, 3, 2, "bound"),
            bagItem(12, 3, 1, "different-kind"), bagItem(12, 3, 2, "invalid"),
        },
        [1] = { bagItem(15, 1, 1, "variant-a"), bagItem(15, 1, 1, "variant-b") },
        [5] = { bagItem(12, 5, 2, "selected"), bagItem(12, 6, 2, "alternate") },
        [6] = { bagItem(99, 20, 2, "bank-only") },
    }
    carried[0][3].isLocked = true
    carried[0][4].isBound = true
    carried[0][6].sellable = false
    local oldContainer, oldItem = C_Container, C_Item
    local oldOrdinary, oldCarried, oldBagIndex = NUM_BAG_SLOTS, NUM_TOTAL_EQUIPPED_BAG_SLOTS, Enum.BagIndex
    local oldValid, oldKind = auction.IsSellItemValid, auction.GetItemCommodityStatus
    local oldPostCommodity, oldConfirm, oldPostItem = auction.PostCommodity, auction.ConfirmPostCommodity, auction.PostItem
    local writes, bankReads = {}, 0
    NUM_BAG_SLOTS, NUM_TOTAL_EQUIPPED_BAG_SLOTS = 4, 5
    Enum.BagIndex = { Backpack = 0, Bag_4 = 4, ReagentBag = 5, Bank = 6 }
    local function containerItem(bag, slot)
        return (carried[bag] or {})[slot]
    end
    C_Container = {
        GetContainerNumSlots = function(bag)
            if bag >= 6 then bankReads = bankReads + 1 end
            return #(carried[bag] or {})
        end,
        GetContainerItemInfo = containerItem,
    }
    C_Item = { GetItemGUID = function(loc) return containerItem(loc.bag, loc.slot).guid end }
    auction.IsSellItemValid = function(loc) return containerItem(loc.bag, loc.slot).sellable end
    auction.GetItemCommodityStatus = function(loc) return containerItem(loc.bag, loc.slot).kind end
    auction.PostCommodity = function(loc, duration, qty, price)
        assert(loc.bag == 5 and loc.slot == 1 and duration == 2 and qty == 3 and price == 100)
        writes[#writes + 1] = "initial commodity"
        return true
    end
    auction.ConfirmPostCommodity = function(loc, duration, qty, price)
        assert(loc.bag == 5 and loc.slot == 1 and duration == 2 and qty == 3 and price == 100)
        writes[#writes + 1] = "confirm commodity"
    end
    auction.PostItem = function(loc, duration, qty, bid, price)
        assert(loc.bag == 1 and loc.slot == 2 and duration == 2 and qty == 1 and bid == nil and price == 1200)
        writes[#writes + 1] = "item"
        return false
    end

    checkError("post.commodity", { order_id = "half-location", bag = 0, expected_item_id = 12, qty = 3, unit_price = 100 },
        "BAD_PARAMS", "invalid_order")
    checkError("post.commodity", { order_id = "bank-only", expected_item_id = 99, qty = 3, unit_price = 100 },
        "REJECTED", "item_match_not_found")
    checkError("post.commodity", { order_id = "needs-two-stacks", expected_item_id = 12, qty = 8, unit_price = 100 },
        "REJECTED", "item_unavailable")
    checkError("post.item", { order_id = "ambiguous-item", expected_item_id = 15, qty = 1, buyout = 1200 },
        "REJECTED", "item_ambiguous")
    assert(#writes == 0 and bankReads == 0)

    local automatic = { order_id = "automatic-commodity", expected_item_id = 12, qty = 3, unit_price = 100 }
    local pending = receipt("post.commodity", automatic)
    assert(pending.needs_confirm and #writes == 1 and writes[1] == "initial commodity")
    local confirm = { order_id = automatic.order_id, confirm_token = pending.confirm_token }
    local selected = carried[5][1]
    local originalLink, originalGUID = selected.hyperlink, selected.guid
    selected.guid = "replaced"
    checkError("post.commodity.confirm", confirm, "REJECTED", "item_changed")
    selected.guid, selected.hyperlink = originalGUID, "item:12:replaced"
    checkError("post.commodity.confirm", confirm, "REJECTED", "item_changed")
    selected.hyperlink = originalLink
    assert(#writes == 1)
    assert(receipt("post.commodity", automatic).confirm_token == pending.confirm_token and #writes == 1)
    local completed = receipt("post.commodity.confirm", confirm)
    assert(completed.submitted and #writes == 2 and writes[2] == "confirm commodity")
    ownedRows[3] = { auctionID = 126, itemKey = { itemID = 12 }, quantity = 3, buyoutAmount = 100 }
    event("AUCTION_HOUSE_AUCTION_CREATED", 126)
    assert(completed.settled.ok and completed.settled.auction_id == 126)

    local explicit = receipt("post.item", {
        order_id = "chosen-item", bag = 1, slot = 2, expected_item_id = 15, qty = 1, buyout = 1200,
    })
    assert(explicit.submitted and #writes == 3 and writes[3] == "item")
    ownedRows[4] = { auctionID = 127, itemKey = { itemID = 15 }, quantity = 1, buyoutAmount = 1200 }
    event("AUCTION_HOUSE_AUCTION_CREATED", 127)
    assert(explicit.settled.ok and explicit.settled.auction_id == 127)

    carried[1][1].isLocked = true
    local unique = receipt("post.item", { order_id = "one-available-item", expected_item_id = 15, qty = 1, buyout = 1200 })
    assert(unique.submitted and #writes == 4 and writes[4] == "item" and bankReads == 0)
    ownedRows[5] = { auctionID = 128, itemKey = { itemID = 15 }, quantity = 1, buyoutAmount = 1200 }
    event("AUCTION_HOUSE_AUCTION_CREATED", 128)
    assert(unique.settled.ok and unique.settled.auction_id == 128)

    ownedRows[3], ownedRows[4], ownedRows[5] = nil, nil, nil
    C_Container, C_Item = oldContainer, oldItem
    NUM_BAG_SLOTS, NUM_TOTAL_EQUIPPED_BAG_SLOTS, Enum.BagIndex = oldOrdinary, oldCarried, oldBagIndex
    auction.IsSellItemValid, auction.GetItemCommodityStatus = oldValid, oldKind
    auction.PostCommodity, auction.ConfirmPostCommodity, auction.PostItem = oldPostCommodity, oldConfirm, oldPostItem
end

-- Item reads from the game cache must match IDs and settle only on matching auction.
local b = { order_id = "buy-1", auction_id = 123, expected_item_id = 99, max_buyout = 1500 }
checkError("buy.item", b, "UNREADABLE", "item_mismatch")
b.expected_item_id, b.max_buyout = 15, 1499
checkError("buy.item", b, "REJECTED", "price_slippage")
b.max_buyout = 1500
local bought = receipt("buy.item", b)
event("AUCTION_HOUSE_PURCHASE_COMPLETED", 125)
assert(bought.settled == nil and buyCount == 1)
event("AUCTION_HOUSE_PURCHASE_COMPLETED", 123)
assert(bought.settled.ok and receipt("buy.item", b).settled.ok and buyCount == 1)

local c = { order_id = "cancel-1", auction_id = 123, expected_item_id = 99 }
checkError("cancel", c, "REJECTED", "item_mismatch")
c.expected_item_id = 15
local cancelled = receipt("cancel", c)
event("AUCTION_CANCELED", 125)
assert(cancelled.settled == nil and cancelCount == 1)
event("AUCTION_CANCELED", 123)
assert(cancelled.settled.ok and receipt("cancel", c).settled.ok and cancelCount == 1)

c.order_id = "cancel-uncertain"
local uncertain = receipt("cancel", c)
step(8.1)
assert(uncertain.settled.reason == "TIMEOUT_UNCERTAIN" and uncertain.settled.ok == false)
assert(receipt("cancel", c).settled.reason == "TIMEOUT_UNCERTAIN" and cancelCount == 2)
combat = true
c.order_id = "cancel-in-combat"
checkError("cancel", c, "REJECTED", "in_combat")
combat = false
receipt("watch.stop")

-- Reconcile a missing creation ID from new owned rows and the submitted bag stack.
do
    local originalRows, originalStatus = ownedRows, Enum.AuctionStatus
    local originalContainer = C_Container.GetContainerItemInfo
    local originalPost, originalConfirm = auction.PostCommodity, auction.ConfirmPostCommodity
    local originalFull, originalQuery = auction.HasFullOwnedAuctionResults, auction.QueryOwnedAuctions
    local stack, complete, needsConfirmation
    local posts, confirms, refreshes = 0, 0, 0
    Enum.AuctionStatus = { Active = 0, Sold = 1 }
    C_Container.GetContainerItemInfo = function(bag, slot)
        if bag == 0 and slot == 1 then
            if stack == 0 then return nil end
            return { itemID = 12, stackCount = stack, isLocked = false, isBound = false }
        end
        return originalContainer(bag, slot)
    end
    auction.HasFullOwnedAuctionResults = function() return complete end
    auction.QueryOwnedAuctions = function(sorts)
        assert(type(sorts) == "table")
        refreshes = refreshes + 1
    end
    auction.PostCommodity = function()
        posts = posts + 1
        return needsConfirmation
    end
    auction.ConfirmPostCommodity = function() confirms = confirms + 1 end

    local function row(id, quantity, buyout, status)
        return { auctionID = id, itemKey = { itemID = 12 }, quantity = quantity, buyoutAmount = buyout,
            status = status or Enum.AuctionStatus.Active }
    end
    local function reset(count, rows)
        stack, ownedRows, complete, needsConfirmation = count, rows or {}, true, false
        bagItemGUID = "Item-original"
    end
    local function params(id)
        return { order_id = id, bag = 0, slot = 1, expected_item_id = 12, qty = 3, unit_price = 100 }
    end
    local function submit(id)
        local result = receipt("post.commodity", params(id))
        assert(result.submitted and not result.settled)
        return result
    end
    local function assertPosted(result, auctionID)
        local outcome = result.settled
        assert(outcome and outcome.ok and outcome.auction_id == auctionID,
            "expected a confirmed post for " .. result.order_id)
        assert(outcome.qty == 3 and outcome.unit_price == 100 and outcome.total_price == 300)
    end
    local function assertUncertain(result)
        assert(not result.settled, "unexpected confirmation for " .. result.order_id)
        step(8.1)
        assert(result.settled and not result.settled.ok and result.settled.reason == "TIMEOUT_UNCERTAIN")
    end

    reset(3)
    local fullyConsumed = submit("post-reconcile-consumed")
    local writes, beforeRefresh = posts, refreshes
    step(4.25)
    assert(refreshes == beforeRefresh + 1 and posts == writes and not fullyConsumed.settled)
    step(1)
    assert(refreshes == beforeRefresh + 1 and posts == writes)
    stack = 0
    event("BAG_UPDATE_DELAYED")
    assert(not fullyConsumed.settled)
    ownedRows[1] = row(141, 3, 100)
    event("OWNED_AUCTIONS_UPDATED")
    assertPosted(fullyConsumed, 141)

    reset(8)
    needsConfirmation = true
    local warning = receipt("post.commodity", params("post-reconcile-after-confirm"))
    assert(warning.needs_confirm and not warning.submitted)
    -- Updates between the warning and confirmation belong to the baseline.
    ownedRows[1], stack = row(142, 3, 100), 11
    event("OWNED_AUCTIONS_UPDATED")
    local confirmed = receipt("post.commodity.confirm", {
        order_id = "post-reconcile-after-confirm", confirm_token = warning.confirm_token,
    })
    assert(confirmed.submitted and not confirmed.settled and confirms == 1)
    event("AUCTION_HOUSE_AUCTION_CREATED")
    ownedRows[2] = row(143, 3, 300)
    event("OWNED_AUCTIONS_UPDATED")
    assert(not confirmed.settled)
    stack = 8
    event("BAG_UPDATE_DELAYED")
    assertPosted(confirmed, 143)

    reset(8, { row(144, 3, 100) })
    local old = submit("post-reconcile-old-owned-row")
    stack = 5
    event("AUCTION_HOUSE_AUCTION_CREATED", 144)
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(old)

    reset(8)
    local ambiguous = submit("post-reconcile-multiple-owned-rows")
    writes = posts
    stack, ownedRows = 5, { row(145, 3, 100), row(146, 3, 300) }
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(ambiguous)
    assert(receipt("post.commodity", params(ambiguous.order_id)).settled == ambiguous.settled and posts == writes)

    reset(8)
    complete = false
    local noBaseline = submit("post-reconcile-incomplete-baseline")
    stack, complete, ownedRows = 5, true, { row(147, 3, 100) }
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(noBaseline)

    reset(8)
    local partialList = submit("post-reconcile-incomplete-update")
    stack, complete, ownedRows = 5, false, { row(148, 3, 100) }
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(partialList)

    reset(8)
    local noBagChange = submit("post-reconcile-unchanged-bag")
    ownedRows[1] = row(149, 3, 100)
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(noBagChange)

    reset(8)
    local replacedBagStack = submit("post-reconcile-replaced-bag-stack")
    stack, bagItemGUID, ownedRows = 5, "Item-replacement", { row(150, 3, 100) }
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(replacedBagStack)

    reset(8)
    local missingPrice = submit("post-reconcile-unreadable-price")
    stack, ownedRows = 5, { row(151, 3), row(158, 3, 100) }
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(missingPrice)

    -- An explicit creation ID ties reduced commodity quantities to the original order.
    for index, buyout in ipairs({ 100, 200, 300 }) do
        reset(8)
        local partial = submit("post-created-partial-" .. index)
        local id = 151 + index
        event("AUCTION_HOUSE_AUCTION_CREATED", id)
        assert(not partial.settled)
        ownedRows[1] = row(id, 2, buyout)
        event("OWNED_AUCTIONS_UPDATED")
        assertPosted(partial, id)
    end

    reset(8)
    local sold = submit("post-created-sold")
    ownedRows[1] = row(155, 0, 300, Enum.AuctionStatus.Sold)
    event("AUCTION_HOUSE_AUCTION_CREATED", 155)
    assertPosted(sold, 155)

    reset(8)
    local wrongPrice = submit("post-created-wrong-price")
    ownedRows[1] = row(156, 2, 199)
    event("AUCTION_HOUSE_AUCTION_CREATED", 156)
    assertUncertain(wrongPrice)

    reset(8)
    local unsold = submit("post-created-active-zero-quantity")
    ownedRows[1] = row(157, 0, 100)
    event("AUCTION_HOUSE_AUCTION_CREATED", 157)
    assertUncertain(unsold)

    ownedRows, Enum.AuctionStatus, bagItemGUID = originalRows, originalStatus, "Item-original"
    C_Container.GetContainerItemInfo = originalContainer
    auction.PostCommodity, auction.ConfirmPostCommodity = originalPost, originalConfirm
    auction.HasFullOwnedAuctionResults, auction.QueryOwnedAuctions = originalFull, originalQuery
end

-- Checkout waits for a search slot, then confirms the native quote before it expires.
do
    local originalStart = auction.StartCommoditiesPurchase
    local originalDuration = auction.GetQuoteDurationRemaining
    local starts, beforeConfirm, nativeRemaining = 0, confirmations, 5
    auction.StartCommoditiesPurchase = function(item, quantity, unitPrice)
        assert(ready, "quote must wait for global readiness before sending the native request")
        originalStart(item, quantity, unitPrice)
        starts = starts + 1
    end
    auction.GetQuoteDurationRemaining = function() return nativeRemaining end

    ready = false
    local waitingReady = quote("quote-after-throttle", true)
    assert(not waitingReady.error and not waitingReady.final and starts == 0)
    event("COMMODITY_PRICE_UPDATED", 49, 147)
    event("COMMODITY_PRICE_UNAVAILABLE")
    event("COMMODITY_PRICE_UNAVAILABLE_SELF_FOUND")
    step(0.35)
    assert(not waitingReady.error and not waitingReady.final and starts == 0)

    ready = true
    step(0.35)
    assert(waitingReady.final.ready_for_click and starts == 0)
    assert(receipt("buy.commodity.start", { order_id = "quote-after-throttle" }).started and starts == 1)
    local waiting = quote("quote-after-throttle")
    event("COMMODITY_PRICE_UPDATED", 50, 150)
    local token = waiting.final.quote_token
    event("COMMODITY_PRICE_UPDATED", 50, 150)
    assert(quote("quote-after-throttle").final.quote_token == token and starts == 1)

    ready = false
    local approved = receipt("buy.commodity.confirm", { order_id = "quote-after-throttle", quote_token = token })
    assert(approved.submitted and confirmations == beforeConfirm + 1)
    event("COMMODITY_PURCHASED", 12, 3)
    assert(approved.settled.ok)
    ready = true

    local expiring = quote("native-quote-expired")
    event("COMMODITY_PRICE_UPDATED", 50, 150)
    nativeRemaining = 0
    checkError("buy.commodity.confirm", { order_id = "native-quote-expired", quote_token = expiring.final.quote_token },
        "REJECTED", "quote_expired")
    assert(confirmations == beforeConfirm + 1)

    nativeRemaining = 5
    local updated = quote("native-quote-changed-under-limit")
    event("COMMODITY_PRICE_UPDATED", 50, 150)
    event("COMMODITY_PRICE_UPDATED", 51, 153)
    checkError("buy.commodity.confirm", {
        order_id = "native-quote-changed-under-limit", quote_token = updated.final.quote_token,
    }, "REJECTED", "invalid_or_expired_token")
    assert(starts == 3 and confirmations == beforeConfirm + 1)

    ready = false
    local beforeCancels = cancels
    local throttled = quote("quote-throttle-timeout", true)
    step(36)
    assert(throttled.error == "BUSY:throttled" and not NS.Trade.IsBusy())
    assert(starts == 3 and cancels == beforeCancels)
    ready = true

    auction.StartCommoditiesPurchase = function() return false end
    local refused = quote("native-quote-refused")
    assert(refused.error == "REJECTED:quote_api" and not NS.Trade.IsBusy())

    auction.StartCommoditiesPurchase, auction.GetQuoteDurationRemaining = originalStart, originalDuration
end

-- Preparing a protected quote drains the watch before requesting a click or starting the native quote.
do
    local function requestClick(id)
        local click = {}
        calls["buy.commodity.start"]({ order_id = id }, {
            allowHardwareClick = true,
            WithHardwareClick = function(_, validate, execute)
                if validate() then
                    click.run = function()
                        assert(validate(), "the hardware callback must still be valid at click time")
                        return execute()
                    end
                end
            end,
        })
        return click.run
    end

    local function startDirectly(id)
        return calls["buy.commodity.start"]({ order_id = id }, {
            allowHardwareClick = false,
            WithHardwareClick = function() error("the direct start must not request a custom click") end,
        })
    end

    local startsBefore, confirmationsBefore, searchesBefore = quoteStarts, confirmations, searchCount
    assert(not requestClick("unprepared-hardware-quote"))
    receipt("watch.start", { items = {{ item_id = 12 }} })
    step()
    assert(searchCount == searchesBefore + 1 and lastSearch.itemID == 12)

    local prepared = quote("hardware-quote-too-expensive", true)
    assert(not prepared.error and not prepared.final and queries["watch.status"]().paused)
    assert(not requestClick("hardware-quote-too-expensive"), "the watch query is still in flight")
    event("COMMODITY_PRICE_UPDATED", 49, 147)
    event("COMMODITY_PRICE_UNAVAILABLE")
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    step()
    assert(not prepared.error and prepared.final and prepared.final.ready_for_click == true)
    assert(quoteStarts == startsBefore and searchesBefore + 1 == searchCount)
    assert(not requestClick("different-hardware-order"))

    local click = assert(requestClick("hardware-quote-too-expensive"))
    event("COMMODITY_PRICE_UPDATED", 49, 147)
    assert(quoteStarts == startsBefore and confirmations == confirmationsBefore)
    local firstStart = click()
    assert(firstStart.started and quoteStarts == startsBefore + 1 and confirmations == confirmationsBefore)
    assert(not requestClick("hardware-quote-too-expensive"), "replaying a start must not queue another click")

    local expensive = quote("hardware-quote-too-expensive")
    assert(not expensive.error and not expensive.final)
    event("COMMODITY_PRICE_UPDATED", 99, 201)
    assert(expensive.error == "REJECTED:price_slippage" and not queries["watch.status"]().paused)
    assert(confirmations == confirmationsBefore)
    assert(quote("hardware-quote-too-expensive").error == "REJECTED:price_slippage")
    assert(quoteStarts == startsBefore + 1 and not requestClick("hardware-quote-too-expensive"))

    local valid = quote("hardware-quote-with-early-response", true)
    assert(valid.final and valid.final.ready_for_click == true)
    local validClick = assert(requestClick("hardware-quote-with-early-response"))
    assert(validClick().started and quoteStarts == startsBefore + 2)
    event("COMMODITY_PRICE_UPDATED", 50, 150)
    local response = quote("hardware-quote-with-early-response")
    assert(response.final and response.final.unit_price == 50 and response.final.total_price == 150)
    local confirm = { order_id = "hardware-quote-with-early-response", quote_token = response.final.quote_token }
    local submitted = receipt("buy.commodity.confirm", confirm)
    assert(submitted.submitted and confirmations == confirmationsBefore + 1)
    event("COMMODITY_PURCHASED", 12, 3)
    assert(submitted.settled.ok and not queries["watch.status"]().paused)

    local directId = "direct-staged-quote"
    local direct = quote(directId, true)
    assert(direct.final and direct.final.ready_for_click and quoteStarts == startsBefore + 2)
    local started = startDirectly(directId)
    assert(started.started and quoteStarts == startsBefore + 3)
    local duplicate = startDirectly(directId)
    assert(not duplicate.started and quoteStarts == startsBefore + 3)
    local pending = quote(directId)
    assert(not pending.error and not pending.final)
    event("COMMODITY_PRICE_UPDATED", 50, 150)
    assert(pending.final and pending.final.total_price == 150 and confirmations == confirmationsBefore + 1)
    event("COMMODITY_PRICE_UNAVAILABLE")
    assert(not queries["watch.status"]().paused)

    local blockedId = "direct-staged-quote-client-blocked"
    local blocked = quote(blockedId, true)
    assert(blocked.final and blocked.final.ready_for_click and queries["watch.status"]().paused)
    local originalStart = auction.StartCommoditiesPurchase
    local cancelsBefore = cancels
    auction.StartCommoditiesPurchase = function(...)
        originalStart(...)
        event("ADDON_ACTION_BLOCKED", "WowBridgeDomains_Auction", "C_AuctionHouse.StartCommoditiesPurchase")
        return false
    end
    assert(startDirectly(blockedId).started and quoteStarts == startsBefore + 4)
    auction.StartCommoditiesPurchase = originalStart
    local rejected = quote(blockedId)
    assert(rejected.error == "REJECTED:quote_client_blocked" and not rejected.final)
    assert(cancels == cancelsBefore and confirmations == confirmationsBefore + 1)
    assert(not NS.Trade.IsBusy() and not queries["watch.status"]().paused)
    receipt("watch.stop")
end

-- Cancellation fallback needs both a removal signal and a later complete owned snapshot.
do
    local originalRows = ownedRows
    local target, other = ownedRows[1], ownedRows[2]
    local oldCancel, oldQuery, oldHasFull = auction.CancelAuction, auction.QueryOwnedAuctions, auction.HasFullOwnedAuctionResults
    local oldNotification, oldStatus = Enum.AuctionHouseNotification, Enum.AuctionStatus
    local notifications = { AuctionRemoved = 1, AuctionSold = 4, AuctionExpired = 5 }
    Enum.AuctionHouseNotification, Enum.AuctionStatus = notifications, { Active = 0, Sold = 1 }
    local complete, submitted, refreshes = true, 0, 0
    auction.CancelAuction = function(id) assert(id == 123); submitted = submitted + 1 end
    auction.QueryOwnedAuctions = function(sorts) assert(type(sorts) == "table"); refreshes = refreshes + 1 end
    auction.HasFullOwnedAuctionResults = function() return complete end

    local function cancelOrder(id)
        local result = receipt("cancel", { order_id = id, auction_id = 123 })
        assert(result.submitted and not result.settled)
        return result
    end
    local function assertUncertain(result)
        assert(not result.settled)
        step(8.1)
        assert(result.settled and not result.settled.ok and result.settled.reason == "TIMEOUT_UNCERTAIN")
    end
    local function genericRemoval()
        event("AUCTION_HOUSE_SHOW_NOTIFICATION", notifications.AuctionRemoved)
    end

    local exact = cancelOrder("cancel-formatted-id")
    event("AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", notifications.AuctionRemoved, "Removed another auction", 125)
    assert(not exact.settled)
    event("AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", notifications.AuctionRemoved, "Removed auction", 123)
    assert(exact.settled.ok and exact.settled.auction_id == 123)

    local removalEvents = {
        { "AUCTION_HOUSE_SHOW_NOTIFICATION", notifications.AuctionRemoved },
        { "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", notifications.AuctionRemoved, "Removed auction" },
    }
    for index, removal in ipairs(removalEvents) do
        ownedRows, complete = originalRows, true
        local result = cancelOrder("cancel-generic-" .. index)
        event(unpack(removal))
        event("OWNED_AUCTIONS_UPDATED")
        assert(not result.settled)

        ownedRows = { other }
        event("OWNED_AUCTIONS_UPDATED")
        assert(not result.settled)
        local previousRefreshes = refreshes
        step(0.35)
        assert(refreshes == previousRefreshes, "owned reconciliation must wait for shared pacing")
        step(0.7)
        assert(not result.settled and refreshes > previousRefreshes)
        complete = false
        event("OWNED_AUCTIONS_UPDATED")
        assert(not result.settled)
        complete = true
        event("OWNED_AUCTIONS_UPDATED")
        assert(result.settled.ok and result.settled.auction_id == 123)
    end

    ownedRows = originalRows
    local disappearance = cancelOrder("cancel-missing-alone")
    ownedRows = { other }
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(disappearance)

    local unknown = cancelOrder("cancel-no-active-row")
    genericRemoval()
    step(0.35)
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(unknown)

    ownedRows, target.status = originalRows, Enum.AuctionStatus.Sold
    local sold = cancelOrder("cancel-already-sold")
    genericRemoval()
    ownedRows = { other }
    step(0.35)
    event("OWNED_AUCTIONS_UPDATED")
    assertUncertain(sold)
    target.status = Enum.AuctionStatus.Active

    local conflicts = {
        { "AUCTION_CANCELED", 125 },
        { "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", notifications.AuctionRemoved, "Other cancelled", 125 },
        { "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", notifications.AuctionSold, "Sold", 123 },
        { "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", notifications.AuctionExpired, "Expired", 123 },
        { "AUCTION_HOUSE_AUCTIONS_EXPIRED", 123 },
    }
    for index, conflict in ipairs(conflicts) do
        ownedRows = originalRows
        local result = cancelOrder("cancel-conflict-" .. index)
        genericRemoval()
        event(unpack(conflict))
        ownedRows = { other }
        step(0.35)
        event("OWNED_AUCTIONS_UPDATED")
        assertUncertain(result)
    end
    assert(submitted == 11)
    ownedRows = originalRows
    auction.CancelAuction, auction.QueryOwnedAuctions, auction.HasFullOwnedAuctionResults = oldCancel, oldQuery, oldHasFull
    Enum.AuctionHouseNotification, Enum.AuctionStatus = oldNotification, oldStatus
end

-- Read RPCs must ignore unrelated results, consume native pages and wait for full owned data.
local quoteRead = call("scan.commodity", { item_id = 12, max_tiers = 1 })
step(4)
event("COMMODITY_SEARCH_RESULTS_UPDATED", 13)
assert(not quoteRead.final)
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
assert(#quoteRead.final == 4 and quoteRead.final[1] == 12 and quoteRead.final[3] == 9 and #quoteRead.final[4] == 1)

-- Commodity details keep native rows separate and complete the last price across pages.
commodityRows = {
    { unitPrice = 5, quantity = 5, auctionID = 101, owners = { "SellerA" }, totalNumberOfOwners = 2,
        timeLeftSeconds = 60 },
}
local moreCommodityQueries = 0
auction.GetCommoditySearchResultsQuantity = function() return 12 end
auction.HasFullCommoditySearchResults = function() return #commodityRows == 3 end
auction.RequestMoreCommoditySearchResults = function()
    moreCommodityQueries = moreCommodityQueries + 1
    return false
end
local details = call("scan.commodity", { item_id = 12, max_tiers = 1, include_details = true })
step()
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
assert(#details.batches == 0 and not details.final)
step()
assert(moreCommodityQueries == 1)
commodityRows[2] = { unitPrice = 5, quantity = 3, auctionID = 102, timeLeftSeconds = 99999 }
commodityRows[3] = { unitPrice = 6, quantity = 4 }
event("COMMODITY_SEARCH_RESULTS_ADDED", 12)
local levels = details.batches[1].levels
assert(#levels == 2 and levels[1][3] == 101 and levels[1][4] == 2 and levels[1][5][1] == "SellerA")
assert(levels[1][6] == 60 and levels[2][3] == 102 and levels[2][6] == nil)
assert(details.final[4][1][2] == 8 and details.final[5] == 2 and details.final[6] == true)

local detailWatch = receipt("watch.start", {
    items = {{ item_id = 12, top_n = 2 }}, include_details = true, diff_only = true,
})
assert(detailWatch.started)
step()
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
local book = pushed[#pushed]
assert(#book == 9 and book[7][1][2] == 8 and book[8][1][5][1] == "SellerA" and book[8][2][3] == 102)
assert(NS.Read.active.commodityBestAsks[12] == 5)
local bookCount = #pushed
commodityRows[1].timeLeftSeconds = 59
step()
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
assert(#pushed == bookCount and queries["watch.status"]().skipped_unchanged == 1)
commodityRows[1].owners[1] = "SellerE"
commodityRows[1].timeLeftSeconds = 58
step()
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
assert(#pushed == bookCount + 1 and pushed[#pushed][8][1][5][1] == "SellerE"
    and book[8][1][5][1] == "SellerA")
receipt("watch.stop")

-- Hot watch preserves native row selection, sorts prices, and aggregates all selected equal-price rows.
do
    local oldRows = commodityRows
    commodityRows = {
        { unitPrice = 7, quantity = 3, auctionID = 111 },
        { unitPrice = 5, quantity = 2, auctionID = 112 },
        { unitPrice = 7, quantity = 1, auctionID = 113 },
        { unitPrice = 8, quantity = 6, auctionID = 114 },
    }
    receipt("watch.start", { items = {{ item_id = 12, top_n = 3 }}, include_details = true })
    step()
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    local current = pushed[#pushed]
    assert(#current[7] == 2 and current[7][1][1] == 5 and current[7][2][2] == 4)
    assert(#current[8] == 3 and current[8][1][3] == 112 and current[8][2][3] == 111 and current[8][3][3] == 113)
    receipt("watch.stop")
    commodityRows = oldRows

    receipt("watch.start", { items = {{ item_id = 12 }} })
    step()
    local sends, framesBefore = searchCount, #pushed
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 13)
    event("AUCTION_HOUSE_THROTTLED_MESSAGE_RESPONSE_RECEIVED")
    step(0.35)
    local watched = NS.Read.active.scheduler
    assert(watched:InFlight() and searchCount == sends and #pushed == framesBefore)
    step(0.1)
    assert(not watched:InFlight() and searchCount == sends and #pushed == framesBefore)
    step(0.65)
    assert(watched:InFlight() and searchCount == sends + 1)

    step(4.4)
    assert(watched:InFlight() and searchCount == sends + 1)
    step(0.15)
    assert(watched:InFlight() and searchCount == sends + 2)
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    receipt("watch.stop")

    receipt("watch.start", { items = {{ item_id = 12 }} })
    step()
    sends = searchCount
    event("AUCTION_HOUSE_THROTTLED_MESSAGE_DROPPED")
    step(1.1)
    assert(searchCount == sends)
    step(0.45)
    assert(searchCount == sends + 1)
    for index = 1, 6 do
        event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
        if index < 6 then step(1.55) end
    end
    assert(searchCount == sends + 6)
    step(1.2)
    assert(searchCount == sends + 6)
    step(0.18)
    assert(searchCount == sends + 7)
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    receipt("watch.stop")
end

-- The next auction house may watch the same item before an old native reply arrives.
do
    receipt("watch.start", { items = {{ item_id = 12 }}, diff_only = true })
    step()
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    local hordeBook = pushed[#pushed]
    local hordeSession = states.status()[12]
    assert(hordeBook[9][1] == "horde" and hordeBook[9][2] == hordeSession)

    step()
    local framesBefore, sends = #pushed, searchCount
    event("AUCTION_HOUSE_CLOSED")
    assert(states.status()[12] == 0 and NS.Operations:HasRead())
    subzone = "Booty Bay"
    event("AUCTION_HOUSE_SHOW")
    local neutralSession = states.status()[12]
    assert(states.status()[11] == 3 and neutralSession > hordeSession)
    event("AUCTION_HOUSE_THROTTLED_MESSAGE_RESPONSE_RECEIVED")
    event("AUCTION_HOUSE_THROTTLED_MESSAGE_DROPPED")
    step(1.1)
    assert(NS.Operations:HasRead() and searchCount == sends, "unkeyed signals must not let a new watch overtake the old request")
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    assert(#pushed == framesBefore and not NS.Operations:HasRead())
    assert(NS.Read.active.commodityBestAsks[12] == nil, "old data must not calibrate the new market")

    step()
    assert(searchCount == sends + 1)
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    local neutralBook = pushed[#pushed]
    assert(#pushed == framesBefore + 1 and neutralBook[9][1] == "neutral" and neutralBook[9][2] == neutralSession)
    assert(neutralBook[7][1][1] == hordeBook[7][1][1], "identical prices must publish in a new session")

    step()
    event("AUCTION_HOUSE_CLOSED")
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    assert(#pushed == framesBefore + 1 and not NS.Operations:HasRead(), "drain the old reply while still closed")
    event("AUCTION_HOUSE_SHOW")
    local reopenedSession = states.status()[12]
    step()
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    assert(#pushed == framesBefore + 2 and pushed[#pushed][9][1] == "neutral")
    assert(reopenedSession > neutralSession and pushed[#pushed][9][2] == reopenedSession)

    -- If the old reply never arrives, the original deadline lets the new session resume.
    step()
    sends = searchCount
    event("AUCTION_HOUSE_CLOSED")
    event("AUCTION_HOUSE_SHOW")
    step(4.4)
    assert(searchCount == sends)
    step(0.15)
    assert(searchCount == sends + 1)
    event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
    assert(#pushed == framesBefore + 3 and pushed[#pushed][9][2] == states.status()[12])

    receipt("watch.stop")
    event("AUCTION_HOUSE_CLOSED")
    subzone = "Orgrimmar"
    event("AUCTION_HOUSE_SHOW")
end

local key = { itemID = 15, itemLevel = 20, itemSuffix = -2, battlePetSpeciesID = 0 }
local listings = {
    { itemKey = key, auctionID = 200, itemLink = "|Hitem:15:::::::::::0:2:8034:1509|h[Item]|h",
        owners = { "SellerB", "SellerC" }, totalNumberOfOwners = 3, minBid = 123, timeLeftSeconds = 900 },
}
local moreItemQueries = 0
auction.GetNumItemSearchResults = function() return #listings end
auction.GetItemSearchResultInfo = function(_, i) return listings[i] end
auction.HasFullItemSearchResults = function() return #listings == 2 end
auction.RequestMoreItemSearchResults = function()
    moreItemQueries = moreItemQueries + 1
    return false
end
local item = call("scan.item", { item_id = 15, item_level = 20, item_suffix = -2 })
step()
event("ITEM_SEARCH_RESULTS_UPDATED", { itemID = 15, itemLevel = 21, itemSuffix = -2 })
assert(#item.batches == 0)
event("ITEM_SEARCH_RESULTS_UPDATED", key)
local listing = item.batches[1].listings[1]
assert(listing.bonus_ids[2] == 1509 and listing.bonus_sig == "15:::::::::::0:2:8034:1509")
assert(listing.owner_name == "SellerB" and listing.owners[2] == "SellerC" and listing.total_owners == 3)
assert(listing.qty == 1 and listing.min_bid == 123 and listing.time_left_seconds == 900 and listing.server_ts == 777)
step()
assert(moreItemQueries == 1)
listings[2] = { itemKey = key, auctionID = 201, quantity = 2, buyoutAmount = 100 }
event("ITEM_SEARCH_RESULTS_ADDED", key)
assert(item.batches[2].listings[1].auction_id == 201 and item.final.total_rows == 2)

local moreBrowseQueries, browseComplete = 0, false
local browseRow = { itemKey = key, minPrice = 500, totalQuantity = 3 }
auction.SendBrowseQuery = function(query)
    assert(query.searchString == "item" and query.filters[1] == 1 and query.itemClassFilters[1].classID == 4)
end
auction.GetBrowseResults = function() return { browseRow } end
auction.HasFullBrowseResults = function() return browseComplete end
auction.RequestMoreBrowseResults = function() moreBrowseQueries = moreBrowseQueries + 1 end
local browse = call("scan.browse", { search_text = "item", filters = { 1 }, category = 4 })
step()
event("AUCTION_HOUSE_BROWSE_RESULTS_UPDATED")
assert(browse.batches[1].page == 1 and browse.batches[1].results[1].item_key.item_suffix == -2)
step()
assert(moreBrowseQueries == 1)
browseComplete = true
event("AUCTION_HOUSE_BROWSE_RESULTS_ADDED", { browseRow, { itemKey = { itemID = 12 } } })
assert(#browse.batches[2].results == 1 and browse.final.total_rows == 2 and browse.final.complete)

browseComplete = false
local boundedBrowse = call("scan.browse", { search_text = "item", filters = { 1 }, category = 4, max_pages = 1 })
step()
event("AUCTION_HOUSE_BROWSE_RESULTS_UPDATED")
assert(boundedBrowse.final.total_rows == 1 and boundedBrowse.final.complete == false)

local fullBrowse = call("scan.browse", { search_text = "item", filters = { 1 }, category = 4, max_pages = 0 })
step()
event("AUCTION_HOUSE_BROWSE_RESULTS_UPDATED")
for page = 2, 6 do
    assert(not fullBrowse.final)
    step()
    browseComplete = page == 6
    event("AUCTION_HOUSE_BROWSE_RESULTS_ADDED", { { itemKey = { itemID = 100 + page } } })
end
assert(moreBrowseQueries == 6 and #fullBrowse.batches == 6)
assert(fullBrowse.final.total_rows == 6 and fullBrowse.final.complete)

-- A write can reserve the lane during a browse response, then take it before the next page.
browseComplete = false
local preemptedBrowse = call("scan.browse", { search_text = "item", filters = { 1 }, category = 4, max_pages = 0 })
step()
local browseWriter = {}
assert(NS.Operations:HasRead() and NS.Operations:HoldTrade(browseWriter))
assert(not NS.Operations:CanTrade(browseWriter, false) and not preemptedBrowse.error)
event("AUCTION_HOUSE_BROWSE_RESULTS_UPDATED")
assert(not NS.Operations:HasRead() and #preemptedBrowse.batches == 1)
event("AUCTION_HOUSE_BROWSE_RESULTS_ADDED", { { itemKey = { itemID = 199 } } })
step()
assert(preemptedBrowse.error == "BUSY:preempted_by_trade" and not preemptedBrowse.final)
assert(moreBrowseQueries == 6 and #preemptedBrowse.batches == 1 and NS.Operations:CanTrade(browseWriter, false))
NS.Operations:ReleaseTrade(browseWriter)

local ownedComplete, ownedQueries = false, 0
auction.HasFullOwnedAuctionResults = function() return ownedComplete end
auction.QueryOwnedAuctions = function(sorts)
    assert(type(sorts) == "table")
    ownedQueries = ownedQueries + 1
end
local owned = call("owned.list", {})
step()
event("OWNED_AUCTIONS_UPDATED")
assert(ownedQueries == 1 and not owned.final)
ownedComplete = true
event("OWNED_AUCTIONS_UPDATED")
assert(owned.batches[1].auctions[1][8].item_id == 15 and owned.final.complete)
ownedComplete = false
local cache = call("owned.list", { refresh = false })
queued = 65
step()
assert(#cache.batches == 0 and not cache.final)
queued = 0
step()
assert(#cache.batches == 1 and cache.final.total_rows == #ownedRows)
assert(ownedQueries == 1 and not cache.final.complete)
auction.GetNumBids = function() return 1 end
auction.GetBidInfo = function() return { itemKey = key, auctionID = 99, bidAmount = 88 } end
auction.QueryBids = function(sorts, ids)
    assert(type(sorts) == "table" and #ids == 1 and ids[1] == 99)
end
local bids = call("bids.list", {})
step()
event("BIDS_UPDATED")
assert(bids.batches[1].auctions[1][1] == 99 and bids.final.total_rows == 1)

-- Full scan batches exercise zero-based row extraction and cooldown.
local oldServerTime, oldSavedVariables = GetServerTime, WowDomainsDB
local clockEpoch, wallOffset = 1800000000, 0
function GetServerTime() return clockEpoch + math.floor(time + wallOffset) end
local enabledApps = { ["demo.phase1"] = true }
WowDomainsDB = { enabledApps = enabledApps }
local data = { { 15, 3, 60 }, { 15, 2, 30 }, { 12, 1, 0 }, { 82800, 2, 50 } }
local replicateCalls = 0
auction.ReplicateItems = function() replicateCalls = replicateCalls + 1 end
auction.GetNumReplicateItems = function() return #data end
auction.GetReplicateItemInfo = function(index)
    local row = data[index+1]
    return "item", nil, row[2], nil, nil, nil, nil, 1, nil, row[3], nil, nil, nil, "SellerD", "SellerD-Realm", nil, row[1]
end
auction.GetReplicateItemTimeLeft = function() return 2 end
NS.Read.active.commodityBestAsks[15] = 16
local dump = call("dump.market", { exclude_pets = true, top_levels = 1, batch_size = 1 })
assert(states.status()[8] == 1 and replicateCalls == 0)
step(4)
assert(states.status()[8] == 2 and replicateCalls == 1)
local savedReplicateAt = WowDomainsDB.auctionLastReplicateAt
assert(savedReplicateAt == GetServerTime() and WowDomainsDB.enabledApps == enabledApps)

-- A trade may queue during the native copy and run ahead of local snapshot processing.
local savedOwnedRows = ownedRows
ownedRows = { { auctionID = 123, itemKey = { itemID = 15 }, status = 0 } }
local beforeCancel = cancelCount
local queuedWrite = call("trade.prepare", {
    op = "cancel", order_id = "cancel-during-dump", auction_id = 123, expected_item_id = 15,
})
step()
assert(not queuedWrite.error and not queuedWrite.final and cancelCount == beforeCancel)
assert(queries["operations.status"]().read_in_flight and queries["operations.status"]().trade_pending)
event("REPLICATE_ITEM_LIST_UPDATE")
local processing = states.status()
assert(processing[8] == 3 and processing[9] == 0 and processing[10] == 4)
step()
assert(queuedWrite.final.write_token and not queries["operations.status"]().read_in_flight and #dump.batches == 0)
local writeRequest = {
    order_id = "cancel-during-dump", auction_id = 123, expected_item_id = 15, write_token = queuedWrite.final.write_token,
}
local cancelled = receipt("cancel", writeRequest)
assert(cancelled.submitted and cancelCount == beforeCancel + 1)
step()
assert(#dump.batches == 0 and not dump.final and states.status()[9] == 0)
event("AUCTION_CANCELED", 123)
assert(cancelled.settled.ok and receipt("cancel", writeRequest).settled.ok and cancelCount == beforeCancel + 1)
ownedRows = savedOwnedRows

step()
step()
local sending = states.status()
assert(sending[8] == 4 and sending[9] == 4 and sending[10] == 4)
step()
assert(dump.final.raw_count == 4 and dump.final.item_count == 1)
local snap = dump.batches[1][1]
assert(snap[1] == 15 and snap[2] == 15 and snap[3] == 5 and snap[4] == 2 and snap[5][1][2] == 2)
assert(snap[6] == 15 and snap[7] == 20 and snap[8] == 2 and #snap[9] == 1 and snap[9][1][1] == 15)
assert(call("dump.market").error:match("^REJECTED:replicate_cooldown:"))

-- In-session time stays monotonic, while an addon remount must use the persisted server timestamp.
local monotonicRemaining = states.status()[3]
wallOffset = 1200
assert(states.status()[3] == monotonicRemaining)
wallOffset = 0
cleanRead()
assert(loadfile(root .. "WowBridgeDomains_Auction/Replicate.lua"))("WowBridgeDomains_Auction", NS)
cleanRead = NS.Read.Mount(app)
assert(states.status()[3] > 0 and call("dump.market").error:match("^REJECTED:replicate_cooldown:"))
assert(replicateCalls == 1)
step(899 - (GetServerTime() - savedReplicateAt))
assert(states.status()[3] == 1 and call("dump.market").error:match("^REJECTED:replicate_cooldown:"))
assert(replicateCalls == 1)
step(1)
assert(states.status()[3] == 0)
local raw = call("dump.market", { mode = "raw", include_details = true })
step()
assert(replicateCalls == 2 and WowDomainsDB.auctionLastReplicateAt == GetServerTime())
event("REPLICATE_ITEM_LIST_UPDATE")
step()
step()
assert(raw.final and raw.batches[1][1][5] == 2 and raw.batches[1][1][6] == "SellerD"
    and raw.batches[1][1][7] == "SellerD-Realm")

-- Different stalled phases have distinct outcomes and only native dispatch consumes cooldown.
do
    step(901)
    local scheduler = NS.Read.active.scheduler
    local originalInFlight = scheduler.InFlight
    scheduler.InFlight = function() return true end
    local undispatched = call("dump.market")
    step(20.1)
    assert(undispatched.error == "TIMEOUT:replicate_dispatch" and replicateCalls == 2)
    scheduler.InFlight = originalInFlight

    local noResponse = call("dump.market")
    step()
    step(89.5)
    assert(not noResponse.error and not noResponse.final and states.status()[8] == 2)
    step(0.6)
    assert(noResponse.error == "TIMEOUT:replicate_response" and replicateCalls == 3)
    assert(NS.Replicate.Cooldown() > 0)

    step(901)
    local stalled = call("dump.market")
    step()
    event("REPLICATE_ITEM_LIST_UPDATE")
    local originalProfile, profiled = debugprofilestop, 0
    debugprofilestop = function()
        profiled = profiled + 5
        return profiled
    end
    step()
    assert(not stalled.error and states.status()[9] == 0)
    step(20.1)
    debugprofilestop = originalProfile
    assert(stalled.error == "TIMEOUT:replicate_processing" and replicateCalls == 4)

    step(901)
    local saturated = call("dump.market", { mode = "raw" })
    step()
    event("REPLICATE_ITEM_LIST_UPDATE")
    queued = 65
    step()
    assert(not saturated.error and #saturated.batches == 0)
    step(20.1)
    queued = 0
    assert(saturated.error == "TIMEOUT:transport_queue" and replicateCalls == 5)
end

-- One enable command drives repeated snapshots with no subsequent uplink.
do
    local previousRealm, previousUnitName = GetRealmName, UnitName
    local previousSubZone, previousFaction = GetSubZoneText, UnitFactionGroup
    GetRealmName = function() return "Forever" end
    UnitName = function() return "WatchPlayer" end
    GetSubZoneText = function() return "Booty Bay" end
    UnitFactionGroup = function() return "Horde" end
    local owner = { owner = "test-agent", mode = "aggregate" }
    data = { { 15, 16, 120 }, { 15, 2, 106 }, { 15, 2, 102 }, { 15, 2, 104 }, { 15, 1, 100 }, { 15, 1, 100 } }

    local function checkScheduledAggregate(row)
        assert(row[1] == 15 and row[2] == 100 and row[3] == 24 and row[4] == 6)
        assert(#row[5] == 5 and row[5][1][1] == 100 and row[5][1][2] == 2)
        assert(row[6] == 104 and row[7] == 120 and row[8] == 2)
        assert(#row[9] == 2 and row[9][1][1] == 101 and row[9][1][2] == 4)
        assert(row[9][2][1] == 105 and row[9][2][2] == 4, "the bucket crossing 25% must remain whole")
    end

    event("AUCTION_HOUSE_CLOSED")
    assert(not next(NS.Read.active.commodityBestAsks))
    local initialRevision = states.status()[13].revision
    local enabled = receipt("dump.schedule.start", owner)
    assert(enabled.enabled and enabled.interval_seconds == 930 and not enabled.running)
    assert(enabled.revision > initialRevision and enabled.revision == states.status()[13].revision)
    assert(states.status()[13].owner == owner.owner and states.status()[13].enabled)
    assert(receipt("dump.schedule.start", owner).revision == enabled.revision)
    checkError("dump.schedule.stop", { owner = "other-agent" }, "BUSY", "schedule_owner")
    step(30)
    assert(replicateCalls == 5 and #scheduledFrames == 0)

    -- A reload with the AH closed exposes the restored timer without a Bridge query.
    local isShown = AuctionHouseFrame.IsShown
    AuctionHouseFrame.IsShown = function() return false end
    cleanRead()
    WowDomainsDB.auctionReplicateBuyoutPerUnit = nil
    assert(loadfile(root .. "WowBridgeDomains_Auction/Replicate.lua"))("WowBridgeDomains_Auction", NS)
    assert(loadfile(root .. "WowBridgeDomains_Auction/DumpSchedule.lua"))("WowBridgeDomains_Auction", NS)
    cleanRead = NS.Read.Mount(app)
    AuctionHouseFrame.IsShown = isShown
    local restored = states.status()[13]
    assert(states.status()[12] == 0 and restored.enabled and restored.owner == owner.owner)
    assert(restored.next_due_at == enabled.next_due_at and restored.revision >= enabled.revision)

    event("AUCTION_HOUSE_SHOW")
    step()
    assert(replicateCalls == 5, "the timer must respect the native replication cooldown")
    step(states.status()[3] + 1)
    step()
    assert(replicateCalls == 6 and states.status()[13].running)
    local firstDispatch = time
    local dueAt = WowDomainsDB.auctionDumpSchedule.next_due_at
    assert(dueAt == GetServerTime() + 930)
    assert(states.status()[13].next_due_at == dueAt)
    event("REPLICATE_ITEM_LIST_UPDATE")
    rejectScheduledRows = true
    step()
    step()
    assert(#scheduledFrames == 1 and scheduledFrames[1].kind == "start")
    assert(scheduledFrames[1].market_house == "neutral" and scheduledFrames[1].realm == "Forever"
        and scheduledFrames[1].character == "WatchPlayer")
    rejectScheduledRows = false
    step()
    step()
    step()
    assert(#scheduledFrames == 3 and scheduledFrames[2].kind == "rows" and scheduledFrames[3].kind == "finish")
    assert(scheduledFrames[1].sequence == 0 and scheduledFrames[2].sequence == 1 and scheduledFrames[3].sequence == 2)
    assert(scheduledFrames[3].summary.raw_count == #data and scheduledFrames[3].summary.item_count == #scheduledFrames[2].rows)
    assert(states.status()[13].last_dump_at == scheduledFrames[3].summary.replicated_at)
    checkScheduledAggregate(scheduledFrames[2].rows[1]) -- Default per-unit with no reference price yet.

    -- The next run can still discover per-stack buyout once a live unit quote is available.
    NS.Read.active.commodityBestAsks[15] = 100
    for _, auctionRow in ipairs(data) do auctionRow[3] = auctionRow[3] * auctionRow[2] end
    step(firstDispatch + 928 - time)
    step()
    assert(replicateCalls == 6 and states.status()[3] == 0, "the schedule is 930 seconds, not the native 900-second cooldown")
    step(2)
    step()
    assert(replicateCalls == 7, "the second snapshot must dispatch without an Agent command")
    local disabled = receipt("dump.schedule.stop", owner)
    assert(not disabled.enabled and disabled.running and disabled.finishing_in_flight)
    assert(disabled.revision > restored.revision and states.status()[13].revision == disabled.revision)
    assert(states.status()[13].finishing_in_flight and not states.status()[13].enabled)
    event("REPLICATE_ITEM_LIST_UPDATE")
    step()
    step()
    step()
    assert(#scheduledFrames == 6 and scheduledFrames[6].kind == "finish"
        and scheduledFrames[6].run_id ~= scheduledFrames[3].run_id)
    checkScheduledAggregate(scheduledFrames[5].rows[1])
    step(1000)
    assert(replicateCalls == 7 and not states.status()[13].running)

    -- Stopping before the native request is sent drops the reserved read, with no cooldown or partial stream.
    receipt("dump.schedule.start", owner)
    step()
    assert(states.status()[8] == 1 and not states.status()[13].running)
    receipt("dump.schedule.stop", owner)
    step()
    assert(replicateCalls == 7 and states.status()[3] == 0 and #scheduledFrames == 6)

    -- The legacy depth cap holds even when 32 buckets do not cover a quarter of quantity.
    data = {}
    for price = 1100, 4300, 100 do data[#data + 1] = { 15, 1, price } end
    data[#data + 1] = { 15, 2000, 2000 * 1000000 }
    local capped = call("dump.market", { top_levels = 0 })
    step()
    event("REPLICATE_ITEM_LIST_UPDATE")
    step()
    step()
    step()
    local cappedRow = capped.batches[1][1]
    assert(capped.final.raw_count == 34 and cappedRow[2] == 1100 and cappedRow[3] == 2033)
    assert(#cappedRow[5] == 0 and cappedRow[6] == 1000000 and cappedRow[7] == 1000000 and cappedRow[8] == 1)
    assert(#cappedRow[9] == 32 and cappedRow[9][1][1] == 1100 and cappedRow[9][32][1] == 4200)
    -- When GetRealmName/GetNormalizedRealmName return empty (e.g. _forever_ 1.60), fall back cleanly.
    local prevNorm, prevFull, prevRealmID, prevGUID = GetNormalizedRealmName, UnitFullName, GetRealmID, UnitGUID
    GetRealmName = function() return "" end
    GetNormalizedRealmName = function() return "" end
    UnitFullName = function() return "WatchPlayer", "Marketone" end
    GetRealmID = function() return 95 end
    UnitGUID = function() return "Player-95-00ABCDEF" end
    assert(WowDomains.Util.RealmName() == "Marketone")
    UnitFullName = function() return "WatchPlayer", "" end
    assert(WowDomains.Util.RealmName() == "95")
    GetRealmID = function() return 0 end
    assert(WowDomains.Util.RealmName() == "95")
    UnitGUID = function() return "Player-0-00ABCDEF" end
    assert(WowDomains.Util.RealmName() == "")
    GetRealmID = function() return 95 end
    data = { { 15, 2, 100 } }
    receipt("dump.schedule.start", owner)
    step(1000)
    step()
    assert(replicateCalls == 9 and states.status()[13].running)
    event("REPLICATE_ITEM_LIST_UPDATE")
    step()
    step()
    step()
    assert(#scheduledFrames == 9 and scheduledFrames[7].kind == "start" and scheduledFrames[7].realm == "95")
    assert(scheduledFrames[9].kind == "finish")
    receipt("dump.schedule.stop", owner)
    GetNormalizedRealmName, UnitFullName, GetRealmID, UnitGUID = prevNorm, prevFull, prevRealmID, prevGUID
    GetRealmName, UnitName = previousRealm, previousUnitName
    GetSubZoneText, UnitFactionGroup = previousSubZone, previousFaction
end
GetServerTime, WowDomainsDB = oldServerTime, oldSavedVariables

-- Ambiguous shutdown preserves the order receipt but never resubmits it.
c.order_id = "cancel-unmounted"
local beforeUnmount = cancelCount
local submitted = receipt("cancel", c)
cleanTrade()
assert(submitted.settled.reason == "TIMEOUT_UNCERTAIN:capability_stopped")
cleanTrade = NS.Trade.Mount(app)
assert(receipt("cancel", c).settled.reason == "TIMEOUT_UNCERTAIN:capability_stopped" and cancelCount == beforeUnmount + 1)

event("CHAT_MSG_SYSTEM", "Sold |Hitem:15|h[Bag]|h.")
assert(events[#events][1] == "sold" and events[#events][2].item_name == "Bag" and events[#events][2].item_id == 15)
event("CHAT_MSG_SYSTEM", "Expired Bag.")
assert(events[#events][1] == "outbid" and events[#events][2].kind == "expired")
event("AUCTION_HOUSE_CLOSED")
assert(states.status()[1] % 2 == 0)
local noticesBefore = #events
event("AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", Enum.AuctionHouseNotification.AuctionSold,
    "|Hitem:12|h[Ore]|h", 999)
assert(#events == noticesBefore + 1 and events[#events][1] == "sold"
    and events[#events][2].item_name == "Ore" and events[#events][2].item_id == 12
    and events[#events][2].auction_id == 999)
event("CHAT_MSG_SYSTEM", "Sold Ore.")
assert(#events == noticesBefore + 1)
event("AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", Enum.AuctionHouseNotification.AuctionSold, "Ore", 1000)
assert(#events == noticesBefore + 2 and events[#events][2].auction_id == 1000)
assert(call("scan.commodity", { item_id = 12 }).error == "UNREADABLE:ah_closed")
cleanTrade()
cleanRead()
for _, frame in ipairs(frames) do assert(not frame.OnEvent and not frame.OnUpdate and not next(frame.events)) end
assert(boosts == 0 and #logs == 0, table.concat(logs, "\n"))
print("auction read, watch, dump and trade Lua 5.1 integration checks passed")

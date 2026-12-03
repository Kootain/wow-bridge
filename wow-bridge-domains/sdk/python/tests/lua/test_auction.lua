-- From the repository root: lua sdk/python/tests/lua/test_auction.lua
-- Or pass the repository root as the first argument.
local root = ((arg and arg[1]) or ".") .. "/addon/"
unpack = unpack or table.unpack
local NS = {}
local time, frames, boosts, queued = 100, {}, 0, 0
local money, combat, ready = 50000, false, true
local nativeQuoteShown, bagItemGUID = false, "Item-original"
local logs = {}
function GetTime() return time end
function GetServerTime() return 777 end
function GetMoney() return money end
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
local app = {
    HandleStreamCall = function(_, key, fn) streams[key] = fn end,
    HandleCall = function(_, key, fn) calls[key] = fn end,
    HandleQuery = function(_, key, fn) queries[key] = fn end,
    State = function(_, key, fn) states[key] = fn end,
    Emit = function(_, key, payload) events[#events+1] = { key, payload } end,
    Stream = function(_, key, payload, opts)
        assert(key == "book.depth" and opts.mode == "ordered")
        pushed[#pushed+1] = payload
        return true
    end,
}

local lastSearch, searchCount, cancels, confirmations = nil, 0, 0, 0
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
    StartCommoditiesPurchase = function(item, qty) assert(item == 12 and qty == 3) end,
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
for _, file in ipairs({ "Rows.lua", "Scheduler.lua", "Replicate.lua", "Queries.lua", "Read.lua", "Trade.lua" }) do
    assert(loadfile(root .. "WowBridgeDomains_Auction/" .. file))("WowBridgeDomains_Auction", NS)
end
local cleanRead, cleanTrade = NS.Read.Mount(app), NS.Trade.Mount(app)
local function step(dt)
    time = time + (dt or 1.1)
    for _, frame in ipairs(frames) do if frame.OnUpdate then frame:OnUpdate() end end
end
local function event(name, ...)
    for _, frame in ipairs(frames) do if frame.events[name] then frame:OnEvent(name, ...) end end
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
local function receipt(key, params)
    local result, status = calls[key](params)
    assert(not status, (status or "") .. ":" .. tostring(result.error))
    return result
end
local function checkError(key, params, wantedStatus, wantedReason)
    local result, status = calls[key](params)
    assert(status == wantedStatus and result.error == wantedReason,
        key .. " returned " .. tostring(status) .. ":" .. tostring(result.error))
end
local function quote(id)
    return call("buy.commodity.quote", { order_id = id, item_id = 12, qty = 3, max_unit_price = 100,
        max_total_price = 200 })
end

-- Control-plane reads and a non-blocking, ordered watch stream.
local watch = receipt("watch.start", { items = {
    { item_id = 12, weight = 5 }, { item_id = 13, weight = 3 }, { item_id = 14, weight = 2 }, { item_id = 15, weight = 1 },
} })
assert(watch.cycle_len == 11 and #watch.schedule_preview == 11)
for i = 1, 11 do assert(watch.schedule_preview[i] ~= watch.schedule_preview[i % 11 + 1]) end
step()
assert(lastSearch.itemID == 12)
local inFlight = quote("while-watch-inflight")
assert(inFlight.error == "BUSY:auction_query")
event("COMMODITY_SEARCH_RESULTS_UPDATED", 12)
assert(#pushed == 1 and #pushed[1] == 7 and pushed[1][1] == 12 and pushed[1][5] == 9)

-- Read/watch remain paused for an open quote. Quotes respect both price ceilings.
local expensive = quote("expensive")
assert(not expensive.final and not expensive.error)
assert(states.status()[7] == 4 and queries["watch.status"]().paused)
local blocked = call("scan.commodity", { item_id = 12 })
assert(blocked.error and blocked.error:find("BUSY"))
step()
assert(searchCount == 1)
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

-- Checkout waits for a search slot, then confirms the native quote before it expires.
do
    local originalStart = auction.StartCommoditiesPurchase
    local originalDuration = auction.GetQuoteDurationRemaining
    local starts, beforeConfirm, nativeRemaining = 0, confirmations, 5
    auction.StartCommoditiesPurchase = function(item, quantity)
        assert(ready, "quote must wait for global readiness before sending the native request")
        originalStart(item, quantity)
        starts = starts + 1
    end
    auction.GetQuoteDurationRemaining = function() return nativeRemaining end

    ready = false
    local waiting = quote("quote-after-throttle")
    assert(not waiting.error and not waiting.final and starts == 0)
    event("COMMODITY_PRICE_UPDATED", 49, 147)
    event("COMMODITY_PRICE_UNAVAILABLE")
    event("COMMODITY_PRICE_UNAVAILABLE_SELF_FOUND")
    step(0.35)
    assert(not waiting.error and not waiting.final and starts == 0)

    ready = true
    step(0.35)
    assert(not waiting.error and not waiting.final and starts == 1)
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
    local throttled = quote("quote-throttle-timeout")
    step(8.1)
    assert(throttled.error == "BUSY:throttled" and not NS.Trade.IsBusy())
    assert(starts == 3 and cancels == beforeCancels)
    ready = true

    auction.StartCommoditiesPurchase, auction.GetQuoteDurationRemaining = originalStart, originalDuration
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
assert(#book == 8 and book[7][1][2] == 8 and book[8][1][5][1] == "SellerA" and book[8][2][3] == 102)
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
local dump = call("dump.market", { exclude_pets = true, top_levels = 1, batch_size = 1 })
assert(states.status()[8] == 1 and replicateCalls == 0)
step(4)
assert(states.status()[8] == 2 and replicateCalls == 1)
local savedReplicateAt = WowDomainsDB.auctionLastReplicateAt
assert(savedReplicateAt == GetServerTime() and WowDomainsDB.enabledApps == enabledApps)
event("REPLICATE_ITEM_LIST_UPDATE")
local processing = states.status()
assert(processing[8] == 3 and processing[9] == 0 and processing[10] == 4)
step()
step()
local sending = states.status()
assert(sending[8] == 4 and sending[9] == 4 and sending[10] == 4)
step()
assert(dump.final.raw_count == 4 and dump.final.item_count == 1)
local snap = dump.batches[1][1]
assert(snap[1] == 15 and snap[2] == 15 and snap[3] == 5 and snap[4] == 2 and snap[5][1][2] == 2)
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
GetServerTime, WowDomainsDB = oldServerTime, oldSavedVariables

-- Ambiguous shutdown preserves the order receipt but never resubmits it.
c.order_id = "cancel-unmounted"
local submitted = receipt("cancel", c)
cleanTrade()
assert(submitted.settled.reason == "TIMEOUT_UNCERTAIN:capability_stopped")
cleanTrade = NS.Trade.Mount(app)
assert(receipt("cancel", c).settled.reason == "TIMEOUT_UNCERTAIN:capability_stopped" and cancelCount == 3)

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

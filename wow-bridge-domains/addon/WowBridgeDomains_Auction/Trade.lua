local _, NS = ...

local Trade = {}
Trade.__index = Trade
NS.Trade = Trade

-- Enable individual methods here if the client requires a separate hardware click.
local USE_HARDWARE_CLICK_FALLBACK = {}
local ORDER_TTL, CONFIRM_TTL, RESULT_TIMEOUT = 60, 5, 8
local ARM_TTL, RESERVATION_WAIT_TTL, RESERVATION_PROGRESS = 12, 35, 3
local COMMODITY_SUCCESS_GRACE = 0.2
local OWNED_REFRESH_DELAY = 0.25
local POST_REFRESH_DELAY = RESULT_TIMEOUT / 2
local MAX_INTEGER = 9007199254740991
local orders = {} -- Survives hot remounts.
local nextToken = 0
local EVENTS = {
    "AUCTION_HOUSE_SHOW", "AUCTION_HOUSE_CLOSED", "PLAYER_REGEN_DISABLED",
    "AUCTION_CANCELED", "AUCTION_HOUSE_AUCTIONS_EXPIRED", "AUCTION_HOUSE_AUCTION_CREATED",
    "AUCTION_HOUSE_POST_ERROR", "OWNED_AUCTIONS_UPDATED", "BAG_UPDATE_DELAYED",
    "AUCTION_HOUSE_PURCHASE_COMPLETED", "AUCTION_HOUSE_SHOW_ERROR",
    "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", "AUCTION_HOUSE_SHOW_NOTIFICATION", "BID_ADDED", "BIDS_UPDATED",
    "COMMODITY_PRICE_UPDATED", "COMMODITY_PRICE_UNAVAILABLE", "COMMODITY_PRICE_UNAVAILABLE_SELF_FOUND",
    "COMMODITY_PURCHASE_FAILED", "COMMODITY_PURCHASE_SUCCEEDED", "COMMODITY_PURCHASED",
    "ADDON_ACTION_BLOCKED", "ADDON_ACTION_FORBIDDEN",
}

local function integer(value, min, max)
    return type(value) == "number" and not WowDomains.Util.IsSecret(value)
        and value >= (min or 1) and value <= (max or MAX_INTEGER) and value == math.floor(value)
end

local function reject(code, reason)
    return { error = reason }, code
end

local function orderID(p)
    if type(p) ~= "table" or type(p.order_id) ~= "string" or #p.order_id > 64
        or not p.order_id:match("^[%w_%-%.]+$") then return nil end
    return p.order_id
end

local function fingerprint(op, ...)
    local fields = { op }
    for i = 1, select("#", ...) do
        local value = select(i, ...)
        fields[i + 1] = value == nil and "-" or string.format("%.0f", value)
    end
    return table.concat(fields, ":")
end

local function newOrder(p, op, key)
    return { order_id = p.order_id, op = op, key = key }
end

local function enoughMoney(amount)
    local money = WowDomains.Util.SafeNumOrNil(GetMoney)
    return money ~= nil and money >= amount
end

local function supportedPrice(amount)
    local supports = C_AuctionHouse.SupportsCopperValues
    return amount % 100 == 0 or not supports or WowDomains.Util.SafeBool(supports)
end

local function readable(fn, ...)
    if not fn then return nil end
    local ok, value = pcall(fn, ...)
    if ok then return WowDomains.Util.SafeVal(value) end
end

local function auctionItemID(info)
    local key = info and WowDomains.Util.SafeVal(info.itemKey)
    return key and WowDomains.Util.SafeVal(key.itemID)
end

local function ownedRows()
    local api = C_AuctionHouse
    local count = WowDomains.Util.SafeNumOrNil(api.GetNumOwnedAuctions)
    if api.GetOwnedAuctionInfo and integer(count, 0) then return api.GetOwnedAuctionInfo, count end
end

local function ownedAuction(auctionID)
    local getRow, count = ownedRows()
    if not getRow then return nil, false end
    local readableRows = true
    for i = 1, count do
        local info = readable(getRow, i)
        local id = info and WowDomains.Util.SafeVal(info.auctionID)
        if id == auctionID then return info, true end
        if not integer(id) then readableRows = false end
    end
    return nil, readableRows
end

local function snapshotOwnedIDs()
    local ids = {}
    local getRow, count = ownedRows()
    if not getRow then return ids, false end
    local complete = WowDomains.Util.SafeBool(C_AuctionHouse.HasFullOwnedAuctionResults)
    for i = 1, count do
        local info = readable(getRow, i)
        local id = info and WowDomains.Util.SafeVal(info.auctionID)
        if integer(id) then ids[id] = true else complete = false end
    end
    return ids, complete
end

local function matchesPostPrice(order, info, qty)
    if order.unit_price then
        local unitPrice = WowDomains.Util.SafeVal(info.unitPrice)
        if integer(unitPrice) then return unitPrice == order.unit_price end
    end
    local price = WowDomains.Util.SafeVal(info.buyoutAmount)
    if not integer(price) then return nil end
    if price == order.price or price == order.total_price then return true end
    return order.unit_price ~= nil and integer(qty) and price == order.unit_price * qty
end

local function matchesCreatedPost(order, auctionID)
    local info = ownedAuction(auctionID)
    if not info then
        -- The ID lookup has a price but does not expose quantity on every client.
        info = readable(C_AuctionHouse.GetAuctionInfoByID, auctionID)
        return auctionItemID(info) == order.item_id and matchesPostPrice(order, info)
    end
    if auctionItemID(info) ~= order.item_id then return false end
    local qty = WowDomains.Util.SafeVal(info.quantity)
    if qty ~= order.qty then
        if not order.unit_price or not integer(qty, 0, order.qty) then return false end
        local status = Enum and Enum.AuctionStatus
        if qty == 0 and (not status or WowDomains.Util.SafeVal(info.status) ~= status.Sold) then return false end
    end
    return matchesPostPrice(order, info, qty)
end

local function postStackConsumed(order)
    local getItem = C_Container and C_Container.GetContainerItemInfo
    if not getItem then return false end
    local ok, item = pcall(getItem, order.bag, order.slot)
    if not ok or WowDomains.Util.IsSecret(item) then return false end
    local remaining = order.stack_size - order.qty
    if item == nil then return remaining == 0 end
    if type(item) ~= "table" or WowDomains.Util.SafeVal(item.itemID) ~= order.item_id
        or WowDomains.Util.SafeVal(item.stackCount) ~= remaining or remaining == 0 then return false end
    local location = ItemLocation:CreateFromBagAndSlot(order.bag, order.slot)
    return order.item_guid and readable(C_Item and C_Item.GetItemGUID, location) == order.item_guid
end

local function findNewOwnedPost(order)
    if not WowDomains.Util.SafeBool(C_AuctionHouse.HasFullOwnedAuctionResults) then return nil end
    local getRow, count = ownedRows()
    if not getRow then return nil end
    local match
    local status = Enum and Enum.AuctionStatus
    if not status then return nil end
    for i = 1, count do
        local info = readable(getRow, i)
        local id = info and WowDomains.Util.SafeVal(info.auctionID)
        if not integer(id) then return nil end
        if not order.post.priorIDs[id] then
            local itemID = auctionItemID(info)
            if not integer(itemID) then return nil end
            local rowStatus = WowDomains.Util.SafeVal(info.status)
            if itemID == order.item_id and rowStatus ~= status.Sold then
                local qty = WowDomains.Util.SafeVal(info.quantity)
                if rowStatus ~= status.Active or not integer(qty) then return nil end
                if qty <= order.qty then
                    local matchesPrice = matchesPostPrice(order, info, qty)
                    if matchesPrice == nil then return nil end
                    if matchesPrice then
                        if qty ~= order.qty or (match and match ~= id) then return nil end
                        match = id
                    end
                end
            end
        end
    end
    return match
end

local function manualQuoteOpen()
    local dialog = AuctionHouseFrame and AuctionHouseFrame.BuyDialog
    return dialog and dialog:IsShown()
end

local function remember(order, response)
    order.response = response
    order.expires = GetTime() + ORDER_TTL
    orders[order.order_id] = order
    return response
end

local function existing(id)
    local now = GetTime()
    for key, order in pairs(orders) do
        if order.expires <= now then orders[key] = nil end
    end
    return orders[id]
end

function Trade.IsBusy()
    return Trade.active and Trade.active.order ~= nil
end

function Trade:Check(order, continuation, waitForSlot)
    if Trade.active ~= self or not self.open then return reject("UNREADABLE", "ah_closed") end
    if not C_AuctionHouse then return reject("UNREADABLE", "api_unavailable") end
    if WowDomains.Util.SafeBool(InCombatLockdown) then return reject("REJECTED", "in_combat") end
    if self.order and self.order ~= order then return reject("BUSY", "auction_trade") end
    if not waitForSlot then
        if NS.Operations:HasRead() then return reject("BUSY", "auction_query") end
        if not NS.Operations:CanTrade(order, continuation) then return reject("BUSY", "throttled") end
    end
end

function Trade:Hold(order, phase, timeout)
    if not NS.Operations:HoldTrade(order) then return false end
    self.order = order
    order.phase = phase
    order.deadline = GetTime() + timeout
    local read = NS.Read.active
    if read then read.scheduler:Pause("trade") end
    return true
end

function Trade:Release()
    local order = self.order
    self.order = nil
    if order then NS.Operations:ReleaseTrade(order) end
    local read = NS.Read.active
    if read and read.open and not read.job then read.scheduler:Resume() end
end

function Trade:Abort(reason, cancelQuote)
    local order = self.order
    local ctx = order.ctx
    order.ctx = nil
    if order.hardware then remember(order, { quote_error = reason }) end
    if order.writeReservation then remember(order, { write_error = reason }) end
    order.phase = "aborting"
    if cancelQuote and self.open and not manualQuoteOpen() and C_AuctionHouse and C_AuctionHouse.CancelCommoditiesPurchase then
        NS.Operations:SendTrade(order, true, C_AuctionHouse.CancelCommoditiesPurchase)
    end
    self:Release()
    if ctx then ctx:Fail(reason) end
end

local function submission(order)
    return {
        submitted = true, order_id = order.order_id, op = order.op, item_id = order.item_id,
        auction_id = order.auction_id, qty = order.qty, unit_price = order.unit_price,
        total_price = order.total_price,
    }
end

function Trade:Settle(ok, reason, auctionID)
    local order = self.order
    local payload = {
        order_id = order.order_id, op = order.op, ok = ok, reason = reason,
        item_id = order.item_id, auction_id = auctionID or order.auction_id,
        qty = order.qty, unit_price = order.unit_price, total_price = order.total_price,
    }
    order.response.settled = payload
    order.expires = GetTime() + ORDER_TTL
    self:Release()
    self.app:Emit("trade.settled", payload)
end

function Trade:Sweep()
    local order = self.order
    if not order then return end
    local now = GetTime()
    if order.op == "buy.commodity" and order.phase == "submitted" then
        if manualQuoteOpen() then order.commodityResultConflict = true end
        if order.commoditySuccessAt and now >= order.commoditySuccessAt and not order.commodityResultConflict then
            return self:Settle(true)
        end
    end
    if now < order.deadline then
        if order.phase == "quote_waiting" or order.phase == "write_waiting" then
            return self:GrantReservation(order, now)
        end
        if order.reconcileAt and now >= order.reconcileAt and self.open and NS.Operations:CanTrade(order, false) then
            local reconcileAt = order.reconcileAt
            order.reconcileAt = nil
            if C_AuctionHouse.QueryOwnedAuctions then
                local post = order.post
                if post then post.refreshSent = true end
                local started = NS.Operations:SendTrade(order, false, C_AuctionHouse.QueryOwnedAuctions, {})
                if not started and self.order == order then
                    order.reconcileAt = reconcileAt
                    if post then post.refreshSent = false end
                end
            end
        end
        return
    end
    if order.phase == "quote_waiting" or order.phase == "write_waiting" then
        self:Abort(NS.Operations:HasRead() and "BUSY:auction_query" or "BUSY:throttled", false)
    elseif order.phase == "quote_armed" then
        self:Abort("REJECTED:quote_not_armed", false)
    elseif order.phase == "write_armed" then
        self:Abort("REJECTED:write_reservation_expired", false)
    elseif order.phase == "submitted" then
        self:Settle(false, "TIMEOUT_UNCERTAIN")
    else
        local quote = order.op == "buy.commodity"
        self:Abort("TIMEOUT:" .. (quote and "commodity_quote" or "confirmation"), quote)
    end
end

function Trade:WaitForSlot(order, phase, ctx)
    order.ctx = ctx
    order.progressAt = GetTime() + RESERVATION_PROGRESS
    if not self:Hold(order, phase, RESERVATION_WAIT_TTL) then return ctx:Fail("BUSY:auction_trade") end
    self:GrantReservation(order, GetTime())
end

function Trade:GrantReservation(order, now)
    local isQuote = order.phase == "quote_waiting"
    if isQuote and manualQuoteOpen() then return self:Abort("BUSY:manual_quote", false) end
    if not NS.Operations:CanTrade(order, false) then
        if now >= order.progressAt then
            order.progressAt = now + RESERVATION_PROGRESS
            order.ctx:Yield({ phase = "waiting_for_auction_slot" })
        end
        return
    end
    local ctx = order.ctx
    order.ctx = nil
    if isQuote then
        self:Hold(order, "quote_armed", ARM_TTL)
        ctx:Finish({ ready_for_click = true })
    else
        nextToken = nextToken + 1
        order.writeToken = "write-" .. nextToken
        self:Hold(order, "write_armed", ARM_TTL)
        ctx:Finish({ order_id = order.order_id, write_token = order.writeToken })
    end
end

function Trade:Replay(order, op, key)
    self:Sweep()
    local prior = existing(order.order_id)
    if prior then
        if prior.op ~= op or (key and prior.key ~= key) then return reject("REJECTED", "order_id_mismatch") end
        return prior.response
    end
end

local function runProtected(ctx, method, validate, execute)
    if USE_HARDWARE_CLICK_FALLBACK[method] then
        return ctx:WithHardwareClick(function()
            local _, err = validate()
            return not err, err and err.reason
        end, function()
            local args, err = validate()
            if err then return { error = err.reason }, WowBridge.STATUS[err.code] end
            local result, code = execute(args)
            return result, code and WowBridge.STATUS[code]
        end, { ttlSec = CONFIRM_TTL })
    end
    local args, err = validate()
    if err then return reject(err.code, err.reason) end
    return execute(args)
end

local function validationError(code, reason)
    return nil, { code = code, reason = reason }
end

function Trade:Submit(order, fn, args, initialPost, continuation)
    if type(fn) ~= "function" then return reject("UNREADABLE", "api_unavailable") end
    local previousPhase, previousDeadline = order.phase, order.deadline
    if not self:Hold(order, "submitted", RESULT_TIMEOUT) then return reject("BUSY", "auction_trade") end
    local result = remember(order, submission(order))
    if order.price then
        local priorIDs, complete = snapshotOwnedIDs()
        order.post = { priorIDs = priorIDs, complete = complete, created = {}, dispatching = true }
        order.reconcileAt = nil
    end
    local started, ok, needsConfirm = NS.Operations:SendTrade(order, continuation, fn, unpack(args, 1, args.n or #args))
    if not started then
        order.post = nil
        orders[order.order_id] = nil
        if previousPhase then
            order.phase, order.deadline = previousPhase, previousDeadline
        else
            self:Release()
        end
        return reject("BUSY", "throttled")
    end
    if self.order ~= order then return result end -- The client can report a terminal event synchronously.
    if not ok then
        self:Settle(false, "TIMEOUT_UNCERTAIN:auction_api")
        return result
    end
    if initialPost and needsConfirm == true then
        order.post = nil
        nextToken = nextToken + 1
        order.token = "post-" .. nextToken
        self:Hold(order, "post_confirm", CONFIRM_TTL)
        -- Leave the pending order in the active slot only. Nothing has been submitted.
        orders[order.order_id] = nil
        return { submitted = false, needs_confirm = true, confirm_token = order.token, order_id = order.order_id }
    end
    local post = order.post
    if post then
        post.dispatching = false
        if next(post.created) then
            order.reconcileAt = GetTime() + OWNED_REFRESH_DELAY
        elseif post.complete then
            order.reconcileAt = GetTime() + POST_REFRESH_DELAY
        end
        self:TrySettlePost(order)
    end
    return result
end

local function checkPostLocation(order, bag, slot, info)
    local api = C_AuctionHouse
    if not info or WowDomains.Util.SafeVal(info.itemID) ~= order.item_id then
        return validationError("REJECTED", "item_mismatch")
    end
    local quantity = WowDomains.Util.SafeVal(info.stackCount, 0)
    if WowDomains.Util.SafeVal(info.isLocked, true) or WowDomains.Util.SafeVal(info.isBound, true)
        or not integer(quantity, order.qty) then
        return validationError("REJECTED", "item_unavailable")
    end
    local location = ItemLocation:CreateFromBagAndSlot(bag, slot)
    local guid = readable(C_Item and C_Item.GetItemGUID, location)
    local link = WowDomains.Util.SafeVal(info.hyperlink)
    if (order.item_guid and guid ~= order.item_guid) or (order.item_link and link ~= order.item_link) then
        return validationError("REJECTED", "item_changed")
    end
    if not WowDomains.Util.SafeBool(api.IsSellItemValid, location, false) then
        return validationError("REJECTED", "invalid_sell_item")
    end
    local kind = Enum and Enum.ItemCommodityStatus
    local commodity = order.op == "post.commodity"
    if not kind or readable(api.GetItemCommodityStatus, location) ~= (commodity and kind.Commodity or kind.Item) then
        return validationError("REJECTED", "item_kind_mismatch")
    end
    return { bag = bag, slot = slot, location = location, guid = guid, link = link, stack_size = quantity }
end

local function selectPostLocation(order)
    local itemInfo = C_Container and C_Container.GetContainerItemInfo
    if not itemInfo or not ItemLocation then return validationError("UNREADABLE", "api_unavailable") end
    if order.bag ~= nil then
        return checkPostLocation(order, order.bag, order.slot, readable(itemInfo, order.bag, order.slot))
    end

    local numSlots = C_Container.GetContainerNumSlots
    if not numSlots then return validationError("UNREADABLE", "api_unavailable") end
    local commodity = order.op == "post.commodity"
    local lastBag = NUM_TOTAL_EQUIPPED_BAG_SLOTS or ((NUM_BAG_SLOTS or 4) + 1)
    local candidate, firstError
    for bag = 0, lastBag do
        for slot = 1, WowDomains.Util.SafeNum(numSlots, bag) do
            local info = readable(itemInfo, bag, slot)
            if info and WowDomains.Util.SafeVal(info.itemID) == order.item_id then
                local match, err = checkPostLocation(order, bag, slot, info)
                if match then
                    if commodity then return match end
                    if candidate then return validationError("REJECTED", "item_ambiguous") end
                    candidate = match
                end
                firstError = firstError or err
            end
        end
    end
    if candidate then return candidate end
    if firstError then return nil, firstError end
    return validationError("REJECTED", "item_match_not_found")
end

local function checkPost(order)
    local selected, err = selectPostLocation(order)
    if not selected then return nil, err end
    local api, location = C_AuctionHouse, selected.location
    local commodity = order.op == "post.commodity"
    if not supportedPrice(order.price) or (order.bid and not supportedPrice(order.bid)) then
        return validationError("BAD_PARAMS", "price_increment")
    end
    local deposit
    if commodity then
        deposit = readable(api.CalculateCommodityDeposit, order.item_id, order.duration, order.qty)
    else
        deposit = readable(api.CalculateItemDeposit, location, order.duration, order.qty)
    end
    if not integer(deposit, 0) then return validationError("UNREADABLE", "deposit_unavailable") end
    if not enoughMoney(deposit) then return validationError("REJECTED", "insufficient_funds") end
    order.bag, order.slot = selected.bag, selected.slot
    order.item_guid, order.item_link = selected.guid, selected.link
    order.stack_size = selected.stack_size
    if commodity then return { location, order.duration, order.qty, order.price } end
    return { location, order.duration, order.qty, order.bid, order.price, n = 5 }
end

local function checkItemBuy(order)
    local info = readable(C_AuctionHouse.GetAuctionInfoByID, order.auction_id)
    if auctionItemID(info) ~= order.item_id then return validationError("UNREADABLE", "item_mismatch") end
    local buyout = WowDomains.Util.SafeVal(info.buyoutAmount)
    local amount = order.bid or buyout
    if not integer(amount) then return validationError("UNREADABLE", "price_unavailable") end
    if amount > order.max_buyout or (integer(buyout) and amount > buyout) then
        return validationError("REJECTED", "price_slippage")
    end
    local currentBid = WowDomains.Util.SafeVal(info.bidAmount)
    local minimumBid = WowDomains.Util.SafeVal(info.minBid)
    if order.bid and ((integer(currentBid) and amount <= currentBid) or (integer(minimumBid) and amount < minimumBid)) then
        return validationError("REJECTED", "bid_too_low")
    end
    if not enoughMoney(amount) then return validationError("REJECTED", "insufficient_funds") end
    return { order.auction_id, amount }
end

local function checkCancel(order)
    if not WowDomains.Util.SafeBool(C_AuctionHouse.CanCancelAuction, order.auction_id) then
        return validationError("REJECTED", "cannot_cancel")
    end
    local info = ownedAuction(order.auction_id)
    if order.item_id and auctionItemID(info) ~= order.item_id then
        return validationError("REJECTED", "item_mismatch")
    end
    local status = Enum and Enum.AuctionStatus
    order.cancelCanReconcile = info and status and WowDomains.Util.SafeVal(info.status) == status.Active
    return { order.auction_id }
end

local function parseOrder(p, op)
    if not orderID(p) then return nil end
    if op == "cancel" then
        if not integer(p.auction_id) or (p.expected_item_id ~= nil and not integer(p.expected_item_id)) then return nil end
        local order = newOrder(p, op, fingerprint(op, p.auction_id, p.expected_item_id))
        order.auction_id, order.item_id = p.auction_id, p.expected_item_id
        return order
    end
    if not integer(p.expected_item_id) then return nil end
    if op == "buy.item" then
        if not integer(p.auction_id) or not integer(p.max_buyout)
            or (p.bid_amount ~= nil and not integer(p.bid_amount)) then return nil end
        local order = newOrder(p, op, fingerprint(op, p.auction_id, p.expected_item_id, p.max_buyout, p.bid_amount))
        order.auction_id, order.item_id, order.max_buyout, order.bid = p.auction_id, p.expected_item_id, p.max_buyout, p.bid_amount
        return order
    end
    local commodity = op == "post.commodity"
    local price, floor
    if commodity then price, floor = p.unit_price, p.min_unit_price else price, floor = p.buyout, p.min_buyout end
    if floor == nil then floor = 1 end
    local duration = p.duration
    if duration == nil then duration = 2 end
    local validLocation = (p.bag == nil and p.slot == nil) or (integer(p.bag, 0) and integer(p.slot))
    if not (validLocation and integer(duration, 1, 3) and integer(p.qty)
        and integer(price) and integer(floor)) or (p.bid ~= nil and (commodity or not integer(p.bid, 1, price))) then
        return nil
    end
    local order = newOrder(p, op, fingerprint(op, p.bag, p.slot, p.expected_item_id, p.qty, price, floor, duration, p.bid))
    order.bag, order.slot, order.item_id, order.qty = p.bag, p.slot, p.expected_item_id, p.qty
    order.duration, order.price, order.floor, order.bid = duration, price, floor, p.bid
    if commodity then
        if price * p.qty > MAX_INTEGER then return nil end
        order.unit_price, order.total_price = price, price * p.qty
    else
        order.total_price = price
    end
    return order
end

local WRITE_OPERATIONS = { ["buy.item"] = true, cancel = true, ["post.commodity"] = true, ["post.item"] = true }

function Trade:PrepareWrite(p, ctx)
    local op = type(p) == "table" and p.op
    local order = WRITE_OPERATIONS[op] and parseOrder(p, op)
    if not order then return ctx:Fail("BAD_PARAMS:invalid_order") end
    if order.floor and order.price < order.floor then return ctx:Fail("REJECTED:price_below_floor") end

    local prior, code = self:Replay(order, op, order.key)
    if code then return ctx:Fail(code .. ":" .. prior.error) end
    if prior and prior.write_error then return ctx:Fail(prior.write_error) end
    if prior then return ctx:Finish(prior) end
    local pending = self.order
    if pending and pending.order_id == order.order_id then
        if pending.key ~= order.key then return ctx:Fail("REJECTED:order_id_mismatch") end
        if pending.phase == "write_armed" then
            return ctx:Finish({ order_id = pending.order_id, write_token = pending.writeToken })
        end
        if pending.phase == "post_confirm" then
            return ctx:Finish({
                submitted = false, needs_confirm = true, confirm_token = pending.token, order_id = pending.order_id,
            })
        end
    end
    local err, status = self:Check(order, false, true)
    if err then return ctx:Fail(status .. ":" .. err.error) end
    order.writeReservation = true
    return self:WaitForSlot(order, "write_waiting", ctx)
end

function Trade:Write(op, p, ctx, check, apiName, initialPost)
    local order = parseOrder(p, op)
    if not order then return reject("BAD_PARAMS", "invalid_order") end
    local prior, code = self:Replay(order, op, order.key)
    if code then return prior, code end
    if prior and prior.write_error then
        return reject(prior.write_error:match("^([^:]+):") or "REJECTED", prior.write_error)
    end
    if prior then return prior end
    local pending = self.order
    if pending and pending.order_id == order.order_id and pending.phase == "post_confirm" then
        if pending.key ~= order.key then return reject("REJECTED", "order_id_mismatch") end
        return { submitted = false, needs_confirm = true, confirm_token = pending.token, order_id = pending.order_id }
    end
    if p.write_token ~= nil then
        if not pending or pending.order_id ~= order.order_id or pending.phase ~= "write_armed"
            or not pending.writeToken or pending.writeToken ~= p.write_token then
            return reject("REJECTED", "write_reservation_expired")
        end
        if pending.key ~= order.key then return reject("REJECTED", "order_id_mismatch") end
        order = pending
    end
    if initialPost and order.price < order.floor then return reject("REJECTED", "price_below_floor") end
    local function releaseFailedReservation(status, reason)
        if p.write_token ~= nil and self.order == order and order.phase == "write_armed" then
            self:Abort(status .. ":" .. reason, false)
        end
    end
    return runProtected(ctx, op, function()
        self:Sweep()
        if p.write_token ~= nil and (self.order ~= order or order.phase ~= "write_armed") then
            return validationError("REJECTED", "write_reservation_expired")
        end
        local err, status = self:Check(order)
        if err then
            releaseFailedReservation(status, err.error)
            return validationError(status, err.error)
        end
        local used = existing(order.order_id)
        if used then return validationError("REJECTED", "order_already_submitted") end
        local args, validation = check(order)
        if validation then releaseFailedReservation(validation.code, validation.reason) end
        return args, validation
    end, function(args)
        if op == "buy.item" then order.total_price = args[2] end
        local result, status = self:Submit(order, C_AuctionHouse[apiName], args, initialPost)
        if status then releaseFailedReservation(status, result.error) end
        return result, status
    end)
end

function Trade:Quote(p, ctx)
    if not orderID(p) or not integer(p.item_id) or not integer(p.qty) or not integer(p.max_unit_price)
        or (p.max_total_price ~= nil and not integer(p.max_total_price)) then
        return ctx:Fail("BAD_PARAMS:invalid_order")
    end
    local maxTotal = p.max_total_price or math.min(MAX_INTEGER, p.max_unit_price * p.qty)
    local op = "buy.commodity"
    local order = newOrder(p, op, fingerprint(op, p.item_id, p.qty, p.max_unit_price, maxTotal))
    local prior, code = self:Replay(order, op, order.key)
    if code then return ctx:Fail(code .. ":" .. prior.error) end
    if prior and prior.quote_error then return ctx:Fail(prior.quote_error) end
    if prior then return ctx:Finish(prior) end
    local pending = self.order
    if pending and pending.order_id == order.order_id then
        if pending.key ~= order.key then return ctx:Fail("REJECTED:order_id_mismatch") end
        if pending.phase == "quoted" then return ctx:Finish(pending.quote) end
        if pending.phase == "quote_armed" and p.prepare_hardware == true then
            return ctx:Finish({ ready_for_click = true })
        end
        if pending.hardware and pending.phase == "quote_pending" and not pending.ctx and p.prepare_hardware ~= true then
            pending.ctx = ctx
            return
        end
        return ctx:Fail("BUSY:auction_trade")
    end
    local prepared = p.prepare_hardware == true
    local err, status = self:Check(order, false, prepared)
    if err then return ctx:Fail(status .. ":" .. err.error) end
    if manualQuoteOpen() then return ctx:Fail("BUSY:manual_quote") end
    local api = C_AuctionHouse
    if not api.StartCommoditiesPurchase or not api.ConfirmCommoditiesPurchase then
        return ctx:Fail("UNREADABLE:api_unavailable")
    end
    order.item_id, order.qty = p.item_id, p.qty
    order.max_unit_price, order.max_total_price = p.max_unit_price, maxTotal
    order.hardware = prepared
    if prepared then return self:WaitForSlot(order, "quote_waiting", ctx) end
    -- This compatibility path only starts a quote in this command's input context.
    order.ctx = ctx
    if not self:Hold(order, "quote_pending", RESULT_TIMEOUT) then return ctx:Fail("BUSY:auction_trade") end
    return self:BeginCommodityQuote(order)
end

function Trade:BeginCommodityQuote(order)
    order.phase = "quote_pending"
    -- Forever's own buy dialog supplies a unit price when starting the server quote.
    order.startingQuote = true
    local started, called, accepted = NS.Operations:SendTrade(
        order, false, C_AuctionHouse.StartCommoditiesPurchase, order.item_id, order.qty, order.max_unit_price
    )
    order.startingQuote = nil
    if self.order ~= order then return end
    if not started then
        self:Abort("BUSY:throttled", false)
    elseif order.quoteBlocked then
        self:Abort("REJECTED:quote_client_blocked", false)
    elseif not called or WowDomains.Util.SafeVal(accepted) == false then
        self:Abort("REJECTED:quote_api", true)
    end
end

function Trade:StartPreparedQuote(p, ctx)
    if not orderID(p) then return reject("BAD_PARAMS", "invalid_order") end
    local order = self.order
    local function validate()
        self:Sweep()
        if self.order ~= order or not order or order.order_id ~= p.order_id or order.phase ~= "quote_armed" then
            return false, "REJECTED:quote_not_armed"
        end
        local err, code = self:Check(order)
        if err then return false, code .. ":" .. err.error end
        if manualQuoteOpen() then return false, "BUSY:manual_quote" end
        return true
    end
    local function start()
        self:Hold(order, "quote_pending", RESULT_TIMEOUT)
        self:BeginCommodityQuote(order)
        return { started = true }
    end
    if ctx.allowHardwareClick then return ctx:WithHardwareClick(validate, start, { ttlSec = CONFIRM_TTL }) end
    local valid, reason = validate()
    if not valid then return reject(reason:match("^([^:]+):") or "REJECTED", reason) end
    return start()
end

function Trade:OnPrice(unit, total)
    local order = self.order
    if order.phase ~= "quote_pending" and order.phase ~= "quoted" then return end
    if manualQuoteOpen() then return self:Abort("REJECTED:price_changed", false) end
    if order.phase == "quoted" then
        if unit ~= order.unit_price or total ~= order.total_price then
            self:Abort("REJECTED:price_changed", false)
        end
        return
    end
    if not integer(unit) or not integer(total) then return self:Abort("UNREADABLE:price_unavailable", true) end
    if unit > order.max_unit_price or total > order.max_total_price then
        return self:Abort("REJECTED:price_slippage", true)
    end
    if not enoughMoney(total) then return self:Abort("REJECTED:insufficient_funds", true) end
    nextToken = nextToken + 1
    order.token = "quote-" .. nextToken
    order.unit_price, order.total_price = unit, total
    order.quote = { quote_token = order.token, unit_price = unit, total_price = total }
    local ctx = order.ctx
    order.ctx = nil
    self:Hold(order, "quoted", CONFIRM_TTL)
    if ctx then ctx:Finish(order.quote) end
end

function Trade:Confirm(op, p, ctx, apiName)
    if not orderID(p) then return reject("BAD_PARAMS", "invalid_order") end
    local quote = op == "buy.commodity"
    local token = quote and p.quote_token or p.confirm_token
    if type(token) ~= "string" then return reject("BAD_PARAMS", "invalid_token") end
    local submitted = existing(p.order_id)
    if submitted and submitted.response.submitted and submitted.op == op and submitted.token == token then
        return submitted.response
    end
    local order = self.order
    local phase = quote and "quoted" or "post_confirm"
    return runProtected(ctx, op .. ".confirm", function()
        self:Sweep()
        if not order or self.order ~= order or order.phase ~= phase or order.token ~= token
            or order.order_id ~= p.order_id or order.op ~= op then
            return validationError("REJECTED", "invalid_or_expired_token")
        end
        -- Both confirmations finish the current transaction. Only a locked commodity
        -- quote can be confirmed while the native message system is throttled.
        local err, code = self:Check(order, true)
        if err then return validationError(code, err.error) end
        if not quote and NS.Operations:Throttled() then return validationError("BUSY", "throttled") end
        if not quote then return checkPost(order) end
        if manualQuoteOpen() then
            self:Abort("REJECTED:price_changed", false)
            return validationError("REJECTED", "price_changed")
        end
        local remaining = WowDomains.Util.SafeNumOrNil(C_AuctionHouse.GetQuoteDurationRemaining)
        if remaining ~= nil and remaining <= 0 then
            self:Abort("REJECTED:quote_expired", false)
            return validationError("REJECTED", "quote_expired")
        end
        if not enoughMoney(order.total_price) then return validationError("REJECTED", "insufficient_funds") end
        -- The client binds the last server quote to this item and quantity.
        return { order.item_id, order.qty }
    end, function(args)
        return self:Submit(order, C_AuctionHouse[apiName], args, false, true)
    end)
end

function Trade:Interrupt(reason)
    local order = self.order
    if not order then return end
    if order.phase == "submitted" then
        self:Settle(false, "TIMEOUT_UNCERTAIN:" .. reason)
    else
        local cancelQuote = order.op == "buy.commodity" and (order.phase == "quote_pending" or order.phase == "quoted")
        self:Abort("REJECTED:" .. reason, cancelQuote)
    end
end

function Trade:OnCancelEvent(event, value, auctionID)
    local order = self.order
    local notification = Enum and Enum.AuctionHouseNotification
    local formatted = event == "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION"
    local removedType = notification and notification.AuctionRemoved
    local removed = removedType ~= nil and value == removedType
        and (formatted or event == "AUCTION_HOUSE_SHOW_NOTIFICATION")
    if event == "AUCTION_CANCELED" then removed, auctionID = true, value end
    if removed and auctionID == order.auction_id then return self:Settle(true) end
    if not order.cancelCanReconcile then return end

    local expired = event == "AUCTION_HOUSE_AUCTIONS_EXPIRED" and value == order.auction_id
    local soldOrExpired = formatted and auctionID == order.auction_id and notification and value ~= nil
        and (value == notification.AuctionSold or value == notification.AuctionExpired)
    if (removed and auctionID ~= nil) or expired or soldOrExpired then
        order.cancelCanReconcile, order.reconcileAt = false, nil
    elseif removed and not order.cancelNotice then
        order.cancelNotice = true
        order.reconcileAt = GetTime() + OWNED_REFRESH_DELAY
    elseif event == "OWNED_AUCTIONS_UPDATED" then
        local info, readableRows = ownedAuction(order.auction_id)
        local status = Enum and Enum.AuctionStatus
        if info and status and WowDomains.Util.SafeVal(info.status) == status.Sold then
            order.cancelCanReconcile, order.reconcileAt = false, nil
        elseif not info and readableRows and order.cancelNotice and not order.reconcileAt
            and WowDomains.Util.SafeBool(C_AuctionHouse.HasFullOwnedAuctionResults) then
            return self:Settle(true)
        end
    end
end

function Trade:TrySettlePost(order)
    local post = order.post
    if post.dispatching then return end
    for auctionID in pairs(post.created) do
        if matchesCreatedPost(order, auctionID) then return self:Settle(true, nil, auctionID) end
    end
    -- Without a creation ID, corroborate the new owned row with the source-stack change.
    if not next(post.created) and post.complete and post.ownedUpdated and postStackConsumed(order) then
        local auctionID = findNewOwnedPost(order)
        if auctionID then return self:Settle(true, nil, auctionID) end
    end
end

function Trade:OnPostEvent(event, auctionID)
    local order = self.order
    local post = order.post
    if event == "AUCTION_HOUSE_POST_ERROR" then
        return self:Settle(false, "TIMEOUT_UNCERTAIN:post_error")
    end
    if event == "AUCTION_HOUSE_AUCTION_CREATED" and integer(auctionID) and not post.priorIDs[auctionID] then
        if not next(post.created) and not post.dispatching and not post.refreshSent then
            order.reconcileAt = GetTime() + OWNED_REFRESH_DELAY
        end
        post.created[auctionID] = true
    elseif event == "OWNED_AUCTIONS_UPDATED" then
        post.ownedUpdated = true
    elseif event ~= "BAG_UPDATE_DELAYED" or not (post.complete and post.ownedUpdated) then
        return
    end
    self:TrySettlePost(order)
end

function Trade:OnEvent(event, a, b, c)
    if event == "AUCTION_HOUSE_SHOW" then self.open = true; return end
    if event == "AUCTION_HOUSE_CLOSED" then
        self.open = false
        self:Interrupt("ah_closed")
        return
    end
    local order = self.order
    if not order then return end
    if event == "ADDON_ACTION_BLOCKED" or event == "ADDON_ACTION_FORBIDDEN" then
        local method = WowDomains.Util.SafeVal(b)
        if order.startingQuote and (method == nil or (type(method) == "string"
            and (method:find("StartCommoditiesPurchase", 1, true) or method:upper() == "UNKNOWN"))) then
            order.quoteBlocked = true
        end
        return
    end
    if event == "PLAYER_REGEN_DISABLED" then
        if order.phase ~= "submitted" then self:Interrupt("in_combat") end
        return
    end
    a, b, c = WowDomains.Util.SafeVal(a), WowDomains.Util.SafeVal(b), WowDomains.Util.SafeVal(c)
    local op = order.op
    if op == "buy.commodity" and event == "COMMODITY_PRICE_UPDATED" then return self:OnPrice(a, b) end
    if op == "buy.commodity" and (order.phase == "quote_pending" or order.phase == "quoted")
        and (event == "COMMODITY_PRICE_UNAVAILABLE" or event == "COMMODITY_PRICE_UNAVAILABLE_SELF_FOUND") then
        return self:Abort("UNREADABLE:price_unavailable", true)
    end
    if order.phase ~= "submitted" then return end
    if op == "buy.commodity" and event == "COMMODITY_PURCHASED" then
        if a == order.item_id and b == order.qty then return self:Settle(true) end
        order.commodityResultConflict = true
    elseif op == "buy.commodity" and event == "COMMODITY_PURCHASE_SUCCEEDED" then
        if manualQuoteOpen() then order.commodityResultConflict = true end
        if not order.commodityResultConflict and not order.commoditySuccessAt then
            -- This signal has no item ID or quantity. Give a detailed event time to arrive.
            order.commoditySuccessAt = math.min(GetTime() + COMMODITY_SUCCESS_GRACE, order.deadline)
        end
    elseif op == "buy.commodity" and event == "COMMODITY_PURCHASE_FAILED" then
        return self:Settle(false, "TIMEOUT_UNCERTAIN:commodity_purchase_failed")
    elseif op == "cancel" then
        self:OnCancelEvent(event, a, c)
    elseif op == "buy.item" then
        if event == "AUCTION_HOUSE_PURCHASE_COMPLETED" and a == order.auction_id then
            return self:Settle(true)
        end
        if order.bid and event == "BID_ADDED" and a == order.auction_id then return self:Settle(true) end
        if order.bid and event == "BIDS_UPDATED" then
            local bid = readable(C_AuctionHouse.GetAuctionInfoByID, order.auction_id)
            local guid = readable(UnitGUID, "player")
            if bid and guid and WowDomains.Util.SafeVal(bid.bidder) == guid
                and WowDomains.Util.SafeVal(bid.bidAmount) == order.total_price then return self:Settle(true) end
        end
        local notification = Enum and Enum.AuctionHouseNotification
        if notification and event == "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION" and c == order.auction_id then
            if a == notification.AuctionWon or (order.bid and a == notification.BidPlaced) then
                return self:Settle(true)
            end
        end
    elseif order.post then
        self:OnPostEvent(event, a)
    end
    if event == "AUCTION_HOUSE_SHOW_ERROR" and integer(a, 0) then
        -- The error event has no request ID, so its association cannot be confirmed.
        self:Settle(false, "TIMEOUT_UNCERTAIN:auction_error_" .. a)
    end
end

function Trade.Mount(app)
    local trade = setmetatable({ app = app, open = AuctionHouseFrame and AuctionHouseFrame:IsShown() or false }, Trade)
    Trade.active = trade
    local frame = CreateFrame("Frame")
    for _, event in ipairs(EVENTS) do pcall(frame.RegisterEvent, frame, event) end
    frame:SetScript("OnEvent", function(_, event, ...) trade:OnEvent(event, ...) end)
    frame:SetScript("OnUpdate", function() trade:Sweep() end)

    app:HandleStreamCall("buy.commodity.quote", function(p, ctx) trade:Quote(p, ctx) end)
    app:HandleStreamCall("trade.prepare", function(p, ctx) trade:PrepareWrite(p, ctx) end)
    app:HandleCall("buy.commodity.start", function(p, ctx) return trade:StartPreparedQuote(p, ctx) end)
    app:HandleCall("buy.commodity.confirm", function(p, ctx)
        return trade:Confirm("buy.commodity", p, ctx, "ConfirmCommoditiesPurchase")
    end)
    app:HandleCall("buy.item", function(p, ctx) return trade:Write("buy.item", p, ctx, checkItemBuy, "PlaceBid") end)
    app:HandleCall("cancel", function(p, ctx) return trade:Write("cancel", p, ctx, checkCancel, "CancelAuction") end)
    app:HandleCall("post.commodity", function(p, ctx)
        return trade:Write("post.commodity", p, ctx, checkPost, "PostCommodity", true)
    end)
    app:HandleCall("post.commodity.confirm", function(p, ctx)
        return trade:Confirm("post.commodity", p, ctx, "ConfirmPostCommodity")
    end)
    app:HandleCall("post.item", function(p, ctx) return trade:Write("post.item", p, ctx, checkPost, "PostItem", true) end)
    app:HandleCall("post.item.confirm", function(p, ctx) return trade:Confirm("post.item", p, ctx, "ConfirmPostItem") end)

    return function()
        frame:UnregisterAllEvents()
        frame:SetScript("OnEvent", nil)
        frame:SetScript("OnUpdate", nil)
        trade:Interrupt("capability_stopped")
        Trade.active = nil
    end
end

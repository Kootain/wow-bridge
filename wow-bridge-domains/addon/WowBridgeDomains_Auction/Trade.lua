local _, NS = ...

local Trade = {}
Trade.__index = Trade
NS.Trade = Trade

-- Enable individual methods here if the client requires a separate hardware click.
local USE_HARDWARE_CLICK_FALLBACK = {}
local ORDER_TTL, CONFIRM_TTL, RESULT_TIMEOUT = 60, 5, 8
local COMMODITY_SUCCESS_GRACE = 0.2
local OWNED_REFRESH_DELAY = 0.25
local MAX_INTEGER = 9007199254740991
local orders = {} -- Survives hot remounts.
local nextToken = 0
local EVENTS = {
    "AUCTION_HOUSE_SHOW", "AUCTION_HOUSE_CLOSED", "PLAYER_REGEN_DISABLED",
    "AUCTION_CANCELED", "AUCTION_HOUSE_AUCTIONS_EXPIRED", "AUCTION_HOUSE_AUCTION_CREATED",
    "AUCTION_HOUSE_POST_ERROR", "OWNED_AUCTIONS_UPDATED",
    "AUCTION_HOUSE_PURCHASE_COMPLETED", "AUCTION_HOUSE_SHOW_ERROR",
    "AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION", "AUCTION_HOUSE_SHOW_NOTIFICATION", "BID_ADDED", "BIDS_UPDATED",
    "COMMODITY_PRICE_UPDATED", "COMMODITY_PRICE_UNAVAILABLE", "COMMODITY_PRICE_UNAVAILABLE_SELF_FOUND",
    "COMMODITY_PURCHASE_FAILED", "COMMODITY_PURCHASE_SUCCEEDED", "COMMODITY_PURCHASED",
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

local function apiReady()
    return WowDomains.Util.SafeBool(C_AuctionHouse and C_AuctionHouse.IsThrottledMessageSystemReady)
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

local function ownedAuction(auctionID)
    local api = C_AuctionHouse
    local count = WowDomains.Util.SafeNumOrNil(api.GetNumOwnedAuctions)
    if not api.GetOwnedAuctionInfo or not integer(count, 0) then return nil, false end
    local readableRows = true
    for i = 1, count do
        local info = readable(api.GetOwnedAuctionInfo, i)
        local id = info and WowDomains.Util.SafeVal(info.auctionID)
        if id == auctionID then return info, true end
        if not integer(id) then readableRows = false end
    end
    return nil, readableRows
end

local function matchesPost(order, auctionID)
    local info = ownedAuction(auctionID) or readable(C_AuctionHouse.GetAuctionInfoByID, auctionID)
    if auctionItemID(info) ~= order.item_id then return false end
    local qty = WowDomains.Util.SafeVal(info.quantity)
    local price = WowDomains.Util.SafeVal(info.buyoutAmount)
    return (qty == nil or qty == order.qty)
        and (price == nil or price == order.price or price == order.total_price)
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

function Trade:Check(order, skipThrottleCheck)
    if Trade.active ~= self or not self.open then return reject("UNREADABLE", "ah_closed") end
    if not C_AuctionHouse then return reject("UNREADABLE", "api_unavailable") end
    if WowDomains.Util.SafeBool(InCombatLockdown) then return reject("REJECTED", "in_combat") end
    if self.order and self.order ~= order then return reject("BUSY", "auction_trade") end
    local read = NS.Read.active
    if not self.order and read and (read.job or read.scheduler:InFlight()) then
        return reject("BUSY", "auction_query")
    end
    if not skipThrottleCheck and not apiReady() then return reject("BUSY", "throttled") end
end

function Trade:Hold(order, phase, timeout)
    self.order = order
    order.phase = phase
    order.deadline = GetTime() + timeout
    local read = NS.Read.active
    if read then read.scheduler:Pause("trade") end
end

function Trade:Release()
    self.order = nil
    local read = NS.Read.active
    if read and read.open and not read.job then read.scheduler:Resume() end
end

function Trade:Abort(reason, cancelQuote)
    local order = self.order
    local ctx = order.ctx
    order.ctx = nil
    self:Release()
    if cancelQuote and self.open and not manualQuoteOpen() and C_AuctionHouse and C_AuctionHouse.CancelCommoditiesPurchase then
        pcall(C_AuctionHouse.CancelCommoditiesPurchase)
    end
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
        if order.phase == "quote_waiting" then return self:TryStartCommodityQuote() end
        if order.reconcileAt and now >= order.reconcileAt and self.open and apiReady() then
            order.reconcileAt = nil
            readable(C_AuctionHouse.QueryOwnedAuctions, {})
        end
        return
    end
    if order.phase == "quote_waiting" then
        self:Abort("BUSY:throttled", false)
    elseif order.phase == "submitted" then
        self:Settle(false, "TIMEOUT_UNCERTAIN")
    else
        local quote = order.op == "buy.commodity"
        self:Abort("TIMEOUT:" .. (quote and "commodity_quote" or "confirmation"), quote)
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

function Trade:Submit(order, fn, args, initialPost)
    if type(fn) ~= "function" then return reject("UNREADABLE", "api_unavailable") end
    self:Hold(order, "submitted", RESULT_TIMEOUT)
    local result = remember(order, submission(order))
    local ok, needsConfirm = pcall(fn, unpack(args, 1, args.n or #args))
    if self.order ~= order then return result end -- The client can report a terminal event synchronously.
    if not ok then
        self:Settle(false, "TIMEOUT_UNCERTAIN:auction_api")
        return result
    end
    if initialPost and needsConfirm == true then
        nextToken = nextToken + 1
        order.token = "post-" .. nextToken
        self:Hold(order, "post_confirm", CONFIRM_TTL)
        -- Leave the pending order in the active slot only. Nothing has been submitted.
        orders[order.order_id] = nil
        return { submitted = false, needs_confirm = true, confirm_token = order.token, order_id = order.order_id }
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
    return { bag = bag, slot = slot, location = location, guid = guid, link = link }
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

function Trade:Write(op, p, ctx, check, apiName, initialPost)
    local order = parseOrder(p, op)
    if not order then return reject("BAD_PARAMS", "invalid_order") end
    local prior, code = self:Replay(order, op, order.key)
    if prior then return prior, code end
    local pending = self.order
    if pending and pending.order_id == order.order_id and pending.phase == "post_confirm" then
        if pending.key ~= order.key then return reject("REJECTED", "order_id_mismatch") end
        return { submitted = false, needs_confirm = true, confirm_token = pending.token, order_id = pending.order_id }
    end
    if initialPost and order.price < order.floor then return reject("REJECTED", "price_below_floor") end
    return runProtected(ctx, op, function()
        local err, status = self:Check(order)
        if err then return validationError(status, err.error) end
        local used = existing(order.order_id)
        if used then return validationError("REJECTED", "order_already_submitted") end
        return check(order)
    end, function(args)
        if op == "buy.item" then order.total_price = args[2] end
        return self:Submit(order, C_AuctionHouse[apiName], args, initialPost)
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
    if prior then return ctx:Finish(prior) end
    local pending = self.order
    if pending and pending.order_id == order.order_id and pending.phase == "quoted" then
        if pending.key ~= order.key then return ctx:Fail("REJECTED:order_id_mismatch") end
        return ctx:Finish(pending.quote)
    end
    local err, status = self:Check(order, true)
    if err then return ctx:Fail(status .. ":" .. err.error) end
    if manualQuoteOpen() then return ctx:Fail("BUSY:manual_quote") end
    local api = C_AuctionHouse
    if not api.StartCommoditiesPurchase or not api.ConfirmCommoditiesPurchase then
        return ctx:Fail("UNREADABLE:api_unavailable")
    end
    order.item_id, order.qty, order.ctx = p.item_id, p.qty, ctx
    order.max_unit_price, order.max_total_price = p.max_unit_price, maxTotal
    self:Hold(order, "quote_waiting", RESULT_TIMEOUT)
    self:TryStartCommodityQuote()
end

function Trade:TryStartCommodityQuote()
    if manualQuoteOpen() then return self:Abort("BUSY:manual_quote", false) end
    if not apiReady() then return end
    local order = self.order
    order.phase = "quote_pending"
    if not pcall(C_AuctionHouse.StartCommoditiesPurchase, order.item_id, order.qty) and self.order == order then
        self:Abort("REJECTED:quote_api", true)
    end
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
    ctx:Finish(order.quote)
end

function Trade:Confirm(op, p, ctx, apiName)
    if not orderID(p) then return reject("BAD_PARAMS", "invalid_order") end
    local quote = op == "buy.commodity"
    local token = quote and p.quote_token or p.confirm_token
    if type(token) ~= "string" then return reject("BAD_PARAMS", "invalid_token") end
    local submitted = existing(p.order_id)
    if submitted and submitted.op == op and submitted.token == token then return submitted.response end
    local order = self.order
    local phase = quote and "quoted" or "post_confirm"
    return runProtected(ctx, op .. ".confirm", function()
        self:Sweep()
        if not order or self.order ~= order or order.phase ~= phase or order.token ~= token
            or order.order_id ~= p.order_id or order.op ~= op then
            return validationError("REJECTED", "invalid_or_expired_token")
        end
        -- Like Forever's BuyNow button, confirmation consumes the held quote without polling the general throttle.
        local err, code = self:Check(order, quote)
        if err then return validationError(code, err.error) end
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
        return self:Submit(order, C_AuctionHouse[apiName], args)
    end)
end

function Trade:Interrupt(reason)
    local order = self.order
    if not order then return end
    if order.phase == "submitted" then
        self:Settle(false, "TIMEOUT_UNCERTAIN:" .. reason)
    else
        self:Abort("REJECTED:" .. reason, order.op == "buy.commodity" and order.phase ~= "quote_waiting")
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

function Trade:OnEvent(event, a, b, c)
    if event == "AUCTION_HOUSE_SHOW" then self.open = true; return end
    if event == "AUCTION_HOUSE_CLOSED" then
        self.open = false
        self:Interrupt("ah_closed")
        return
    end
    local order = self.order
    if not order then return end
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
    elseif op == "post.item" or op == "post.commodity" then
        if event == "AUCTION_HOUSE_AUCTION_CREATED" and integer(a) then
            if matchesPost(order, a) then return self:Settle(true, nil, a) end
            if not order.created then order.reconcileAt = GetTime() + OWNED_REFRESH_DELAY end
            order.created = order.created or {}
            order.created[a] = true
        elseif event == "OWNED_AUCTIONS_UPDATED" and order.created then
            for auctionID in pairs(order.created) do
                if matchesPost(order, auctionID) then return self:Settle(true, nil, auctionID) end
            end
        elseif event == "AUCTION_HOUSE_POST_ERROR" then
            return self:Settle(false, "TIMEOUT_UNCERTAIN:post_error")
        end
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

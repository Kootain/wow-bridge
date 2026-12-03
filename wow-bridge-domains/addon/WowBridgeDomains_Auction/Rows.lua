-- Native search result metadata shared by auction point queries and watch.
local _, NS = ...

local Rows = {}
NS.Rows = Rows

local COMMODITY_MAX_TIME_LEFT = 24 * 60 * 60

local function nonNegativeInteger(value)
    value = WowDomains.Util.SafeVal(value)
    if type(value) == "number" and value >= 0 and value < math.huge then
        return math.floor(value)
    end
end

local function ownerName(value)
    value = WowDomains.Util.SafeVal(value)
    if type(value) == "string" and value ~= "" then return value end
end

function Rows.Owners(row)
    local names = {}
    local raw = WowDomains.Util.SafeVal(row.owners)
    if type(raw) == "table" then
        for _, value in ipairs(raw) do
            local name = ownerName(value)
            if name then names[#names + 1] = name end
        end
    end
    if #names == 0 then names[1] = ownerName(row.owner) end
    return names
end

function Rows.Commodity(row)
    local owners = Rows.Owners(row)
    local timeLeft = nonNegativeInteger(row.timeLeftSeconds)
    -- Match the wow-ah consumer: a timer outside the listing window is unavailable.
    if timeLeft and timeLeft > COMMODITY_MAX_TIME_LEFT then timeLeft = nil end
    return {
        nonNegativeInteger(row.unitPrice) or 0,
        nonNegativeInteger(row.quantity) or 0,
        nonNegativeInteger(row.auctionID) or 0,
        nonNegativeInteger(row.totalNumberOfOwners) or #owners,
        owners,
        timeLeft,
    }
end

function Rows.ItemDetails(row)
    local owners = Rows.Owners(row)
    local link = WowDomains.Util.SafeVal(row.itemLink)
    return {
        owner_name = owners[1] or "",
        owners = owners,
        total_owners = nonNegativeInteger(row.totalNumberOfOwners) or #owners,
        time_left_seconds = nonNegativeInteger(row.timeLeftSeconds),
        bonus_sig = type(link) == "string" and link:match("item:([%d:%-]+)") or "",
        min_bid = nonNegativeInteger(row.minBid) or 0,
    }
end

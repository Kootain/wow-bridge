-- WowBridge: `/wb9` Uplink Router, Multi-Part Reassembler, Idempotency Table & Safe Hardware Click Button
-- Wire-exact match with `docs/PROTOCOL.md` Section 6.

local _, NS = ...
NS = NS or {}

local CRC = NS.CRC
local MiniPack = NS.MiniPack
local Protocol = NS.Protocol

local Uplink = {}
Uplink.__index = Uplink

local function nowSec()
    return (GetTime and GetTime()) or 0
end

local function trim(s)
    return (s or ""):match("^%s*(.-)%s*$")
end

local function parseRanges(rangeStr)
    local out = {}
    for tok in (rangeStr or ""):gmatch("[^,]+") do
        local a, b = tok:match("^(%d+)%-(%d+)$")
        if a and b then
            a, b = tonumber(a), tonumber(b)
            if a and b and a <= b and (b - a) < 512 then
                for i = a, b do
                    out[#out + 1] = i
                end
            end
        else
            local single = tonumber(tok)
            if single then
                out[#out + 1] = single
            end
        end
    end
    return out
end

function Uplink.New(callbacks)
    local self = setmetatable({}, Uplink)
    self.cb = callbacks -- { onQuery, onCall, onStreamCall, onSack, onSync, onDiagnostic, sendResponse }
    self.multipart = {} -- callId -> { total, parts = {}, ns, method, flags, updatedAt }
    self.idempotentReq = {} -- callId -> canonicalBody
    self.idempotentRes = {} -- callId -> { nsId, topicId, status, payload, isMiniPack }
    self.idempotentOrder = {}
    self.maxIdempotent = 128
    self.badChecksums = 0
    self.pendingClick = nil

    -- Universal two-stage hardware click button (hidden until a handler requests hardware click)
    local btn = CreateFrame("Button", "WowBridgeActionButton", UIParent, "UIPanelButtonTemplate")
    btn:SetSize(220, 36)
    btn:SetPoint("CENTER", UIParent, "CENTER", 0, 0)
    btn:SetFrameStrata("TOOLTIP")
    btn:SetFrameLevel(10001)
    btn:SetText("WowBridge: Confirm Action")
    btn:Hide()
    btn:SetScript("OnClick", function()
        self:_onHardwareClick()
    end)
    self.actionButton = btn
    return self
end

function Uplink:_recordIdempotent(callId, body, respRecord)
    if not self.idempotentReq[callId] then
        self.idempotentOrder[#self.idempotentOrder + 1] = callId
        if #self.idempotentOrder > self.maxIdempotent then
            local oldest = table.remove(self.idempotentOrder, 1)
            self.idempotentReq[oldest] = nil
            self.idempotentRes[oldest] = nil
        end
    end
    self.idempotentReq[callId] = body
    if respRecord then
        self.idempotentRes[callId] = respRecord
    end
end

function Uplink:Tick()
    local now = nowSec()
    -- Expire pending hardware click
    if self.pendingClick and now > self.pendingClick.expiresAt then
        local p = self.pendingClick
        self.pendingClick = nil
        self.actionButton:Hide()
        local rec = {
            nsId = p.nsId,
            topicId = p.topicId,
            status = Protocol.STATUS.EXPIRED,
            payload = MiniPack.Encode({ error = "hardware click expired" }),
            isMiniPack = true,
        }
        self:_recordIdempotent(p.callId, p.body, rec)
        self.cb.sendResponse(p.callId, rec.nsId, rec.topicId, rec.status, rec.payload, rec.isMiniPack)
    end
    -- Expire stale multipart uplink chunks (> 15s)
    for cid, mp in pairs(self.multipart) do
        if now - mp.updatedAt > 15 then
            self.multipart[cid] = nil
        end
    end
end

function Uplink:_onHardwareClick()
    local p = self.pendingClick
    self.pendingClick = nil
    self.actionButton:Hide()
    if not p then
        return
    end
    if nowSec() > p.expiresAt then
        local rec = {
            nsId = p.nsId,
            topicId = p.topicId,
            status = Protocol.STATUS.EXPIRED,
            payload = MiniPack.Encode({ error = "hardware click expired" }),
            isMiniPack = true,
        }
        self:_recordIdempotent(p.callId, p.body, rec)
        self.cb.sendResponse(p.callId, rec.nsId, rec.topicId, rec.status, rec.payload, rec.isMiniPack)
        return
    end

    local okVal, valid, reason = pcall(p.validateFn)
    if not okVal or not valid then
        local rec = {
            nsId = p.nsId,
            topicId = p.topicId,
            status = Protocol.STATUS.REJECTED,
            payload = MiniPack.Encode({ error = tostring(reason or "validation failed") }),
            isMiniPack = true,
        }
        self:_recordIdempotent(p.callId, p.body, rec)
        self.cb.sendResponse(p.callId, rec.nsId, rec.topicId, rec.status, rec.payload, rec.isMiniPack)
        return
    end

    local okExec, res, errStatus = pcall(p.execFn)
    local rec
    if not okExec then
        rec = {
            nsId = p.nsId,
            topicId = p.topicId,
            status = Protocol.STATUS.FAILED,
            payload = MiniPack.Encode({ error = tostring(res) }),
            isMiniPack = true,
        }
    elseif errStatus and errStatus ~= Protocol.STATUS.OK then
        rec = {
            nsId = p.nsId,
            topicId = p.topicId,
            status = errStatus,
            payload = res ~= nil and MiniPack.Encode(res) or "",
            isMiniPack = res ~= nil,
        }
    else
        rec = {
            nsId = p.nsId,
            topicId = p.topicId,
            status = Protocol.STATUS.OK,
            payload = MiniPack.Encode(res),
            isMiniPack = true,
        }
    end
    self:_recordIdempotent(p.callId, p.body, rec)
    self.cb.sendResponse(p.callId, rec.nsId, rec.topicId, rec.status, rec.payload, rec.isMiniPack)
end

function Uplink:RequestHardwareClick(callId, body, nsId, topicId, validateFn, execFn, opts)
    if self.pendingClick then
        return Protocol.STATUS.BUSY, MiniPack.Encode({ error = "another action is pending click" })
    end
    local okVal, valid, reason = pcall(validateFn)
    if not okVal or not valid then
        return Protocol.STATUS.REJECTED, MiniPack.Encode({ error = tostring(reason or "pre-check failed") })
    end
    self.actionButton:Show()
    local cx, cy = self.actionButton:GetCenter()
    local uw = UIParent and UIParent.GetWidth and UIParent:GetWidth() or 1
    local uh = UIParent and UIParent.GetHeight and UIParent:GetHeight() or 1
    if not cx or not cy or uw <= 0 or uh <= 0 then
        self.actionButton:Hide()
        return Protocol.STATUS.FAILED, MiniPack.Encode({ error = "button geometry unavailable" })
    end
    local ttlSec = (opts and opts.ttlSec) or 12
    self.pendingClick = {
        callId = callId,
        body = body,
        nsId = nsId,
        topicId = topicId,
        validateFn = validateFn,
        execFn = execFn,
        expiresAt = nowSec() + ttlSec,
    }
    local xRatio = math.floor((cx / uw) * 10000 + 0.5)
    local yRatio = math.floor((1 - cy / uh) * 10000 + 0.5)
    return Protocol.STATUS.PENDING_CLICK, MiniPack.Encode({
        x = xRatio,
        y = yRatio,
        ttl_ms = math.floor(ttlSec * 1000),
    })
end

local function decodePayloadToken(tok)
    if not tok or tok == "~" then
        return ""
    end
    return MiniPack.Base64UrlDecode(tok)
end

function Uplink:_dispatchCommand(callId, canonicalBody, ns, method, flags, rawPayload)
    -- Idempotency check
    local prevBody = self.idempotentReq[callId]
    if prevBody ~= nil then
        if prevBody ~= canonicalBody then
            self.cb.sendResponse(
                callId, 0, 0, Protocol.STATUS.REJECTED,
                MiniPack.Encode({ error = "call_id reused with different payload" }), true
            )
            return
        end
        local prevRes = self.idempotentRes[callId]
        if prevRes then
            self.cb.sendResponse(callId, prevRes.nsId, prevRes.topicId, prevRes.status, prevRes.payload, prevRes.isMiniPack)
        end
        return
    end
    self:_recordIdempotent(callId, canonicalBody, nil)

    local isStreaming = (CRC.band(flags, 2) ~= 0)
    local allowClick = (CRC.band(flags, 1) ~= 0)
    if isStreaming then
        self.cb.onStreamCall(callId, ns, method, rawPayload)
    else
        self.cb.onCall(callId, canonicalBody, ns, method, rawPayload, allowClick, function(nsId, topicId, status, payload, isMiniPack)
            if status ~= Protocol.STATUS.PENDING_CLICK then
                self:_recordIdempotent(callId, canonicalBody, {
                    nsId = nsId,
                    topicId = topicId,
                    status = status,
                    payload = payload,
                    isMiniPack = isMiniPack,
                })
            end
            self.cb.sendResponse(callId, nsId, topicId, status, payload, isMiniPack)
        end)
    end
end

--- Handle raw argument string passed to `/wb9 <msg>`.
function Uplink:HandleSlash(msg)
    msg = trim(msg)
    local body, hexCrc = msg:match("^(.-)%s+#(%x%x%x%x)$")
    if not body or not hexCrc then
        -- Human diagnostic / interactive slash commands (no #crc16)
        if self.cb.onDiagnostic then
            self.cb.onDiagnostic(msg)
        end
        return false
    end

    if CRC.CRC16Hex(body) ~= string.lower(hexCrc) then
        self.badChecksums = self.badChecksums + 1
        return false
    end

    local op, rest = body:match("^(%S+)%s*(.-)$")
    if op == "q" then
        local callIdStr, specs = rest:match("^(%d+)%s+(.+)$")
        local callId = tonumber(callIdStr)
        if not callId or callId < 1 or callId > 65535 then
            return false
        end
        for rawSpec in specs:gmatch("[^;]+") do
            local spec = trim(rawSpec)
            local target, b64 = spec:match("^(%S+)%s+(%S+)$")
            if not target then
                target, b64 = spec, "~"
            end
            local ns, method = target:match("^([^:]+):(.+)$")
            if ns and method then
                local raw, err = decodePayloadToken(b64)
                if raw ~= nil then
                    self.cb.onQuery(callId, ns, method, raw)
                else
                    self.cb.sendResponse(callId, 0, 0, Protocol.STATUS.BAD_PARAMS, MiniPack.Encode({ error = err }), true)
                end
            end
        end
        return true

    elseif op == "c" then
        local callIdStr, target, flagsHex, b64 = rest:match("^(%d+)%s+(%S+)%s+(%x+)%s+(%S+)$")
        local callId = tonumber(callIdStr)
        local flags = tonumber(flagsHex or "0", 16)
        local ns, method
        if target then
            ns, method = target:match("^([^:]+):(.+)$")
        end
        if not callId or not ns or not method or not flags then
            return false
        end
        local raw, err = decodePayloadToken(b64)
        if raw == nil then
            self.cb.sendResponse(callId, 0, 0, Protocol.STATUS.BAD_PARAMS, MiniPack.Encode({ error = err }), true)
            return true
        end
        self:_dispatchCommand(callId, body, ns, method, flags, raw)
        return true

    elseif op == "m" then
        local callIdStr, partStr, totalStr, target, flagsHex, chunkB64 =
            rest:match("^(%d+)%s+(%d+)/(%d+)%s+(%S+)%s+(%x+)%s+(%S+)$")
        local callId = tonumber(callIdStr)
        local part = tonumber(partStr)
        local total = tonumber(totalStr)
        local flags = tonumber(flagsHex or "0", 16)
        local ns, method
        if target then
            ns, method = target:match("^([^:]+):(.+)$")
        end
        if not callId or not part or not total or total < 1 or part >= total or not ns or not method then
            return false
        end
        local mp = self.multipart[callId]
        if not mp or mp.total ~= total then
            mp = { total = total, parts = {}, count = 0, ns = ns, method = method, flags = flags, updatedAt = nowSec() }
            self.multipart[callId] = mp
        end
        mp.updatedAt = nowSec()
        if mp.parts[part] == nil then
            mp.parts[part] = chunkB64
            mp.count = mp.count + 1
        end
        if mp.count == mp.total then
            self.multipart[callId] = nil
            local joined = {}
            for i = 0, mp.total - 1 do
                joined[i + 1] = mp.parts[i]
            end
            local fullB64 = table.concat(joined)
            local raw, err = decodePayloadToken(fullB64)
            if raw == nil then
                self.cb.sendResponse(callId, 0, 0, Protocol.STATUS.BAD_PARAMS, MiniPack.Encode({ error = err }), true)
                return true
            end
            local canonical = string.format("m:%d:%s:%s:%x:%s", callId, mp.ns, mp.method, mp.flags, fullB64)
            self:_dispatchCommand(callId, canonical, mp.ns, mp.method, mp.flags, raw)
        end
        return true

    elseif op == "r" then
        local callIdStr, rangeStr = rest:match("^(%d+)%s+(%S+)$")
        local callId = tonumber(callIdStr)
        if callId and rangeStr then
            local indices = parseRanges(rangeStr)
            self.cb.onSack(callId, indices)
            return true
        end

    elseif op == "sync" then
        self.cb.onSync()
        return true
    end

    return false
end

NS.Uplink = Uplink
return Uplink

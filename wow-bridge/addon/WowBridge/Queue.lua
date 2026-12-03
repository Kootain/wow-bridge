-- WowBridge: 4-Level Strict Priority + Per-Namespace Weighted DRR Queue,
-- Per-Namespace Fault Isolation, Latest-Only Coalescing & SACK ResponseCache.
-- See `docs/TRANSPORT_SCHEDULING.md` for full scheduling invariants.

local _, NS = ...
NS = NS or {}

local Protocol = NS.Protocol
local tconcat = table.concat

local DEFAULT_QUANTUM = 287
local MIN_QUANTUM = 64
local MAX_QUANTUM = 1440
local DEFAULT_NS_MAX_PACKETS = 1024

local Queue = {}
Queue.__index = Queue

Queue.PRIORITY = Protocol.PRIORITY

local function newPriorityBucket()
    return {
        subqueues = {},  -- nsId -> { head, tail, items, count, bytes, deficit }
        activeList = {}, -- integer-indexed ring of nsIds with count > 0
        activeHead = 1,
        activeTail = 0,
        activeSet = {},  -- nsId -> true
    }
end

local function newSubqueue()
    return {
        head = 1,
        tail = 0,
        items = {},
        count = 0,
        bytes = 0,
        deficit = 0,
    }
end

function Queue.New(maxPackets)
    local self = setmetatable({}, Queue)
    self.maxPackets = maxPackets or 8192
    self.buckets = {
        [0] = newPriorityBucket(), -- CRITICAL
        [1] = newPriorityBucket(), -- HIGH
        [2] = newPriorityBucket(), -- NORMAL
        [3] = newPriorityBucket(), -- LOW
    }
    self.totalPackets = 0
    self.totalBytes = 0
    self.droppedPackets = 0
    self.nsCounts = {}     -- nsId -> total queued packets across all priorities
    self.nsWeights = {}    -- nsId -> DRR quantum in bytes (declared dataBytes)
    self.nsLimits = {}     -- nsId -> independent per-namespace packet quota
    self.nsDropped = {}    -- nsId -> packets dropped due to quota/overflow
    self.activePublish = {} -- "nsId:topicId" -> remaining chunk count in queue
    self.responseCache = {} -- callId -> { chunks = { [0]=encodedPkt, ... }, total = N, expiresAt = sec, bytes = B }
    self.responseCacheOrder = {}
    self.responseCacheBytes = 0
    self.maxCacheBytes = 512 * 1024
    return self
end

local function pubKey(nsId, topicId)
    return tostring(nsId) .. ":" .. tostring(topicId)
end

--- Configure a namespace's DRR quantum (bytes) and independent packet quota.
function Queue:SetNamespaceConfig(nsId, weightBytes, maxPackets)
    nsId = nsId or 0
    if weightBytes ~= nil then
        local w = math.floor(tonumber(weightBytes) or DEFAULT_QUANTUM)
        if w < MIN_QUANTUM then w = MIN_QUANTUM elseif w > MAX_QUANTUM then w = MAX_QUANTUM end
        self.nsWeights[nsId] = w
    end
    if maxPackets ~= nil then
        local lim = math.floor(tonumber(maxPackets) or DEFAULT_NS_MAX_PACKETS)
        if lim < 16 then lim = 16 end
        self.nsLimits[nsId] = lim
    end
end

function Queue:GetQuantum(nsId)
    return self.nsWeights[nsId or 0] or DEFAULT_QUANTUM
end

function Queue:GetNamespaceLimit(nsId)
    return self.nsLimits[nsId or 0] or DEFAULT_NS_MAX_PACKETS
end

function Queue:NamespaceSize(nsId)
    return self.nsCounts[nsId or 0] or 0
end

function Queue:NamespaceDropped(nsId)
    return self.nsDropped[nsId or 0] or 0
end

function Queue:IsPublishActive(nsId, topicId)
    local cnt = self.activePublish[pubKey(nsId, topicId)]
    return cnt ~= nil and cnt > 0
end

function Queue:_decPublish(item)
    if item.kind == Protocol.KIND_PUBLISH then
        local k = pubKey(item.nsId, item.topicId)
        local c = (self.activePublish[k] or 0) - 1
        if c <= 0 then
            self.activePublish[k] = nil
        else
            self.activePublish[k] = c
        end
    end
end

local function activePush(b, nsId)
    if not b.activeSet[nsId] then
        b.activeTail = b.activeTail + 1
        b.activeList[b.activeTail] = nsId
        b.activeSet[nsId] = true
    end
end

--- New-flow / sparse-flow boost (FQ-CoDel style): a namespace transitioning from idle
--- to active joins the FRONT of the active ring so it gets immediate first-frame service
--- ahead of long-backlogged bulk flows, then rotates to the tail for steady-state DRR.
local function activePushFront(b, nsId)
    if not b.activeSet[nsId] then
        if b.activeHead > b.activeTail then
            b.activeHead = 1
            b.activeTail = 1
            b.activeList[1] = nsId
        else
            b.activeHead = b.activeHead - 1
            b.activeList[b.activeHead] = nsId
        end
        b.activeSet[nsId] = true
    end
end

local function activePop(b)
    if b.activeHead > b.activeTail then
        return nil
    end
    local nsId = b.activeList[b.activeHead]
    b.activeList[b.activeHead] = nil
    b.activeHead = b.activeHead + 1
    if b.activeHead > b.activeTail then
        b.activeHead = 1
        b.activeTail = 0
    end
    b.activeSet[nsId] = nil
    return nsId
end

local function activeCount(b)
    if b.activeHead > b.activeTail then
        return 0
    end
    return b.activeTail - b.activeHead + 1
end

function Queue:_popSubqueue(prio, nsId)
    local b = self.buckets[prio]
    local sq = b.subqueues[nsId]
    if not sq or sq.count == 0 then
        return nil
    end
    local item = sq.items[sq.head]
    sq.items[sq.head] = nil
    sq.head = sq.head + 1
    sq.count = sq.count - 1
    local sz = #item.encoded
    sq.bytes = math.max(0, sq.bytes - sz)
    if sq.count == 0 then
        sq.head = 1
        sq.tail = 0
        sq.deficit = 0
    end

    self.totalPackets = math.max(0, self.totalPackets - 1)
    self.totalBytes = math.max(0, self.totalBytes - sz)
    local nc = (self.nsCounts[nsId] or 1) - 1
    if nc <= 0 then
        self.nsCounts[nsId] = nil
    else
        self.nsCounts[nsId] = nc
    end
    self:_decPublish(item)
    return item
end

function Queue:_evictFromNamespace(nsId, incomingPrio)
    -- Only evict from THIS namespace's own lower-priority buckets
    local evicted = self:_popSubqueue(3, nsId)
    if not evicted and incomingPrio < 2 then
        evicted = self:_popSubqueue(2, nsId)
    end
    return evicted ~= nil
end

function Queue:_evictLargestOffender(incomingPrio)
    local maxPrio = (incomingPrio < 2) and 2 or 3
    for prio = 3, maxPrio, -1 do
        local b = self.buckets[prio]
        local worstNs = nil
        local worstCount = 0
        for nsId, sq in pairs(b.subqueues) do
            if sq.count > worstCount then
                worstCount = sq.count
                worstNs = nsId
            end
        end
        if worstNs ~= nil then
            self:_popSubqueue(prio, worstNs)
            self.nsDropped[worstNs] = (self.nsDropped[worstNs] or 0) + 1
            return true
        end
    end
    return false
end

--- Push one already-encoded packet descriptor into `(priority, nsId)` subqueue.
function Queue:Push(priority, item)
    local prio = priority
    if prio == nil or prio < 0 or prio > 3 then
        prio = Protocol.PRIORITY.NORMAL
    end
    local nsId = item.nsId or 0

    -- 1. Enforce independent per-namespace quota (fault isolation: never evicts another plugin!)
    local nsLimit = self:GetNamespaceLimit(nsId)
    if (self.nsCounts[nsId] or 0) >= nsLimit then
        if not self:_evictFromNamespace(nsId, prio) then
            self.nsDropped[nsId] = (self.nsDropped[nsId] or 0) + 1
            self.droppedPackets = self.droppedPackets + 1
            return false
        end
        self.nsDropped[nsId] = (self.nsDropped[nsId] or 0) + 1
        self.droppedPackets = self.droppedPackets + 1
    end

    -- 2. Enforce global safety ceiling (penalize largest offender only)
    if self.totalPackets >= self.maxPackets then
        if not self:_evictLargestOffender(prio) then
            self.nsDropped[nsId] = (self.nsDropped[nsId] or 0) + 1
            self.droppedPackets = self.droppedPackets + 1
            return false
        end
        self.droppedPackets = self.droppedPackets + 1
    end

    local b = self.buckets[prio]
    local sq = b.subqueues[nsId]
    if not sq then
        sq = newSubqueue()
        b.subqueues[nsId] = sq
    end

    local wasEmpty = (sq.count == 0)
    sq.tail = sq.tail + 1
    sq.items[sq.tail] = item
    sq.count = sq.count + 1
    local sz = #item.encoded
    sq.bytes = sq.bytes + sz
    if wasEmpty then
        activePushFront(b, nsId)
    else
        activePush(b, nsId)
    end

    self.totalPackets = self.totalPackets + 1
    self.totalBytes = self.totalBytes + sz
    self.nsCounts[nsId] = (self.nsCounts[nsId] or 0) + 1
    if item.kind == Protocol.KIND_PUBLISH then
        local k = pubKey(nsId, item.topicId)
        self.activePublish[k] = (self.activePublish[k] or 0) + 1
    end
    return true
end

--- Remove all queued packets owned by `nsId` across all priorities (called on app:Unregister()).
function Queue:PurgeNamespace(nsId)
    nsId = nsId or 0
    local removed = 0
    for prio = 0, 3 do
        local b = self.buckets[prio]
        local sq = b.subqueues[nsId]
        if sq and sq.count > 0 then
            while sq.count > 0 do
                self:_popSubqueue(prio, nsId)
                removed = removed + 1
            end
        end
        b.subqueues[nsId] = nil
    end
    self.nsWeights[nsId] = nil
    self.nsLimits[nsId] = nil
    return removed
end

--- Pack packets into `maxBytes` using Strict Priority (0..3) + Per-Namespace Weighted DRR.
--- Returns packed byte string, or `(nil, smallestOversizedLen)` if empty / head exceeds maxBytes.
--- Items sharing a non-nil `repeatKey` are spaced across separate DATA blocks for temporal diversity.
function Queue:PackBlock(maxBytes)
    if self.totalPackets == 0 or maxBytes < Protocol.PKT_HEADER_SIZE then
        return nil
    end
    local parts = {}
    local used = 0
    local minOversized = nil
    local seenRepeatKeys = {}

    for prio = 0, 3 do
        local b = self.buckets[prio]
        local cannotFitStreak = 0
        local maxSteps = math.max(32, activeCount(b) * 16)
        local steps = 0
        local deferredNs = {}

        while activeCount(b) > 0 and (maxBytes - used) >= Protocol.PKT_HEADER_SIZE and steps < maxSteps do
            steps = steps + 1
            local nsId = activePop(b)
            local sq = b.subqueues[nsId]
            if not sq or sq.count == 0 then
                -- Stale active entry (e.g. purged or emptied by eviction); drop from ring
            else
                local head = sq.items[sq.head]
                local headSz = #head.encoded
                if head.repeatKey and seenRepeatKeys[head.repeatKey] then
                    -- Hold duplicate repeat copy until the next DATA block for temporal diversity
                    deferredNs[#deferredNs + 1] = nsId
                elseif used + headSz > maxBytes then
                    -- Cannot fit in remaining space of this frame; keep deficit untouched
                    if used == 0 and (minOversized == nil or headSz < minOversized) then
                        minOversized = headSz
                    end
                    activePush(b, nsId)
                    cannotFitStreak = cannotFitStreak + 1
                    if cannotFitStreak >= activeCount(b) then
                        break
                    end
                else
                    sq.deficit = sq.deficit + self:GetQuantum(nsId)
                    local sent = 0
                    local hitFrameFull = false
                    local hitRepeatHold = false

                    while sq.count > 0 do
                        local h = sq.items[sq.head]
                        if h.repeatKey and seenRepeatKeys[h.repeatKey] then
                            hitRepeatHold = true
                            break
                        end
                        local sz = #h.encoded
                        if sz > sq.deficit then
                            break
                        end
                        if used + sz > maxBytes then
                            hitFrameFull = true
                            break
                        end
                        local item = self:_popSubqueue(prio, nsId)
                        parts[#parts + 1] = item.encoded
                        used = used + sz
                        sq.deficit = sq.deficit - sz
                        sent = sent + 1
                        if item.repeatKey then
                            seenRepeatKeys[item.repeatKey] = true
                        end
                    end

                    if sq.count > 0 then
                        if (hitFrameFull or hitRepeatHold) and sent > 0 then
                            -- Anti-hoarding guard: do not carry leftover bonus credit across frames
                            sq.deficit = 0
                        end
                        if hitRepeatHold then
                            deferredNs[#deferredNs + 1] = nsId
                        else
                            activePush(b, nsId)
                        end
                    else
                        sq.deficit = 0
                    end

                    if sent > 0 then
                        cannotFitStreak = 0
                    end
                end
            end
        end

        for i = 1, #deferredNs do
            activePush(b, deferredNs[i])
        end
    end

    if #parts == 0 then
        return nil, minOversized
    end
    return tconcat(parts)
end

function Queue:Size()
    return self.totalPackets
end

function Queue:PendingBytes()
    return self.totalBytes
end

--- Store encoded response chunks in short-lived SACK ResponseCache.
function Queue:CacheResponse(callId, encodedChunksByZeroIdx, totalChunks, nowSec, ttlSec, nsId)
    self:PruneResponseCache(nowSec)
    local totalBytes = 0
    for i = 0, totalChunks - 1 do
        totalBytes = totalBytes + #(encodedChunksByZeroIdx[i] or "")
    end
    while self.responseCacheBytes + totalBytes > self.maxCacheBytes and #self.responseCacheOrder > 0 do
        local oldestId = table.remove(self.responseCacheOrder, 1)
        local old = self.responseCache[oldestId]
        if old then
            self.responseCacheBytes = math.max(0, self.responseCacheBytes - old.bytes)
            self.responseCache[oldestId] = nil
        end
    end

    if self.responseCache[callId] then
        self.responseCacheBytes = math.max(0, self.responseCacheBytes - self.responseCache[callId].bytes)
    else
        self.responseCacheOrder[#self.responseCacheOrder + 1] = callId
    end
    self.responseCache[callId] = {
        nsId = nsId or 0,
        chunks = encodedChunksByZeroIdx,
        total = totalChunks,
        expiresAt = (nowSec or 0) + (ttlSec or 30),
        bytes = totalBytes,
    }
    self.responseCacheBytes = self.responseCacheBytes + totalBytes
end

--- Re-enqueue missing 0-based chunk indices for a cached large response (SACK).
function Queue:RetransmitCached(callId, indices, nowSec)
    self:PruneResponseCache(nowSec)
    local entry = self.responseCache[callId]
    if not entry then
        return 0
    end
    entry.expiresAt = (nowSec or 0) + 30 -- sliding TTL renewal
    local count = 0
    for i = 1, #indices do
        local idx = indices[i]
        local enc = entry.chunks[idx]
        if enc then
            self:Push(Protocol.PRIORITY.HIGH, {
                kind = Protocol.KIND_RESPONSE,
                nsId = entry.nsId or 0,
                topicId = 0,
                encoded = enc,
            })
            count = count + 1
        end
    end
    return count
end

function Queue:PruneResponseCache(nowSec)
    nowSec = nowSec or 0
    local kept = {}
    for i = 1, #self.responseCacheOrder do
        local cid = self.responseCacheOrder[i]
        local entry = self.responseCache[cid]
        if entry and entry.expiresAt > nowSec then
            kept[#kept + 1] = cid
        elseif entry then
            self.responseCacheBytes = math.max(0, self.responseCacheBytes - entry.bytes)
            self.responseCache[cid] = nil
        end
    end
    self.responseCacheOrder = kept
end

function Queue:Clear()
    for prio = 0, 3 do
        self.buckets[prio] = newPriorityBucket()
    end
    self.totalPackets = 0
    self.totalBytes = 0
    self.nsCounts = {}
    self.activePublish = {}
end

NS.Queue = Queue
return Queue

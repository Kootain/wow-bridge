-- WowBridge: Public Core API (`_G.WowBridge`), 4 Primitives, Auto-Manifest & Dynamic Auto-Scaler
-- Any WoW addon integrates with:
--   ## Dependencies: WowBridge
--   local app = WowBridge.App("my.plugin")
--   app:State("player", producerFn)
--   app:Emit("loot", { item = 6532, count = 1 })
--   app:Stream("orders", data, { mode = "ordered" | "latest", priority = "high" })
--   app:HandleQuery("bag.free", fn)
--   app:HandleCall("trade.accept", fn)
--   app:HandleStreamCall("ah.scan", fn)

local addonName, NS = ...
NS = NS or {}

local CRC = NS.CRC
local MiniPack = NS.MiniPack
local LZ = NS.LZ
local Protocol = NS.Protocol
local Queue = NS.Queue
local Renderer = NS.Renderer
local GlyphPanel = NS.GlyphPanel
local Uplink = NS.Uplink

local WowBridge = {}
_G.WowBridge = WowBridge

WowBridge.VERSION = "0.1.0"
WowBridge.PRIORITY = Protocol.PRIORITY
WowBridge.STATUS = Protocol.STATUS
WowBridge.Bytes = MiniPack.Bytes
WowBridge.MiniPack = MiniPack
WowBridge.LZ = LZ
WowBridge.CRC = CRC

local COMPRESS_THRESHOLD_BYTES = 512
local LARGE_RESPONSE_CHUNK_THRESHOLD = 4
local HEARTBEAT_INTERVAL_SEC = 2.0
local MANIFEST_KEEPALIVE_SEC = 2.5
local MTU_TARGET_WIRE_BYTES = 300
local DEFAULT_NS_MAX_PACKETS = 1024

local function normalizeDataTier(tier)
    if tier == nil then
        return nil
    end
    local s = string.lower(tostring(tier))
    if s == "none" or s == "off" then
        return "none"
    end
    local u = string.upper(s)
    if Renderer.TIER_BYTES[u] ~= nil then
        return u
    end
    return nil
end

local function dataSpecsEqual(a, b)
    if a == nil and b == nil then return true end
    if a == nil or b == nil then return false end
    return a.cols == b.cols and a.rows == b.rows
        and a.cellPx == b.cellPx and a.levels == b.levels
        and (a.localCal8 or false) == (b.localCal8 or false)
end

local function resolveAppDataBudget(opts)
    local tierName = normalizeDataTier(opts.dataTier)
    local useTurbo = (tierName == "TURBO")
    local bytes = nil
    if opts.dataBytes ~= nil then
        local n = tonumber(opts.dataBytes)
        if n then
            bytes = math.max(0, math.floor(n))
        end
    end
    if bytes == nil then
        if tierName ~= nil then
            bytes = Renderer.TIER_BYTES[tierName] or Renderer.TIER_BYTES.M
        else
            tierName = "M"
            bytes = Renderer.TIER_BYTES.M
        end
    elseif tierName == nil then
        tierName = (bytes == 0) and "none" or string.format("%dB", bytes)
    end
    return bytes, tierName, useTurbo
end

local state = {
    db = nil,
    initialized = false,
    enabled = true,
    profile = "auto", -- "auto" | "S" | "M" | "L" | "XL" | "off"
    epochId = 1,
    ctrlSeq = 0,
    fastSeq = 0,
    pktBlockSeq = 0,
    msgId = 0,
    manifestVer = 0,
    manifestDirty = true,
    renderer = nil,
    glyphPanel = nil,
    queue = nil,
    uplink = nil,

    appsByNs = {},
    appsById = {},
    nextNsId = 1,

    fastSlots = {}, -- flat list of { nsId, slotId, name, codec, producerFn, lastBytes }
    lastFastPayload = nil,

    currentDataTier = nil, -- nil (hidden) | Renderer.DATA_TIERS[name]
    dataTierDirty = false,
    hasActiveDataBlock = false,
    lastDataPacked = nil,
    lastDataSeq = 0,
    lastDataLayoutGen = -1,
    elapsedDataHold = 0,
    elapsedHeartbeat = 0,
    elapsedManifestKeepalive = 0,
    elapsedGlyphCheck = 0,
    lastReportedDrops = 0,
    elapsedAlign = 0,
    lastControlEncoded = nil,
    hasError = false,

    stats = {
        fastFrames = 0,
        fastOversized = 0,
        dataBlocks = 0,
        bytesSent = 0,
        eventsEmitted = 0,
        streamsQueued = 0,
    },
    fastWarnAt = {}, -- ["nsId:slotId"] -> last warn timestamp (rate-limit chat warnings)
}

local function nowSec()
    return (GetTime and GetTime()) or 0
end

local function isChatOpen()
    if not ChatEdit_GetActiveWindow then
        return false
    end
    local ok, eb = pcall(ChatEdit_GetActiveWindow)
    return ok and eb ~= nil
end

local function nextMsgId()
    state.msgId = (state.msgId % 65535) + 1
    return state.msgId
end

local function parsePriority(p, defaultPrio)
    if type(p) == "number" then
        return p
    elseif p == "critical" then
        return Protocol.PRIORITY.CRITICAL
    elseif p == "high" then
        return Protocol.PRIORITY.HIGH
    elseif p == "normal" then
        return Protocol.PRIORITY.NORMAL
    elseif p == "low" then
        return Protocol.PRIORITY.LOW
    end
    return defaultPrio or Protocol.PRIORITY.NORMAL
end

local function printMsg(msg)
    if DEFAULT_CHAT_FRAME then
        DEFAULT_CHAT_FRAME:AddMessage("|cff38bdf8[WowBridge]|r " .. tostring(msg))
    end
end

local function allocNsId(ns, requestedId)
    if requestedId and requestedId >= 1 and requestedId <= 255 and not state.appsById[requestedId] then
        return requestedId
    end
    while state.appsById[state.nextNsId] do
        state.nextNsId = (state.nextNsId % 255) + 1
    end
    local id = state.nextNsId
    state.nextNsId = (state.nextNsId % 255) + 1
    return id
end

local function allocTopicId(registry, name, requestedId)
    if registry.byName[name] then
        return registry.byName[name].id
    end
    if requestedId and requestedId >= 1 and requestedId <= 255 and not registry.byId[requestedId] then
        return requestedId
    end
    local id = registry.nextId
    while registry.byId[id] do
        id = (id % 255) + 1
    end
    registry.nextId = (id % 255) + 1
    return id
end

local function encodePayloadWithCodec(data, codec)
    if codec == "raw" then
        return tostring(data or ""), false
    end
    return MiniPack.Encode(data), true
end

local function maybeCompress(rawBytes, allowCompress, forceTry)
    if allowCompress and (forceTry or #rawBytes >= COMPRESS_THRESHOLD_BYTES) then
        local comp = LZ.Compress(rawBytes)
        if #comp < #rawBytes then
            return comp, true
        end
    end
    return rawBytes, false
end

--- Compute the single unified static DATA lane specification by summing all active
--- registered apps' declared `dataBytes` budgets (or applying manual `/wb9 profile`).
local function computeAllocatedDataSpec()
    if not state.enabled or state.profile == "off" then
        return nil
    end
    if state.profile ~= "auto" then
        return Renderer.DATA_TIERS[state.profile] or Renderer.DATA_TIERS.M
    end
    local totalBytes = 0
    local useTurbo = false
    for _, app in pairs(state.appsById) do
        local b = app.dataBytes
        if b == nil then
            b = Renderer.TIER_BYTES.M
        end
        totalBytes = totalBytes + b
        if app.useTurbo then
            useTurbo = true
        end
    end
    if totalBytes <= 0 then
        return nil
    end
    return Renderer.BuildDataSpecForBytes(totalBytes, useTurbo)
end

--- Compute shrink-safe, evenly-divisible max chunk payload for `nsId` using:
---   C_eff = min(B_i, C_total)
---   k = max(1, ceil(C_eff / MTU_TARGET_WIRE_BYTES))
---   maxChunkPayload = max(32, floor(C_eff / k) - (PKT_HEADER_SIZE + 4))
local function chooseChunkPayload(nsId, allocatedSpec)
    local spec = allocatedSpec or state.currentDataTier or computeAllocatedDataSpec() or Renderer.DATA_TIERS.M
    local cTotal = Protocol.MaxDataBlockBytes(spec.cols, spec.rows, spec.levels, spec.localCal8)
    local budget = cTotal
    if nsId and nsId > 0 then
        local app = state.appsById[nsId]
        if app and app.dataBytes and app.dataBytes > 0 then
            budget = app.dataBytes
        end
    else
        -- System packets (Manifest / Heartbeat): fit inside the smallest active app budget
        -- so shrinkage on unregister can never strand system frames.
        local minBudget = nil
        for _, app in pairs(state.appsById) do
            if app.dataBytes and app.dataBytes > 0 then
                if minBudget == nil or app.dataBytes < minBudget then
                    minBudget = app.dataBytes
                end
            end
        end
        if minBudget ~= nil then
            budget = minBudget
        end
    end

    local cEff = math.min(budget, cTotal)
    local k = math.max(1, math.ceil(cEff / MTU_TARGET_WIRE_BYTES))
    local chunkWire = math.floor(cEff / k)
    local overhead = Protocol.PKT_HEADER_SIZE + 4 -- 12B packet header + 4B tail msg_crc32
    return math.max(32, chunkWire - overhead)
end

local function enqueueMessage(opts)
    if not state.queue or not state.enabled or state.profile == "off" then
        return false
    end
    local allocatedSpec = computeAllocatedDataSpec()
    if not allocatedSpec then
        return false
    end
    local rawBytes = opts.rawBytes or ""
    local payload, compressed = maybeCompress(rawBytes, opts.compress ~= false, opts.forceCompress == true)
    local maxChunk = chooseChunkPayload(opts.nsId, allocatedSpec)
    local chunks = Protocol.SplitChunks(payload, maxChunk)
    local chunkTotal = #chunks
    local msgCrc = (chunkTotal > 1) and CRC.CRC32(payload) or nil
    local repeatCount = opts.repeatCount or 1
    if opts.singleChunkRepeatCount and chunkTotal == 1 then
        repeatCount = math.max(repeatCount, opts.singleChunkRepeatCount)
    end
    if repeatCount < 1 then repeatCount = 1 elseif repeatCount > 4 then repeatCount = 4 end

    local baseFlags = 0
    if compressed then baseFlags = baseFlags + Protocol.PKT_FLAG_COMPRESSED end
    if opts.isMiniPack then baseFlags = baseFlags + Protocol.PKT_FLAG_MINIPACK end

    local cacheMap = opts.cacheForSack and {} or nil

    for rep = 1, repeatCount do
        for idx = 1, chunkTotal do
            local cIdx = idx - 1
            local isLast = (idx == chunkTotal)
            -- Large response priority policy: chunk 0 = HIGH (instant ACK), rest = NORMAL so real-time events pass through
            local prio = opts.priority
            if opts.kind == Protocol.KIND_RESPONSE and chunkTotal > LARGE_RESPONSE_CHUNK_THRESHOLD then
                prio = (cIdx == 0) and Protocol.PRIORITY.HIGH or Protocol.PRIORITY.NORMAL
            end
            local statusMeta = opts.statusMeta or 0
            if opts.kind == Protocol.KIND_EVENT then
                statusMeta = rep - 1
            end

            local encoded = Protocol.EncodePacket({
                nsId = opts.nsId,
                kind = opts.kind,
                priority = prio,
                flags = baseFlags,
                topicId = opts.topicId,
                statusMeta = statusMeta,
                corrId = opts.corrId,
                chunkIdx = cIdx,
                chunkTotal = chunkTotal,
                payload = chunks[idx],
                msgCrc32 = isLast and msgCrc or nil,
            })

            if cacheMap and rep == 1 then
                cacheMap[cIdx] = encoded
            end

            local repeatKey = (repeatCount > 1)
                and string.format("%d:%d:%d:%d:%d", opts.kind or 0, opts.nsId or 0, opts.topicId or 0, opts.corrId or 0, cIdx)
                or nil
            state.queue:Push(prio, {
                kind = opts.kind,
                nsId = opts.nsId,
                topicId = opts.topicId,
                encoded = encoded,
                repeatKey = repeatKey,
            })
        end
    end

    if cacheMap and chunkTotal > 1 then
        state.queue:CacheResponse(opts.corrId, cacheMap, chunkTotal, nowSec(), 30, opts.nsId)
    end
    return true
end

local function buildManifestPayload()
    local apps = {}
    for _, app in pairs(state.appsById) do
        local function listEntries(reg, includeMode)
            local out = {}
            for _, entry in pairs(reg.byId) do
                if includeMode then
                    out[#out + 1] = { entry.id, entry.name, entry.mode or "ordered", entry.codec or "minipack" }
                else
                    out[#out + 1] = { entry.id, entry.name, entry.codec or "minipack" }
                end
            end
            table.sort(out, function(a, b) return a[1] < b[1] end)
            return out
        end
        apps[#apps + 1] = {
            id = app.id,
            ns = app.ns,
            version = app.version,
            states = listEntries(app.states, false),
            events = listEntries(app.events, false),
            streams = listEntries(app.streams, true),
            queries = listEntries(app.queries, false),
            calls = listEntries(app.calls, false),
        }
    end
    table.sort(apps, function(a, b) return a.id < b.id end)
    local payload = {
        epoch = state.epochId,
        manifest_ver = state.manifestVer,
        apps = apps,
    }
    if state.glyphPanel then
        local boxes = state.glyphPanel:GetManifestBoxes()
        if #boxes > 0 then
            payload.glyph_boxes = boxes
        end
    end
    return MiniPack.Encode(payload)
end

local function emitManifest(priority, isKeepalive)
    state.manifestDirty = false
    state.elapsedManifestKeepalive = 0
    local raw = buildManifestPayload()
    enqueueMessage({
        nsId = 0,
        kind = Protocol.KIND_CTRL,
        topicId = Protocol.CTRL_MANIFEST,
        priority = priority or Protocol.PRIORITY.HIGH,
        corrId = isKeepalive and nextMsgId() or state.manifestVer,
        rawBytes = raw,
        isMiniPack = true,
        compress = true,
        forceCompress = true,
    })
end

local function emitHeartbeat()
    local raw = MiniPack.Encode({
        epoch = state.epochId,
        server_time = GetServerTime and GetServerTime() or 0,
        uptime_ms = math.floor(nowSec() * 1000),
        queue_packets = state.queue and state.queue:Size() or 0,
        queue_bytes = state.queue and state.queue:PendingBytes() or 0,
        dropped_packets = state.queue and state.queue.droppedPackets or 0,
        profile = state.profile,
        data_tier = state.currentDataTier and state.currentDataTier.name or "OFF",
    })
    enqueueMessage({
        nsId = 0,
        kind = Protocol.KIND_CTRL,
        topicId = Protocol.CTRL_HEARTBEAT,
        priority = Protocol.PRIORITY.HIGH,
        corrId = state.ctrlSeq,
        rawBytes = raw,
        isMiniPack = true,
        compress = false,
    })
end

local function recomputeFastLaneGeometry()
    if not state.renderer then
        return
    end
    if not state.enabled or #state.fastSlots == 0 then
        state.renderer:ConfigureFastLane(nil, nil)
        if state.glyphPanel and state.glyphPanel:GetStats().modules > 0
            and (state.renderer:GetOpticalBottomY() + 4) ~= state.glyphPanel.auxOffsetY then
            pcall(state.glyphPanel.RequestRebuild, state.glyphPanel)
        end
        return
    end
    local declaredBytes = 0
    for _, app in pairs(state.appsById) do
        declaredBytes = declaredBytes + (app.fastBytes or 0)
    end
    local payloadBytes = (state.lastFastPayload and #state.lastFastPayload or 0) + 16
    local neededBytes = math.max(48, declaredBytes > 0 and declaredBytes or 64, payloadBytes)
    local cellsNeeded = math.ceil((neededBytes * 8) / 6)
    local cols = 20
    local rows = math.max(2, math.ceil(cellsNeeded / cols))
    if rows > 16 then
        cols = 32
        rows = math.max(2, math.ceil(cellsNeeded / cols))
    end
    if rows > 32 then
        cols = 48
        rows = math.max(2, math.ceil(cellsNeeded / cols))
    end
    if rows > 48 then
        cols = 64
        rows = math.min(255, math.max(2, math.ceil(cellsNeeded / cols)))
    end
    local prevOffsetX = state.renderer:ComputeDataOffsetX()
    local prevBottomY = state.renderer:GetOpticalBottomY()
    state.renderer:ConfigureFastLane(cols, rows, state.renderer.beaconCellPx)
    if state.currentDataTier and state.renderer:ComputeDataOffsetX() ~= prevOffsetX then
        state.dataTierDirty = true
    end
    if state.glyphPanel and state.glyphPanel:GetStats().modules > 0
        and (state.renderer:GetOpticalBottomY() ~= prevBottomY
            or (state.renderer:GetOpticalBottomY() + 4) ~= state.glyphPanel.auxOffsetY) then
        pcall(state.glyphPanel.RequestRebuild, state.glyphPanel)
    end
end

local function renderControlBeacon(forceToggle)
    if not state.renderer then
        return
    end
    if forceToggle then
        state.toggleBit = not state.toggleBit
    end
    local flags = 0
    if state.enabled then flags = flags + Protocol.CTRL_FLAG_ACTIVE end
    if state.hasError then flags = flags + Protocol.CTRL_FLAG_ERROR end
    if state.toggleBit then flags = flags + Protocol.CTRL_FLAG_TOGGLE end
    flags = flags + Protocol.CTRL_FLAG_UPLINK_READY
    if isChatOpen() then flags = flags + Protocol.CTRL_FLAG_CHAT_OPEN end

    local raw48 = Protocol.EncodeControlBeacon({
        flags = flags,
        epochId = state.epochId,
        ctrlSeq = state.ctrlSeq,
        layoutGen = state.renderer.layoutGen,
        lanes = state.renderer:GetActiveLanes(),
    })
    if raw48 ~= state.lastControlEncoded then
        state.lastControlEncoded = raw48
        state.renderer:RenderControlBeacon(raw48)
    end
end

--- Recompute static optical panel layout (FAST + DATA) after startup, app registration,
--- app unregistration, or manual `/wb9 profile` change.
local function recomputeLayout()
    if not state.renderer then
        return
    end
    recomputeFastLaneGeometry()
    local targetSpec = computeAllocatedDataSpec()
    if targetSpec == nil then
        if state.currentDataTier ~= nil then
            state.currentDataTier = nil
            state.hasActiveDataBlock = false
            state.lastDataPacked = nil
            state.dataTierDirty = false
            state.renderer:ConfigureDataLane(nil)
        end
    elseif not dataSpecsEqual(targetSpec, state.currentDataTier)
        or (state.renderer.dataSpec and state.renderer.dataSpec.offsetX ~= state.renderer:ComputeDataOffsetX()) then
        -- Applied atomically on the next tick right before rendering pixels (never unpainted black)
        state.dataTierDirty = true
    end
    if state.hasActiveDataBlock and state.currentDataTier and state.lastDataPacked
        and state.lastDataLayoutGen ~= state.renderer.layoutGen then
        local dataRaw = Protocol.EncodeDataFrame(state.renderer.layoutGen, state.lastDataSeq, state.lastDataPacked)
        state.renderer:RenderDataLaneBytes(dataRaw)
        state.lastDataLayoutGen = state.renderer.layoutGen
    end
    renderControlBeacon(false)
end

--- Unregister an app namespace, release its slots/handlers/queued packets, and re-initialize the optical panel layout.
function WowBridge.Unregister(ns)
    local app = state.appsByNs[ns]
    if not app then
        return false
    end
    local nsId = app.id
    app.unregistered = true
    state.appsByNs[ns] = nil
    state.appsById[nsId] = nil

    -- Purge any unsent packets and Glyph modules owned by the stopped app
    if state.queue then
        state.queue:PurgeNamespace(nsId)
    end
    if state.glyphPanel then
        state.glyphPanel:UnregisterNamespace(nsId)
    end

    -- Remove all FAST slots belonging to this app
    local kept = {}
    for i = 1, #state.fastSlots do
        if state.fastSlots[i].nsId ~= nsId then
            kept[#kept + 1] = state.fastSlots[i]
        end
    end
    state.fastSlots = kept
    state.lastFastPayload = nil

    state.manifestVer = (state.manifestVer + 1) % 65535
    state.manifestDirty = true
    recomputeLayout()
    return true
end

--- Register or retrieve an application namespace handle implementing the 4 primitives.
--- `opts`:
---   * `version` (number, default 1)
---   * `id` (optional explicit namespace id)
---   * `dataBytes` (optional number) — static per-block DATA byte budget (summed across active apps)
---   * `dataTier` ("none"|"S"|"M"|"L"|"XL"|"TURBO", default "M") — preset shorthand for `dataBytes`
---   * `fastBytes` (optional number) — pre-allocated FAST lane byte budget hint
---   * `maxQueuePackets` (optional number, default 1024) — isolated per-namespace queue cap
function WowBridge.App(ns, opts)
    assert(type(ns) == "string" and #ns > 0 and #ns <= 48, "WowBridge.App: namespace must be 1..48 chars")
    opts = opts or {}
    local existing = state.appsByNs[ns]
    if existing then
        local changed = false
        if opts.dataBytes ~= nil or opts.dataTier ~= nil then
            local bytes, tierName, useTurbo = resolveAppDataBudget(opts)
            if bytes ~= existing.dataBytes or tierName ~= existing.dataTier or useTurbo ~= existing.useTurbo then
                existing.dataBytes = bytes
                existing.dataTier = tierName
                existing.useTurbo = useTurbo
                changed = true
            end
        end
        if opts.fastBytes ~= nil and math.max(0, tonumber(opts.fastBytes) or 0) ~= existing.fastBytes then
            existing.fastBytes = math.max(0, tonumber(opts.fastBytes) or 0)
            changed = true
        end
        if opts.maxQueuePackets ~= nil then
            existing.maxQueuePackets = math.max(16, math.floor(tonumber(opts.maxQueuePackets) or DEFAULT_NS_MAX_PACKETS))
            changed = true
        end
        if changed then
            if state.queue then
                state.queue:SetNamespaceConfig(existing.id, existing.dataBytes, existing.maxQueuePackets)
            end
            state.manifestDirty = true
            recomputeLayout()
        end
        return existing.handle
    end

    local nsId = allocNsId(ns, opts.id)
    local dataBytes, dataTier, useTurbo = resolveAppDataBudget(opts)
    local maxQ = math.max(16, math.floor(tonumber(opts.maxQueuePackets) or DEFAULT_NS_MAX_PACKETS))
    local app = {
        id = nsId,
        ns = ns,
        version = opts.version or 1,
        dataBytes = dataBytes,
        dataTier = dataTier,
        useTurbo = useTurbo,
        fastBytes = math.max(0, tonumber(opts.fastBytes) or 0),
        maxQueuePackets = maxQ,
        unregistered = false,
        states  = { byName = {}, byId = {}, nextId = 1 },
        events  = { byName = {}, byId = {}, nextId = 1 },
        streams = { byName = {}, byId = {}, nextId = 1 },
        queries = { byName = {}, byId = {}, nextId = 1 },
        calls   = { byName = {}, byId = {}, nextId = 1 },
        streamCalls = { byName = {}, byId = {}, nextId = 1 },
    }
    state.appsByNs[ns] = app
    state.appsById[nsId] = app
    if state.queue then
        state.queue:SetNamespaceConfig(nsId, app.dataBytes, app.maxQueuePackets)
    end
    state.manifestVer = (state.manifestVer + 1) % 65535
    state.manifestDirty = true
    recomputeLayout()

    local handle = { id = nsId, ns = ns }
    app.handle = handle

    --- Stop and unregister this application, triggering optical panel re-initialization.
    function handle:Unregister()
        return WowBridge.Unregister(ns)
    end

    --- Register a generic business-agnostic Secret-Text Glyph Module on the unified AUX_ROI canvas.
    --- `opts`: `{ fields = { maxChars1, ... }, maxRows = N, kind = "rows"|"aura", modId = ..., unit = ..., groups = ... }`
    function handle:GlyphModule(key, gOpts)
        if not state.glyphPanel then
            error("WowBridge: GlyphPanel not initialized yet (call after ADDON_LOADED / PLAYER_LOGIN)")
        end
        return state.glyphPanel:RegisterModule(nsId, key, gOpts)
    end

    --- Primitive 1: State (~10ms real-time latest-value slot, dirty-driven every render frame)
    function handle:State(name, producerFn, sOpts)
        sOpts = sOpts or {}
        local slotId = allocTopicId(app.states, name, sOpts.id)
        local codec = sOpts.codec or "minipack"
        local entry = { id = slotId, name = name, codec = codec, producerFn = producerFn }
        app.states.byName[name] = entry
        app.states.byId[slotId] = entry

        -- Replace or append in flat fastSlots list
        local updated = false
        for i = 1, #state.fastSlots do
            local f = state.fastSlots[i]
            if f.nsId == nsId and f.slotId == slotId then
                f.producerFn = producerFn
                f.codec = codec
                updated = true
                break
            end
        end
        if not updated then
            state.fastSlots[#state.fastSlots + 1] = {
                nsId = nsId,
                slotId = slotId,
                name = name,
                codec = codec,
                producerFn = producerFn,
            }
        end
        state.manifestVer = (state.manifestVer + 1) % 65535
        state.manifestDirty = true
        recomputeFastLaneGeometry()
        return slotId
    end

    --- Primitive 2: Event (persistent u16 seq in SavedVariables, repeat=3, exact `lost`)
    function handle:Emit(name, data, eOpts)
        eOpts = eOpts or {}
        local topicId = allocTopicId(app.events, name, eOpts.id)
        local codec = eOpts.codec or "minipack"
        if not app.events.byName[name] then
            local entry = { id = topicId, name = name, codec = codec }
            app.events.byName[name] = entry
            app.events.byId[topicId] = entry
            state.manifestVer = (state.manifestVer + 1) % 65535
            state.manifestDirty = true
        end

        state.db = state.db or { eventSeq = {} }
        state.db.eventSeq = state.db.eventSeq or {}
        local seqKey = ns .. ":" .. name
        local seq = ((state.db.eventSeq[seqKey] or 0) % 65535) + 1
        state.db.eventSeq[seqKey] = seq

        local raw, isMp = encodePayloadWithCodec(data, codec)
        state.stats.eventsEmitted = state.stats.eventsEmitted + 1
        return enqueueMessage({
            nsId = nsId,
            kind = Protocol.KIND_EVENT,
            topicId = topicId,
            priority = parsePriority(eOpts.priority, Protocol.PRIORITY.HIGH),
            corrId = seq,
            repeatCount = eOpts.repeatCount or 3,
            rawBytes = raw,
            isMiniPack = isMp,
            compress = eOpts.compress ~= false,
        }), seq
    end

    --- Primitive 3: Stream (high-throughput ordered or latest-only coalesced stream)
    function handle:Stream(name, data, stOpts)
        stOpts = stOpts or {}
        local topicId = allocTopicId(app.streams, name, stOpts.id)
        local mode = stOpts.mode or "ordered" -- "ordered" | "latest"
        local codec = stOpts.codec or "minipack"
        if not app.streams.byName[name] then
            local entry = { id = topicId, name = name, mode = mode, codec = codec }
            app.streams.byName[name] = entry
            app.streams.byId[topicId] = entry
            state.manifestVer = (state.manifestVer + 1) % 65535
            state.manifestDirty = true
        end

        local kind = (mode == "latest") and Protocol.KIND_PUBLISH or Protocol.KIND_STREAM
        if kind == Protocol.KIND_PUBLISH and state.queue and state.queue:IsPublishActive(nsId, topicId) then
            return false
        end

        local raw, isMp = encodePayloadWithCodec(data, codec)
        state.stats.streamsQueued = state.stats.streamsQueued + 1
        local corrId = nextMsgId()
        return enqueueMessage({
            nsId = nsId,
            kind = kind,
            topicId = topicId,
            priority = parsePriority(stOpts.priority, Protocol.PRIORITY.NORMAL),
            statusMeta = stOpts.schemaVer or 0,
            corrId = corrId,
            repeatCount = stOpts.repeatCount or 1,
            rawBytes = raw,
            isMiniPack = isMp,
            compress = stOpts.compress ~= false,
        }), corrId
    end

    --- Primitive 4a: Read-only idempotent Query handler
    function handle:HandleQuery(method, fn, qOpts)
        qOpts = qOpts or {}
        local topicId = allocTopicId(app.queries, method, qOpts.id)
        local entry = { id = topicId, name = method, codec = qOpts.codec or "minipack", fn = fn }
        app.queries.byName[method] = entry
        app.queries.byId[topicId] = entry
        state.manifestVer = (state.manifestVer + 1) % 65535
        state.manifestDirty = true
        return topicId
    end

    --- Primitive 4b: Side-effecting idempotent Call handler (supports ctx:WithHardwareClick)
    function handle:HandleCall(method, fn, cOpts)
        cOpts = cOpts or {}
        local topicId = allocTopicId(app.calls, method, cOpts.id)
        local entry = { id = topicId, name = method, codec = cOpts.codec or "minipack", fn = fn }
        app.calls.byName[method] = entry
        app.calls.byId[topicId] = entry
        state.manifestVer = (state.manifestVer + 1) % 65535
        state.manifestDirty = true
        return topicId
    end

    --- Primitive 4c: Server-streaming Call handler (supports async ctx:Yield / ctx:Finish / ctx:Fail)
    function handle:HandleStreamCall(method, fn, scOpts)
        scOpts = scOpts or {}
        local topicId = allocTopicId(app.streamCalls, method, scOpts.id)
        local entry = { id = topicId, name = method, codec = scOpts.codec or "minipack", fn = fn }
        app.streamCalls.byName[method] = entry
        app.streamCalls.byId[topicId] = entry
        state.manifestVer = (state.manifestVer + 1) % 65535
        state.manifestDirty = true
        return topicId
    end

    return handle
end

function WowBridge:GetAnchorFrame()
    return state.renderer and state.renderer:GetAnchorFrame() or nil
end

function WowBridge:SetAuxRoi(enabled, offsetX, offsetY, widthPx, heightPx)
    if state.renderer then
        state.renderer:SetAuxRoi(enabled, offsetX, offsetY, widthPx, heightPx)
        if state.hasActiveDataBlock and state.currentDataTier and state.lastDataPacked
            and state.lastDataLayoutGen ~= state.renderer.layoutGen then
            local dataRaw = Protocol.EncodeDataFrame(state.renderer.layoutGen, state.lastDataSeq, state.lastDataPacked)
            state.renderer:RenderDataLaneBytes(dataRaw)
            state.lastDataLayoutGen = state.renderer.layoutGen
        end
        renderControlBeacon(false)
    end
end

function WowBridge:SetProfile(profile)
    if profile == "auto" or profile == "off" or Renderer.DATA_TIERS[profile] then
        state.profile = profile
        if state.db then state.db.profile = profile end
        if profile ~= "off" then
            state.manifestDirty = true
        end
        recomputeLayout()
        return true
    end
    return false
end

function WowBridge:GetStats()
    return {
        epochId = state.epochId,
        layoutGen = state.renderer and state.renderer.layoutGen or 0,
        fastFrames = state.stats.fastFrames,
        fastOversized = state.stats.fastOversized,
        dataBlocks = state.stats.dataBlocks,
        bytesSent = state.stats.bytesSent,
        eventsEmitted = state.stats.eventsEmitted,
        streamsQueued = state.stats.streamsQueued,
        queuePackets = state.queue and state.queue:Size() or 0,
        queueBytes = state.queue and state.queue:PendingBytes() or 0,
        droppedPackets = state.queue and state.queue.droppedPackets or 0,
        badUplinkCrcs = state.uplink and state.uplink.badChecksums or 0,
        dataTier = state.currentDataTier and state.currentDataTier.name or "OFF",
    }
end

local function sendResponsePacket(callId, nsId, topicId, status, rawPayload, isMiniPack)
    enqueueMessage({
        nsId = nsId,
        kind = Protocol.KIND_RESPONSE,
        topicId = topicId,
        priority = Protocol.PRIORITY.CRITICAL,
        statusMeta = status,
        corrId = callId,
        rawBytes = rawPayload or "",
        isMiniPack = isMiniPack,
        compress = true,
        cacheForSack = true,
        -- Single-chunk responses are not cached for SACK; send a temporally spaced duplicate
        -- across two consecutive DATA blocks so layout-transition frame loss never strands RPCs.
        singleChunkRepeatCount = 2,
    })
end

local function resolveStatusCode(s)
    if type(s) == "number" then return s end
    if s == "UNREADABLE" then return Protocol.STATUS.UNREADABLE end
    if s == "BAD_PARAMS" then return Protocol.STATUS.BAD_PARAMS end
    if s == "REJECTED" then return Protocol.STATUS.REJECTED end
    if s == "BUSY" then return Protocol.STATUS.BUSY end
    if s == "FAILED" then return Protocol.STATUS.FAILED end
    if s == "NO_HANDLER" then return Protocol.STATUS.NO_HANDLER end
    return Protocol.STATUS.FAILED
end

local function decodeUplinkParams(raw)
    if not raw or #raw == 0 then
        return {}
    end
    local ok, val = pcall(MiniPack.Decode, raw, 1)
    if ok then
        return val
    end
    return raw
end

local function handleUplinkQuery(callId, ns, method, rawParams)
    local app = state.appsByNs[ns]
    if not app then
        sendResponsePacket(callId, 0, 0, Protocol.STATUS.NO_HANDLER, MiniPack.Encode({ error = "unknown ns: " .. ns }), true)
        return
    end
    local entry = app.queries.byName[method]
    if not entry then
        sendResponsePacket(callId, app.id, 0, Protocol.STATUS.NO_HANDLER, MiniPack.Encode({ error = "unknown query: " .. method }), true)
        return
    end
    local params = (entry.codec == "raw") and rawParams or decodeUplinkParams(rawParams)
    local ok, res, errCode = pcall(entry.fn, params)
    if not ok then
        sendResponsePacket(callId, app.id, entry.id, Protocol.STATUS.FAILED, MiniPack.Encode({ error = tostring(res) }), true)
    elseif errCode ~= nil then
        sendResponsePacket(callId, app.id, entry.id, resolveStatusCode(errCode), res ~= nil and MiniPack.Encode(res) or "", res ~= nil)
    elseif res == nil then
        sendResponsePacket(callId, app.id, entry.id, Protocol.STATUS.UNREADABLE, "", false)
    else
        local outRaw, isMp = encodePayloadWithCodec(res, entry.codec)
        sendResponsePacket(callId, app.id, entry.id, Protocol.STATUS.OK, outRaw, isMp)
    end
end

local function handleUplinkCall(callId, canonicalBody, ns, method, rawParams, allowClick, finishFn)
    local app = state.appsByNs[ns]
    if not app then
        finishFn(0, 0, Protocol.STATUS.NO_HANDLER, MiniPack.Encode({ error = "unknown ns: " .. ns }), true)
        return
    end
    local entry = app.calls.byName[method]
    if not entry then
        finishFn(app.id, 0, Protocol.STATUS.NO_HANDLER, MiniPack.Encode({ error = "unknown call: " .. method }), true)
        return
    end

    local params = (entry.codec == "raw") and rawParams or decodeUplinkParams(rawParams)
    local deferredClick = nil
    local ctx = {
        callId = callId,
        allowHardwareClick = allowClick,
        WithHardwareClick = function(_, validateFn, execFn, opts)
            if not allowClick then
                deferredClick = { status = Protocol.STATUS.REJECTED, payload = MiniPack.Encode({ error = "hardware click not authorized by caller" }) }
                return nil
            end
            local st, pay = state.uplink:RequestHardwareClick(callId, canonicalBody, app.id, entry.id, validateFn, execFn, opts)
            deferredClick = { status = st, payload = pay }
            return nil
        end,
    }

    local ok, res, errCode = pcall(entry.fn, params, ctx)
    if deferredClick then
        finishFn(app.id, entry.id, deferredClick.status, deferredClick.payload, true)
        return
    end
    if not ok then
        finishFn(app.id, entry.id, Protocol.STATUS.FAILED, MiniPack.Encode({ error = tostring(res) }), true)
    elseif errCode ~= nil then
        finishFn(app.id, entry.id, resolveStatusCode(errCode), res ~= nil and MiniPack.Encode(res) or "", res ~= nil)
    else
        local outRaw, isMp = encodePayloadWithCodec(res, entry.codec)
        finishFn(app.id, entry.id, Protocol.STATUS.OK, outRaw, isMp)
    end
end

local function handleUplinkStreamCall(callId, ns, method, rawParams)
    local app = state.appsByNs[ns]
    if not app or not app.streamCalls.byName[method] then
        sendResponsePacket(callId, app and app.id or 0, 0, Protocol.STATUS.NO_HANDLER, MiniPack.Encode({ error = "unknown stream call" }), true)
        return
    end
    local entry = app.streamCalls.byName[method]
    local params = (entry.codec == "raw") and rawParams or decodeUplinkParams(rawParams)
    local batchSeq = 0
    local finished = false

    local function emitBatch(data, statusCode)
        if finished then return end
        local body, isMp = encodePayloadWithCodec(data, entry.codec)
        local payload = Protocol.u16be(batchSeq) .. body
        batchSeq = (batchSeq + 1) % 65536
        enqueueMessage({
            nsId = app.id,
            kind = Protocol.KIND_CALL_STREAM_CHUNK,
            topicId = entry.id,
            priority = Protocol.PRIORITY.NORMAL,
            statusMeta = statusCode,
            corrId = callId,
            rawBytes = payload,
            isMiniPack = isMp,
            compress = true,
            cacheForSack = false,
        })
    end

    local ctx = {
        callId = callId,
        Yield = function(_, batchData)
            emitBatch(batchData, Protocol.STATUS.OK)
        end,
        Finish = function(_, summaryData)
            emitBatch(summaryData, Protocol.STATUS.STREAM_FINAL)
            finished = true
        end,
        Fail = function(_, reason)
            if not finished then
                finished = true
                sendResponsePacket(callId, app.id, entry.id, Protocol.STATUS.FAILED, MiniPack.Encode({ error = tostring(reason) }), true)
            end
        end,
    }
    local ok, err = pcall(entry.fn, params, ctx)
    if not ok then
        ctx:Fail(err)
    end
end

local function handleDiagnosticCommand(msg)
    local cmd, arg = (msg or ""):match("^(%S*)%s*(.-)$")
    cmd = string.lower(cmd or "")
    if cmd == "test" then
        local raw = MiniPack.Encode({ kind = "test", ts = GetServerTime and GetServerTime() or 0, payload = string.rep("WB9_OK_", 24) })
        enqueueMessage({
            nsId = 0,
            kind = Protocol.KIND_CTRL,
            topicId = Protocol.CTRL_TEST_PATTERN,
            priority = Protocol.PRIORITY.HIGH,
            corrId = nextMsgId(),
            repeatCount = 2,
            rawBytes = raw,
            isMiniPack = true,
        })
        printMsg("Queued test pattern (" .. #raw .. "B, repeat=2).")
    elseif cmd == "burst" then
        local n = math.max(1, math.min(50, math.floor(tonumber(arg) or 10)))
        for i = 1, n do
            local raw = MiniPack.Encode({ seq = i, total = n, data = string.rep("0123456789ABCDEF", 12) })
            enqueueMessage({
                nsId = 0,
                kind = Protocol.KIND_CTRL,
                topicId = Protocol.CTRL_TEST_PATTERN,
                priority = Protocol.PRIORITY.HIGH,
                corrId = nextMsgId(),
                rawBytes = raw,
                isMiniPack = true,
            })
        end
        printMsg("Queued burst of " .. n .. " diagnostic messages.")
    elseif cmd == "profile" and arg ~= "" then
        local prof = (string.lower(arg) == "auto" or string.lower(arg) == "off") and string.lower(arg) or string.upper(arg)
        if WowBridge:SetProfile(prof) then
            printMsg("DATA lane profile set to: " .. prof)
        else
            printMsg("Invalid profile. Use: auto | S | M | L | XL | TURBO | off")
        end
    elseif cmd == "pos" then
        local xs, ys = arg:match("^(%-?%d+)%s+(%-?%d+)$")
        if xs and ys and state.renderer then
            local x, y = tonumber(xs), tonumber(ys)
            state.renderer.offsetX = x
            state.renderer.offsetY = y
            if state.db then
                state.db.offsetX = x
                state.db.offsetY = y
            end
            state.renderer:FitPixels()
            renderControlBeacon(false)
            printMsg(string.format("Beacon position moved to (%d, %d) px.", x, y))
        else
            printMsg(string.format("Current position: (%d, %d) px. Usage: /wb9 pos <x> <y>",
                state.renderer and state.renderer.offsetX or 4,
                state.renderer and state.renderer.offsetY or 4))
        end
    elseif cmd == "toggle" then
        state.enabled = not state.enabled
        if state.renderer then
            state.renderer:SetVisible(state.enabled)
        end
        printMsg("Enabled = " .. tostring(state.enabled))
    elseif cmd == "glyph" then
        if not state.glyphPanel then
            printMsg("GlyphPanel not initialized.")
            return
        end
        local sub, val = (arg or ""):match("^(%S*)%s*(.-)$")
        sub = string.lower(sub or "")
        if sub == "human" then
            state.glyphPanel:SetHumanMode(true)
            printMsg("Glyph canvas -> HUMAN readable mode (external decoder disabled; /wb9 glyph machine to restore).")
        elseif sub == "machine" then
            state.glyphPanel:SetHumanMode(false)
            printMsg("Glyph canvas -> MACHINE WkGlyph mode.")
        elseif sub == "hide" then
            state.glyphPanel:SetHidden(true)
            printMsg("Glyph canvas hidden (AUX_ROI OFF).")
        elseif sub == "show" then
            state.glyphPanel:SetHidden(false)
            printMsg("Glyph canvas shown.")
        elseif sub == "ratio" and val ~= "" then
            if state.glyphPanel:SetAspectRatio(val) then
                if state.db then state.db.glyphAspectRatio = state.glyphPanel.aspectRatio end
                printMsg(string.format("Glyph target aspect ratio set to %.2f.", state.glyphPanel.aspectRatio))
            else
                printMsg("Invalid ratio (use 0.25 .. 4.0).")
            end
        else
            local gs = state.glyphPanel:GetStats()
            printMsg(string.format(
                "Glyph: modules=%d size=%dx%dpx ratio=%.2f m=%d adv=%d mode=%s hidden=%s | /wb9 glyph human|machine|ratio <r>|hide|show",
                gs.modules, gs.width, gs.height, gs.aspectRatio, gs.m, gs.adv,
                gs.humanMode and "human" or "machine", tostring(gs.hidden)
            ))
        end
    elseif cmd == "apps" then
        local items = {}
        local sumData = 0
        for _, app in pairs(state.appsById) do
            local db = app.dataBytes or 0
            sumData = sumData + db
            local qn = state.queue and state.queue:NamespaceSize(app.id) or 0
            items[#items + 1] = string.format("%s(id=%d,data=%dB,fast=%dB,q=%d/%d)",
                app.ns, app.id, db, app.fastBytes or 0, qn, app.maxQueuePackets or DEFAULT_NS_MAX_PACKETS)
        end
        table.sort(items)
        local alloc = computeAllocatedDataSpec()
        local cap = alloc and Protocol.MaxDataBlockBytes(alloc.cols, alloc.rows, alloc.levels, alloc.localCal8) or 0
        printMsg(string.format("Registered apps (%d, sum=%dB -> %s cap=%dB): %s",
            #items, sumData, alloc and alloc.name or "OFF", cap,
            #items > 0 and table.concat(items, ", ") or "(none)"))
    elseif cmd == "diag" or cmd == "stats" then
        local s = WowBridge:GetStats()
        printMsg(string.format(
            "v%s | epoch=%d layoutGen=%d dataTier=%s | fast=%d(over=%d) dataBlocks=%d bytes=%d | q=%d(%dB) drop=%d badCrc=%d",
            WowBridge.VERSION, s.epochId, s.layoutGen, s.dataTier,
            s.fastFrames, s.fastOversized, s.dataBlocks, s.bytesSent, s.queuePackets, s.queueBytes, s.droppedPackets, s.badUplinkCrcs
        ))
    else
        printMsg("Commands: /wb9 diag | apps | test | burst [n] | profile <auto|S|M|L|XL|TURBO|off> | pos <x> <y> | toggle")
    end
end

--- Step one render frame tick (exposed for offline Lua test harnesses as well as OnUpdate).
function WowBridge:_Tick(elapsed)
    elapsed = elapsed or 0.016
    if not state.initialized or not state.renderer or not state.queue then
        return
    end

    state.uplink:Tick()

    state.elapsedAlign = state.elapsedAlign + elapsed
    if state.elapsedAlign >= 2.0 then
        state.elapsedAlign = 0
        pcall(state.renderer.AlignPixels, state.renderer)
    end

    if state.glyphPanel then
        state.elapsedGlyphCheck = state.elapsedGlyphCheck + elapsed
        if state.elapsedGlyphCheck >= 5.0 then
            state.elapsedGlyphCheck = 0
            pcall(state.glyphPanel.CheckGeometry, state.glyphPanel)
        end
    end

    -- 1. FAST Lane: dirty-checked EVERY render frame (no 50ms throttle -> ~10ms latency!)
    if state.enabled and #state.fastSlots > 0 then
        local tlvs = {}
        local tNow = nowSec()
        for i = 1, #state.fastSlots do
            local slot = state.fastSlots[i]
            local ok, val = pcall(slot.producerFn)
            if ok and val ~= nil then
                local raw, isMp = encodePayloadWithCodec(val, slot.codec)
                if #raw > Protocol.MAX_FAST_SLOT_BYTES then
                    state.stats.fastOversized = state.stats.fastOversized + 1
                    local warnKey = "over:" .. tostring(slot.nsId) .. ":" .. tostring(slot.slotId)
                    if not state.fastWarnAt[warnKey] or (tNow - state.fastWarnAt[warnKey]) >= 30.0 then
                        state.fastWarnAt[warnKey] = tNow
                        local appObj = state.appsById[slot.nsId]
                        local nsName = appObj and appObj.ns or ("ns#" .. tostring(slot.nsId))
                        printMsg(string.format(
                            "|cffff5555WARN:|r State slot '%s:%s' is %dB (> max %dB) and was skipped! Split into smaller slots or use Stream/Query.",
                            nsName, tostring(slot.name), #raw, Protocol.MAX_FAST_SLOT_BYTES
                        ))
                    end
                else
                    if #raw > Protocol.FAST_SLOT_WARN_BYTES then
                        local hintKey = "hint:" .. tostring(slot.nsId) .. ":" .. tostring(slot.slotId)
                        if not state.fastWarnAt[hintKey] then
                            state.fastWarnAt[hintKey] = tNow
                            local appObj = state.appsById[slot.nsId]
                            local nsName = appObj and appObj.ns or ("ns#" .. tostring(slot.nsId))
                            printMsg(string.format(
                                "|cfffbbf24HINT:|r State slot '%s:%s' is %dB (> %dB recommended); consider splitting or using Stream/Query to reduce 60Hz serialization.",
                                nsName, tostring(slot.name), #raw, Protocol.FAST_SLOT_WARN_BYTES
                            ))
                        end
                    end
                    tlvs[#tlvs + 1] = {
                        nsId = slot.nsId,
                        slotId = slot.slotId,
                        codec = isMp and Protocol.CODEC_MINIPACK or Protocol.CODEC_RAW,
                        data = raw,
                    }
                end
            end
        end
        local preview = Protocol.EncodeFastFrame(state.renderer.layoutGen, 0, tlvs)
        if preview ~= state.lastFastPayload then
            state.lastFastPayload = preview
            -- Ensure FAST lane fits current payload
            if not state.renderer.fastSpec or #preview > Protocol.MaxLaneBytes(
                state.renderer.fastSpec.cols, state.renderer.fastSpec.rows, 4, false
            ) then
                recomputeFastLaneGeometry()
                state.lastFastPayload = Protocol.EncodeFastFrame(state.renderer.layoutGen, 0, tlvs)
            end
            local fastCap = state.renderer.fastSpec and Protocol.MaxLaneBytes(
                state.renderer.fastSpec.cols, state.renderer.fastSpec.rows, 4, false
            ) or 0
            if #state.lastFastPayload > fastCap then
                state.stats.fastOversized = state.stats.fastOversized + 1
                if not state.fastWarnAt["frame_cap"] or (tNow - state.fastWarnAt["frame_cap"]) >= 30.0 then
                    state.fastWarnAt["frame_cap"] = tNow
                    printMsg(string.format(
                        "|cffff5555WARN:|r Combined FAST frame (%dB) exceeds lane capacity (%dB) and was skipped!",
                        #state.lastFastPayload, fastCap
                    ))
                end
            else
                state.fastSeq = (state.fastSeq + 1) % 65536
                local fastRaw = Protocol.EncodeFastFrame(state.renderer.layoutGen, state.fastSeq, tlvs)
                state.renderer:RenderFastLaneBytes(fastRaw)
                state.stats.fastFrames = state.stats.fastFrames + 1
                state.stats.bytesSent = state.stats.bytesSent + #fastRaw
            end
        end
    end

    -- 2. Event-driven Manifest + Idle-only cold-attach keepalive + Active-only Heartbeat
    --    Dirty Manifest goes at CRITICAL so newly registered ns_id/topic_id names always arrive
    --    at the Rust Daemon BEFORE the first Event (HIGH) or Stream (NORMAL) referencing them!
    --    Idle keepalive (every 2.5s when queue is empty, on the already-static DATA grid -> ZERO
    --    resizing/blinking) lets a newly-attached ReadOnly daemon sync Manifest + FAST names fast.
    local targetSpec = computeAllocatedDataSpec()
    if state.manifestDirty and targetSpec ~= nil then
        emitManifest(Protocol.PRIORITY.CRITICAL, false)
    elseif targetSpec ~= nil then
        state.elapsedManifestKeepalive = state.elapsedManifestKeepalive + elapsed
        if state.elapsedManifestKeepalive >= MANIFEST_KEEPALIVE_SEC and state.queue:Size() == 0 then
            emitManifest(Protocol.PRIORITY.LOW, true)
        end
    else
        state.elapsedManifestKeepalive = 0
    end

    if state.queue:Size() > 0 or state.queue.droppedPackets ~= state.lastReportedDrops then
        state.elapsedHeartbeat = state.elapsedHeartbeat + elapsed
        if state.elapsedHeartbeat >= HEARTBEAT_INTERVAL_SEC then
            state.elapsedHeartbeat = 0
            state.lastReportedDrops = state.queue.droppedPackets
            state.ctrlSeq = (state.ctrlSeq + 1) % 65536
            if targetSpec ~= nil then
                emitHeartbeat()
            end
        end
    else
        state.elapsedHeartbeat = 0
    end

    -- 3. DATA Lane: registration-summed static spec + DRR packing + hold-protected atomic render
    if state.hasActiveDataBlock then
        state.elapsedDataHold = state.elapsedDataHold + elapsed
    end

    local holdSec = (state.currentDataTier and state.currentDataTier.holdSec) or 0.05
    local holdExpired = (not state.hasActiveDataBlock) or (state.elapsedDataHold >= holdSec)

    if targetSpec == nil then
        if state.currentDataTier ~= nil then
            state.currentDataTier = nil
            state.hasActiveDataBlock = false
            state.lastDataPacked = nil
            state.dataTierDirty = false
            state.renderer:ConfigureDataLane(nil)
        end
    elseif holdExpired then
        local cap = Protocol.MaxDataBlockBytes(
            targetSpec.cols,
            targetSpec.rows,
            targetSpec.levels,
            targetSpec.localCal8
        )
        if state.queue:Size() > 0 then
            local packed = state.queue:PackBlock(cap)
            if packed then
                local needReconf = (not dataSpecsEqual(targetSpec, state.currentDataTier))
                    or (state.renderer.dataSpec and state.renderer.dataSpec.offsetX ~= state.renderer:ComputeDataOffsetX())
                if needReconf then
                    state.currentDataTier = targetSpec
                    state.renderer:ConfigureDataLane(targetSpec)
                    if state.glyphPanel and state.glyphPanel:GetStats().modules > 0
                        and (state.renderer:GetOpticalBottomY() + 4) ~= state.glyphPanel.auxOffsetY then
                        state.glyphPanel:Rebuild()
                    end
                end
                state.dataTierDirty = false
                state.elapsedDataHold = 0
                state.hasActiveDataBlock = true
                state.pktBlockSeq = (state.pktBlockSeq + 1) % 65536
                local dataRaw = Protocol.EncodeDataFrame(state.renderer.layoutGen, state.pktBlockSeq, packed)
                state.renderer:RenderDataLaneBytes(dataRaw)
                state.lastDataPacked = packed
                state.lastDataSeq = state.pktBlockSeq
                state.lastDataLayoutGen = state.renderer.layoutGen
                state.stats.dataBlocks = state.stats.dataBlocks + 1
                state.stats.bytesSent = state.stats.bytesSent + #dataRaw
            end
        elseif state.dataTierDirty and (not dataSpecsEqual(targetSpec, state.currentDataTier)
            or (state.renderer.dataSpec and state.renderer.dataSpec.offsetX ~= state.renderer:ComputeDataOffsetX())) then
            if state.lastDataPacked and #state.lastDataPacked <= cap then
                state.currentDataTier = targetSpec
                state.dataTierDirty = false
                state.renderer:ConfigureDataLane(targetSpec)
                local dataRaw = Protocol.EncodeDataFrame(state.renderer.layoutGen, state.lastDataSeq, state.lastDataPacked)
                state.renderer:RenderDataLaneBytes(dataRaw)
                state.lastDataLayoutGen = state.renderer.layoutGen
            else
                -- Shrunk below previous packed block size while idle: emit a fresh compact Manifest
                state.manifestDirty = true
            end
        end
    elseif state.hasActiveDataBlock and state.currentDataTier and state.lastDataPacked
        and state.lastDataLayoutGen ~= state.renderer.layoutGen then
        -- Another lane (FAST / AUX_ROI) bumped layoutGen mid-hold: re-stamp the held DATA block atomically
        local dataRaw = Protocol.EncodeDataFrame(state.renderer.layoutGen, state.lastDataSeq, state.lastDataPacked)
        state.renderer:RenderDataLaneBytes(dataRaw)
        state.lastDataLayoutGen = state.renderer.layoutGen
    end

    -- 4. Always keep Control Beacon fresh
    renderControlBeacon(true)
end

function WowBridge:_Init()
    if state.initialized then
        return
    end
    WowBridgeDB = WowBridgeDB or {}
    WowBridgeDB.epochId = ((WowBridgeDB.epochId or 0) % 65535) + 1
    WowBridgeDB.eventSeq = WowBridgeDB.eventSeq or {}
    state.db = WowBridgeDB
    state.epochId = WowBridgeDB.epochId
    state.profile = WowBridgeDB.profile or "auto"

    state.queue = Queue.New(8192)
    for nsId, app in pairs(state.appsById) do
        state.queue:SetNamespaceConfig(nsId, app.dataBytes, app.maxQueuePackets)
    end
    state.renderer = Renderer.New({
        beaconCellPx = 4,
        offsetX = WowBridgeDB.offsetX or 4,
        offsetY = WowBridgeDB.offsetY or 4,
    })
    if GlyphPanel then
        state.glyphPanel = GlyphPanel.New({
            aspectRatio = WowBridgeDB.glyphAspectRatio or 1.0,
            getAnchorFrame = function()
                return state.renderer and state.renderer:GetAnchorFrame() or nil
            end,
            getOriginOffset = function()
                local bottom = state.renderer and state.renderer:GetOpticalBottomY() or 20
                return 0, bottom + 4
            end,
            onLayoutChanged = function(enabled, ox, oy, w, h)
                WowBridge:SetAuxRoi(enabled, ox, oy, w, h)
                state.manifestVer = (state.manifestVer + 1) % 65535
                state.manifestDirty = true
            end,
        })
    end
    state.uplink = Uplink.New({
        onQuery = handleUplinkQuery,
        onCall = handleUplinkCall,
        onStreamCall = handleUplinkStreamCall,
        onSack = function(callId, indices)
            state.queue:RetransmitCached(callId, indices, nowSec())
        end,
        onSync = function()
            emitManifest(Protocol.PRIORITY.HIGH)
        end,
        onDiagnostic = handleDiagnosticCommand,
        sendResponse = sendResponsePacket,
    })

    SLASH_WOWBRIDGE1 = "/wb9"
    SlashCmdList = SlashCmdList or {}
    SlashCmdList["WOWBRIDGE"] = function(msg)
        state.uplink:HandleSlash(msg)
    end

    state.initialized = true
    recomputeFastLaneGeometry()
    renderControlBeacon(false)
end

-- Expose internal handle for offline tests
WowBridge._state = state

local driver = CreateFrame("Frame")
driver:RegisterEvent("ADDON_LOADED")
driver:RegisterEvent("UI_SCALE_CHANGED")
driver:RegisterEvent("DISPLAY_SIZE_CHANGED")
driver:RegisterEvent("PLAYER_REGEN_ENABLED")
driver:SetScript("OnEvent", function(_, event, arg1)
    if event == "ADDON_LOADED" and arg1 == (addonName or "WowBridge") then
        WowBridge:_Init()
        driver:SetScript("OnUpdate", function(_, elapsed)
            WowBridge:_Tick(elapsed)
        end)
        printMsg("v" .. WowBridge.VERSION .. " ready (Control Beacon 80x16px, /wb9).")
    elseif (event == "UI_SCALE_CHANGED" or event == "DISPLAY_SIZE_CHANGED") and state.renderer then
        state.renderer:FitPixels()
        state.elapsedAlign = 1.9 -- re-align subpixel offset on the next frame after WoW commits layout
        if state.glyphPanel then
            pcall(state.glyphPanel.RequestRebuild, state.glyphPanel)
        end
        renderControlBeacon(false)
    elseif event == "PLAYER_REGEN_ENABLED" and state.glyphPanel and state.glyphPanel.pendingRebuild then
        pcall(state.glyphPanel.Rebuild, state.glyphPanel)
    end
end)

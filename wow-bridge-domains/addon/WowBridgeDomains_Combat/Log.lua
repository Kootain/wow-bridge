-- WowBridgeDomains_Combat: Capability `combat.log`
-- Captures real-time WoW 12.x `COMBAT_LOG_MESSAGE` (|K-wrapped formatted combat log lines)
-- through `GlyphModule("dom_clog")` with zero uplink (ReadOnly compatible):
--   * Filters out `Enum.CombatLogMessageOrder.Oldest` (RefilterEntries backfill).
--   * Buffers bursts in an in-memory Lua FIFO ring (capacity 2048) and drains into 24 glyph
--     slots with a per-slot minimum dwell time (90ms ≈ 5-6 WGC frames at 60 FPS) so burst
--     AoE spikes never overwrite unread rows while steady-state lines appear in 1 frame.
--   * Tags each row with a monotonic integer `seq` so Rust `wd-core` deduplicates repeated
--     identical lines and computes exact `lost` gaps without silent drops.
--   * Keeps `C_CombatLog.SetFilteredEventsEnabled(true)` active via a 1s non-intrusive
--     check (no Blizzard frame hooks -> zero taint) even when the player switches back to
--     the General chat tab.
--   * Exports read-only active filter metadata via `State("log_filter")` (never calls
--     protected `C_CombatLog.ApplyFilterSettings`).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Log = {}
NS.Log = Log

local WINDOW_SLOTS = 28
local MAX_GLYPH_ROWS = WINDOW_SLOTS + 1 -- 28 active rows + 1 spare row so wb-glyph never flags cap-hit incomplete
local MSG_FIELD_CHARS = 80
local HOLD_SEC = 0.05                   -- minimum on-screen dwell time per slot (~3 frames @ 60 FPS -> ~560 lines/s)
local DRAIN_TICK_SEC = 0.015            -- active only while FIFO queue is non-empty
local KEEPALIVE_TICK_SEC = 1.0          -- keep filtered events enabled & sync filter metadata
local MAX_QUEUE = 2048

local function nowSec()
    if GetTime then
        local ok, t = pcall(GetTime)
        if ok and type(t) == "number" then
            return t
        end
    end
    return 0
end

local function isOldestOrder(order)
    local oldest = Enum and Enum.CombatLogMessageOrder and Enum.CombatLogMessageOrder.Oldest
    if oldest ~= nil then
        return order == oldest
    end
    return order == 1
end

local function sumNumericFlagMap(flagMap)
    if type(flagMap) ~= "table" then
        return 0
    end
    local mask = 0
    local bor = bit and bit.bor
    for k, v in pairs(flagMap) do
        if type(k) == "number" and v then
            if bor then
                mask = bor(mask, k)
            else
                mask = mask + k
            end
        end
    end
    return mask
end

local function readFilterMeta(Util, droppedCount, queueDepth, queuePeak, queueLagMs)
    local filteredEnabled = false
    if C_CombatLog and C_CombatLog.AreFilteredEventsEnabled then
        filteredEnabled = Util.SafeBool(C_CombatLog.AreFilteredEventsEnabled)
    end
    local restricted = false
    if C_CombatLog and C_CombatLog.IsCombatLogRestricted then
        restricted = Util.SafeBool(C_CombatLog.IsCombatLogRestricted)
    end

    local filterIdx = 0
    local filterName = ""
    local unitIcons = false
    local timestamp = false
    local fullText = false
    local isTemp = false
    local unitBraces = false
    local spellBraces = false
    local itemBraces = false
    local sourceMask = 0
    local destMask = 0
    local enabledEvents = 0

    local filtersRoot = _G.Blizzard_CombatLog_Filters
    if type(filtersRoot) == "table" and type(filtersRoot.currentFilter) == "number" then
        filterIdx = filtersRoot.currentFilter
    end

    local cur = _G.Blizzard_CombatLog_CurrentSettings
    if type(cur) ~= "table" and type(filtersRoot) == "table" and type(filtersRoot.filters) == "table" and filterIdx > 0 then
        cur = filtersRoot.filters[filterIdx]
    end

    if type(cur) == "table" then
        if type(cur.name) == "string" and not Util.IsSecret(cur.name) then
            filterName = string.sub(cur.name, 1, 40)
        end
        isTemp = not not cur.isTemp
        if type(cur.settings) == "table" then
            unitIcons = not not cur.settings.unitIcons
            timestamp = not not cur.settings.timestamp
            fullText = not not cur.settings.fullText
            local bracesOn = cur.settings.braces ~= false
            unitBraces = bracesOn and (not not cur.settings.unitBraces)
            spellBraces = bracesOn and (not not cur.settings.spellBraces)
            itemBraces = bracesOn and (not not cur.settings.itemBraces)
        end
        if type(cur.filters) == "table" then
            local bor = bit and bit.bor
            local countedEvents = false
            for _, f in pairs(cur.filters) do
                if type(f) == "table" then
                    local sm = sumNumericFlagMap(f.sourceFlags)
                    local dm = sumNumericFlagMap(f.destFlags)
                    if bor then
                        sourceMask = bor(sourceMask, sm)
                        destMask = bor(destMask, dm)
                    else
                        if sm > 0 then sourceMask = sm end
                        if dm > 0 then destMask = dm end
                    end
                    if not countedEvents and type(f.eventList) == "table" then
                        countedEvents = true
                        for _, evOn in pairs(f.eventList) do
                            if evOn == true then
                                enabledEvents = enabledEvents + 1
                            end
                        end
                    end
                end
            end
        end
    end

    local flags = 0
    if filteredEnabled then flags = flags + 1 end
    if restricted      then flags = flags + 2 end
    if unitIcons       then flags = flags + 4 end
    if timestamp       then flags = flags + 8 end
    if fullText        then flags = flags + 16 end
    if isTemp          then flags = flags + 32 end
    if unitBraces      then flags = flags + 64 end
    if spellBraces     then flags = flags + 128 end
    if itemBraces      then flags = flags + 256 end

    -- Positional array (10 elements; indices 1..7 backward-compatible) on FAST channel:
    -- [flags_mask, filter_index, filter_name, source_flags, dest_flags, enabled_events_count,
    --  dropped_in_addon, queue_depth, queue_peak, queue_lag_ms]
    return {
        flags,
        filterIdx,
        filterName,
        sourceMask,
        destMask,
        enabledEvents,
        droppedCount or 0,
        queueDepth or 0,
        queuePeak or 0,
        queueLagMs or 0,
    }
end

function Log.Mount(app)
    local Util = getUtil()
    local glyphMod = nil
    local drainTicker = nil
    local keepaliveTicker = nil

    local wasFilteredEnabled = false
    if C_CombatLog and C_CombatLog.AreFilteredEventsEnabled then
        wasFilteredEnabled = Util.SafeBool(C_CombatLog.AreFilteredEventsEnabled)
    end
    if C_CombatLog and C_CombatLog.SetFilteredEventsEnabled then
        pcall(C_CombatLog.SetFilteredEventsEnabled, true)
    end

    -- Circular on-screen glyph slots (1..WINDOW_SLOTS)
    local slots = {}
    for i = 1, WINDOW_SLOTS do
        slots[i] = { seq = 0, wowMs = 0, msg = nil, writtenAt = 0 }
    end
    local nextSlot = 1
    local activeRows = 0
    local nextSeq = 0

    -- In-memory Lua FIFO ring for burst absorption
    local queue = {}
    local qHead = 1
    local qTail = 0
    local qCount = 0
    local queuePeak = 0
    local lastQueueLagMs = 0
    local droppedCount = 0

    local cachedFilterMeta = readFilterMeta(Util, droppedCount, qCount, queuePeak, lastQueueLagMs)

    local function syncLiveQueueMetrics(now)
        if not cachedFilterMeta then
            return
        end
        local lagMs = lastQueueLagMs
        if qCount > 0 then
            local headItem = queue[qHead]
            if headItem and headItem.wowMs then
                local nowMs = math.floor((now or nowSec()) * 1000 + 0.5)
                lagMs = math.max(0, nowMs - headItem.wowMs)
            end
        end
        cachedFilterMeta[7] = droppedCount
        cachedFilterMeta[8] = qCount
        cachedFilterMeta[9] = queuePeak
        cachedFilterMeta[10] = lagMs
    end

    local function syncGlyphRow(mod, idx)
        if not mod then return end
        local s = slots[idx]
        if s and s.seq > 0 and s.msg ~= nil then
            mod:SetFieldText(idx, 1, tostring(s.seq))
            mod:SetFieldText(idx, 2, tostring(s.wowMs or 0))
            mod:SetFieldText(idx, 3, s.msg)
        else
            mod:SetFieldText(idx, 1, "")
            mod:SetFieldText(idx, 2, "")
            mod:SetFieldText(idx, 3, "")
        end
    end

    local function rebuildGlyph(mod)
        mod = mod or glyphMod
        if not mod then return end
        for i = 1, activeRows do
            syncGlyphRow(mod, i)
        end
        mod:SetRowCount(activeRows)
    end

    local function writeToNextSlot(seq, wowMs, msg, now)
        local idx = nextSlot
        local s = slots[idx]
        s.seq = seq
        s.wowMs = wowMs
        s.msg = msg
        s.writtenAt = now

        nextSlot = (idx % WINDOW_SLOTS) + 1
        if idx > activeRows then
            activeRows = idx
        end
        if glyphMod then
            syncGlyphRow(glyphMod, idx)
            glyphMod:SetRowCount(activeRows)
        end
    end

    local function canWriteNextSlot(now)
        local s = slots[nextSlot]
        return s.seq == 0 or (now - s.writtenAt) >= HOLD_SEC
    end

    local function stopDrainTicker()
        if drainTicker and drainTicker.Cancel then
            pcall(drainTicker.Cancel, drainTicker)
        end
        drainTicker = nil
    end

    local function drainQueue()
        local now = nowSec()
        local nowMs = math.floor(now * 1000 + 0.5)
        while qCount > 0 and canWriteNextSlot(now) do
            local item = queue[qHead]
            queue[qHead] = nil
            qHead = qHead + 1
            qCount = qCount - 1
            if qCount == 0 then
                qHead = 1
                qTail = 0
            end
            if item then
                lastQueueLagMs = math.max(0, nowMs - (item.wowMs or nowMs))
                writeToNextSlot(item.seq, item.wowMs, item.msg, now)
            end
        end
        if qCount == 0 then
            stopDrainTicker()
        end
        syncLiveQueueMetrics(now)
    end

    local function startDrainTicker()
        if drainTicker or not (C_Timer and C_Timer.NewTicker) then
            return
        end
        drainTicker = C_Timer.NewTicker(DRAIN_TICK_SEC, drainQueue)
    end

    local function enqueueMessage(msg)
        local now = nowSec()
        local wowMs = math.floor(now * 1000 + 0.5)
        nextSeq = nextSeq + 1
        local seq = nextSeq

        if qCount == 0 and canWriteNextSlot(now) then
            lastQueueLagMs = 0
            writeToNextSlot(seq, wowMs, msg, now)
            syncLiveQueueMetrics(now)
            return
        end

        if qCount >= MAX_QUEUE then
            -- Drop oldest queued message to bound memory; `seq` gap exposes exact loss to wd-core.
            queue[qHead] = nil
            qHead = qHead + 1
            qCount = qCount - 1
            droppedCount = droppedCount + 1
            cachedFilterMeta = readFilterMeta(Util, droppedCount, qCount, queuePeak, lastQueueLagMs)
        end

        qTail = qTail + 1
        queue[qTail] = { seq = seq, wowMs = wowMs, msg = msg }
        qCount = qCount + 1
        if qCount > queuePeak then
            queuePeak = qCount
        end
        syncLiveQueueMetrics(now)
        startDrainTicker()
    end

    glyphMod = app:GlyphModule("dom_clog", {
        kind = "rows",
        fields = { 6, 9, MSG_FIELD_CHARS },
        maxRows = MAX_GLYPH_ROWS,
        onRebuild = rebuildGlyph,
    })
    rebuildGlyph(glyphMod)

    app:State("log_filter", function()
        syncLiveQueueMetrics()
        return cachedFilterMeta
    end)

    local evFrame = CreateFrame("Frame")
    pcall(evFrame.RegisterEvent, evFrame, "COMBAT_LOG_MESSAGE")
    evFrame:SetScript("OnEvent", function(_, event, msg, _, _, _, order)
        if event ~= "COMBAT_LOG_MESSAGE" then
            return
        end
        if msg == nil or isOldestOrder(order) then
            return
        end
        enqueueMessage(msg)
    end)

    if C_Timer and C_Timer.NewTicker then
        keepaliveTicker = C_Timer.NewTicker(KEEPALIVE_TICK_SEC, function()
            if C_CombatLog and C_CombatLog.AreFilteredEventsEnabled and C_CombatLog.SetFilteredEventsEnabled then
                if not Util.SafeBool(C_CombatLog.AreFilteredEventsEnabled) then
                    pcall(C_CombatLog.SetFilteredEventsEnabled, true)
                end
            end
            cachedFilterMeta = readFilterMeta(Util, droppedCount, qCount, queuePeak, lastQueueLagMs)
            syncLiveQueueMetrics()
        end)
    end

    return function()
        stopDrainTicker()
        if keepaliveTicker and keepaliveTicker.Cancel then
            pcall(keepaliveTicker.Cancel, keepaliveTicker)
        end
        keepaliveTicker = nil
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        if glyphMod and glyphMod.Unregister then
            pcall(glyphMod.Unregister, glyphMod)
        end
        glyphMod = nil
        -- Restore filtered events flag if the native Combat Log tab is hidden and it was off before mount.
        local combatLogShown = _G.COMBATLOG and _G.COMBATLOG.IsShown and Util.SafeBool(_G.COMBATLOG.IsShown, _G.COMBATLOG)
        if not combatLogShown and not wasFilteredEnabled and C_CombatLog and C_CombatLog.SetFilteredEventsEnabled then
            pcall(C_CombatLog.SetFilteredEventsEnabled, false)
        end
    end
end

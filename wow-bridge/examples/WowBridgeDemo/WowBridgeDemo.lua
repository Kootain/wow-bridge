-- WowBridgeDemo: Standalone live-WoW test addon for all 4 WowBridge primitives.
-- Slash commands:
--   /wbdemo event          -> emit a test Event ("manual_ping")
--   /wbdemo burst [kb]     -> stream N KB of data (default 12 KB) to observe auto-scaling & throughput

local function safeNum(fn, ...)
    if not fn then return 0 end
    local ok, val = pcall(fn, ...)
    if not ok or val == nil then return 0 end
    if issecretvalue and issecretvalue(val) then return -1 end
    return tonumber(val) or 0
end

local function safeBool(fn, ...)
    if not fn then return false end
    local ok, val = pcall(fn, ...)
    if not ok then return false end
    if issecretvalue and issecretvalue(val) then return false end
    return not not val
end

local function safeStr(fn, ...)
    if not fn then return "" end
    local ok, val = pcall(fn, ...)
    if not ok or val == nil then return "" end
    if issecretvalue and issecretvalue(val) then return "" end
    return tostring(val)
end

local function countFreeBagSlots()
    local free, total = 0, 0
    local numSlotsFn = (C_Container and C_Container.GetContainerNumSlots) or GetContainerNumSlots
    local numFreeFn = (C_Container and C_Container.GetContainerNumFreeSlots) or GetContainerNumFreeSlots
    if not (numSlotsFn and numFreeFn) then
        return 0, 0
    end
    for bag = 0, 4 do
        local slots = safeNum(numSlotsFn, bag)
        local bagFree = safeNum(numFreeFn, bag)
        total = total + slots
        free = free + bagFree
    end
    return free, total
end

local activeApp = nil
local evFrame = nil

local function registerDemoApp()
    if not _G.WowBridge then
        return nil
    end
    if activeApp then
        return activeApp
    end
    local app = WowBridge.App("demo", {
        version = 1,
        dataTier = "M",
        fastBytes = 128,
    })
    activeApp = app

    -- 1. Primitive: State (~10ms dirty-driven FAST Lane)
    app:State("player", function()
        local speed = safeNum(GetUnitSpeed, "player")
        return {
            hp = safeNum(UnitHealth, "player"),
            hp_max = safeNum(UnitHealthMax, "player"),
            combat = safeBool(InCombatLockdown),
            mounted = safeBool(IsMounted),
            moving = speed > 0,
            speed = math.floor(speed * 10 + 0.5),
            zone = safeStr(GetZoneText),
        }
    end)

    -- 2. Primitive: Event (persistent seq + repeat=3 + exact lost)
    if not evFrame then
        evFrame = CreateFrame("Frame")
        evFrame:RegisterEvent("PLAYER_REGEN_DISABLED")
        evFrame:RegisterEvent("PLAYER_REGEN_ENABLED")
        evFrame:RegisterEvent("ZONE_CHANGED_NEW_AREA")
        evFrame:SetScript("OnEvent", function(_, event)
            if not activeApp then return end
            activeApp:Emit("game_event", {
                ev = event,
                zone = safeStr(GetZoneText),
                ts = safeNum(GetServerTime),
            })
        end)
    end

    -- 3. Primitive: Read-only Queries (`/wb9 q`)
    app:HandleQuery("ping", function(params)
        return {
            pong = true,
            echo = params,
            name = safeStr(UnitName, "player"),
            server_time = safeNum(GetServerTime),
        }
    end)

    app:HandleQuery("bag.free", function()
        local free, total = countFreeBagSlots()
        return { free = free, total = total }
    end)

    app:HandleQuery("large", function(params)
        local kb = (type(params) == "table" and tonumber(params.kb)) or 4
        if kb < 1 then kb = 1 elseif kb > 16 then kb = 16 end
        local chunk = "WOW_BRIDGE_LIVE_LARGE_QUERY_PAYLOAD_0123456789_"
        local reps = math.max(1, math.floor((kb * 1024) / #chunk))
        local data = string.rep(chunk, reps)
        return { kb = kb, bytes = #data, data = data }
    end)

    -- 4. Primitive: Side-effecting Call with two-stage hardware click (`/wb9 c`)
    app:HandleCall("confirm", function(params, ctx)
        return ctx:WithHardwareClick(
            function()
                return true
            end,
            function()
                return {
                    confirmed = true,
                    echo = params,
                    ts = safeNum(GetServerTime),
                }
            end,
            { ttlSec = 10 }
        )
    end)

    -- 5. Primitive: Server-streaming Call (`/wb9 c` with streaming flag)
    app:HandleStreamCall("scan", function(params, ctx)
        local batches = (type(params) == "table" and tonumber(params.batches)) or 4
        if batches < 1 then batches = 1 elseif batches > 10 then batches = 10 end
        for i = 1, batches - 1 do
            ctx:Yield({
                batch = i,
                total = batches,
                zone = safeStr(GetZoneText),
            })
        end
        ctx:Finish({
            batch = batches,
            total = batches,
            done = true,
        })
    end)

    -- 6. Automated live-WoW test triggers for Event, Stream (ordered + latest), and Multi-Plugin DRR
    app:HandleCall("emit_test", function(params)
        local count = (type(params) == "table" and tonumber(params.count)) or 3
        if count < 1 then count = 1 elseif count > 10 then count = 10 end
        local seqs = {}
        for i = 1, count do
            local _, seq = app:Emit("live_ping", {
                idx = i,
                total = count,
                zone = safeStr(GetZoneText),
            })
            seqs[#seqs + 1] = seq
        end
        return { emitted = count, seqs = seqs }
    end)

    app:HandleCall("stream_test", function(params)
        local kb = (type(params) == "table" and tonumber(params.kb)) or 2
        if kb < 1 then kb = 1 elseif kb > 8 then kb = 8 end
        local unit = "WB9_LIVE_STREAM_ORDERED_0123456789_"
        local blob = string.rep(unit, math.max(1, math.floor((kb * 1024) / #unit)))
        local okOrd, ordSeq = app:Stream("live_ordered", { kb = kb, bytes = #blob, blob = blob }, {
            mode = "ordered",
            priority = "normal",
        })
        -- Latest-mode coalescing: 1st enters queue, immediate 2nd must be coalesced (false)
        local okLat1, latSeq = app:Stream("live_latest", { rev = 1, tag = "first" }, {
            mode = "latest",
            priority = "normal",
        })
        local okLat2 = app:Stream("live_latest", { rev = 2, tag = "coalesced" }, {
            mode = "latest",
            priority = "normal",
        })
        return {
            ordered_ok = okOrd,
            ordered_seq = ordSeq,
            ordered_bytes = #blob,
            latest_first_ok = okLat1,
            latest_second_coalesced = (okLat2 == false),
            latest_seq = latSeq,
        }
    end)

    local tempApps = {}
    app:HandleCall("concurrent_start", function(params)
        local heavyCount = (type(params) == "table" and tonumber(params.heavy)) or 18
        local lightCount = (type(params) == "table" and tonumber(params.light)) or 5
        local heavy = WowBridge.App("demo.heavy", { version = 1, dataBytes = 560, fastBytes = 32 })
        local light = WowBridge.App("demo.light", { version = 1, dataBytes = 280, fastBytes = 32 })
        tempApps.heavy = heavy
        tempApps.light = light

        local heavyBlob = string.rep("H", 200)
        for i = 1, heavyCount do
            heavy:Stream("bulk", { i = i, data = heavyBlob }, {
                mode = "ordered",
                priority = "normal",
                compress = false,
            })
        end
        local lightBlob = string.rep("L", 140)
        for i = 1, lightCount do
            light:Stream("urgent", { i = i, data = lightBlob }, {
                mode = "ordered",
                priority = "normal",
                compress = false,
            })
        end
        local stats = WowBridge:GetStats()
        return {
            heavy_queued = heavyCount,
            light_queued = lightCount,
            data_tier = stats.dataTier,
        }
    end)

    app:HandleCall("concurrent_stop", function()
        local stopped = {}
        if tempApps.heavy then
            tempApps.heavy:Unregister()
            tempApps.heavy = nil
            stopped[#stopped + 1] = "demo.heavy"
        end
        if tempApps.light then
            tempApps.light:Unregister()
            tempApps.light = nil
            stopped[#stopped + 1] = "demo.light"
        end
        local stats = WowBridge:GetStats()
        return { stopped = stopped, data_tier = stats.dataTier }
    end)

    -- 7. Optional Glyph Canvas demo (rows Secret UnitHealth + native AuraContainer player buffs)
    local demoGlyphMod = nil
    local demoAuraMod = nil
    local function bindDemoGlyphSecret(mod)
        mod:SetRowCount(2)
        mod:SetFieldText(1, 1, "hp")
        -- Pass UnitHealth("player") directly (works even when it is a Blizzard Secret Value!)
        local okHp, hpVal = pcall(UnitHealth, "player")
        mod:SetFieldText(1, 2, okHp and hpVal or "0")
        mod:SetFieldText(2, 1, "zone")
        mod:SetFieldText(2, 2, safeStr(GetZoneText))
    end
    app:HandleCall("glyph_start", function()
        if not demoGlyphMod then
            demoGlyphMod = app:GlyphModule("demo_v", {
                fields = { 4, 8 },
                maxRows = 3,
                kind = "rows",
                onRebuild = bindDemoGlyphSecret,
            })
        end
        if not demoAuraMod then
            demoAuraMod = app:GlyphModule("demo_auras", {
                kind = "aura",
                unit = "player",
                fields = { 10, 2, 5 },
                groups = {
                    { modId = "demo_b", filter = "HELPFUL", maxRows = 6 },
                },
            })
        end
        bindDemoGlyphSecret(demoGlyphMod)
        return { started = true, mod_ids = { "demo_v", "demo_b" } }
    end)

    app:HandleCall("glyph_stop", function()
        if demoAuraMod then
            demoAuraMod:Unregister()
            demoAuraMod = nil
        end
        if demoGlyphMod then
            demoGlyphMod:Unregister()
            demoGlyphMod = nil
        end
        return { stopped = true }
    end)

    return app
end

local function initDemo()
    registerDemoApp()

    -- Interactive helper commands inside WoW chat
    SLASH_WBDEMO1 = "/wbdemo"
    SlashCmdList["WBDEMO"] = function(msg)
        local cmd, arg = (msg or ""):match("^(%S*)%s*(.-)$")
        cmd = string.lower(cmd or "")
        if cmd == "stop" then
            if activeApp then
                activeApp:Unregister()
                activeApp = nil
                if DEFAULT_CHAT_FRAME then
                    DEFAULT_CHAT_FRAME:AddMessage("|cff38bdf8[WowBridgeDemo]|r Unregistered 'demo' app (optical panel re-initialized).")
                end
            end
        elseif cmd == "start" then
            registerDemoApp()
            if DEFAULT_CHAT_FRAME then
                DEFAULT_CHAT_FRAME:AddMessage("|cff38bdf8[WowBridgeDemo]|r Registered 'demo' app (dataTier=M, fastBytes=128).")
            end
        elseif cmd == "event" then
            if not activeApp then return end
            local _, seq = activeApp:Emit("manual_ping", {
                msg = arg ~= "" and arg or "hello",
                ts = safeNum(GetServerTime),
            })
            if DEFAULT_CHAT_FRAME then
                DEFAULT_CHAT_FRAME:AddMessage("|cff38bdf8[WowBridgeDemo]|r Emitted manual_ping event seq=" .. tostring(seq))
            end
        elseif cmd == "burst" then
            if not activeApp then return end
            local kb = math.max(1, math.min(64, math.floor(tonumber(arg) or 12)))
            local unit = "WB9_STREAM_BENCH_0123456789_ABCDEF_"
            local payload = string.rep(unit, math.max(1, math.floor((kb * 1024) / #unit)))
            local _, seq = activeApp:Stream("burst", { kb = kb, bytes = #payload, blob = payload }, {
                mode = "ordered",
                priority = "normal",
            })
            if DEFAULT_CHAT_FRAME then
                DEFAULT_CHAT_FRAME:AddMessage(string.format(
                    "|cff38bdf8[WowBridgeDemo]|r Queued %d KB stream (seq=%s). Watch `wow-bridge stats --watch`!",
                    kb, tostring(seq)
                ))
            end
        else
            if DEFAULT_CHAT_FRAME then
                DEFAULT_CHAT_FRAME:AddMessage("|cff38bdf8[WowBridgeDemo]|r Commands: /wbdemo start | stop | event [text] | burst [kb]")
            end
        end
    end
end

local boot = CreateFrame("Frame")
boot:RegisterEvent("PLAYER_LOGIN")
boot:SetScript("OnEvent", function()
    initDemo()
end)

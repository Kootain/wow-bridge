-- WowBridgeDomains_Core: Always-on `domain.core` namespace (`core.registry` capability).
-- Wire optimization (Plan A + B):
--   * `State("hub")` uses a compact positional array + bitmask (~18B on FAST lane).
--   * Low-frequency `loaded_domains` / `active_caps` / `apps` travel on DATA lane via
--     `Stream("registry", ..., mode="latest")` on change + 2s keepalive (0B on FAST lane).
local _, NS = ...
local Util = NS.Util
local Registry = NS.DomainRegistry
local AppManager = NS.AppManager
local WowDomains = _G.WowDomains

local APP_STATE_ENUM = {
    STOPPED       = 0,
    RUNNING       = 1,
    PENDING_START = 2,
    PENDING_STOP  = 3,
    MISSING_DEPS  = 4,
    ERROR         = 5,
}

local CoreDomain = {
    app = nil,
    ui = {
        ah = false,
        mail = false,
        bank = false,
        warband_bank = false,
        guild_bank = false,
        merchant = false,
        profession = false,
        trade = false,
    },
    hubCache = nil,
    registryCache = nil,
    keepaliveTicker = nil,
}
NS.CoreDomain = CoreDomain

local function buildGroupedActiveCaps()
    local grouped = {}
    local active = Registry:GetActiveCaps()
    for i = 1, #active do
        local dom, cap = Util.SplitCap(active[i])
        if dom and cap then
            grouped[dom] = grouped[dom] or {}
            local list = grouped[dom]
            list[#list + 1] = cap
        end
    end
    return grouped
end

local function buildCompactAppsMap()
    local out = {}
    local summary = AppManager:GetAppsSummaryMap()
    for id, info in pairs(summary) do
        out[id] = APP_STATE_ENUM[info.state] or info.state
    end
    return out
end

local function buildHubFlags()
    local f = 0
    if Util.SafeBool(InCombatLockdown) then f = f + 1 end
    if CoreDomain.ui.ah                then f = f + 2 end
    if CoreDomain.ui.mail              then f = f + 4 end
    if CoreDomain.ui.bank              then f = f + 8 end
    if CoreDomain.ui.warband_bank      then f = f + 16 end
    if CoreDomain.ui.guild_bank        then f = f + 32 end
    if CoreDomain.ui.merchant          then f = f + 64 end
    if CoreDomain.ui.profession        then f = f + 128 end
    if CoreDomain.ui.trade             then f = f + 256 end
    return f
end

local function pushRegistryStream()
    if CoreDomain.app and CoreDomain.registryCache then
        CoreDomain.app:Stream("registry", CoreDomain.registryCache, {
            mode = "latest",
            priority = "high",
        })
    end
end

local function refreshHubCache(shouldPushStream)
    local realmName = Util.SafeStr(GetRealmName)
    if realmName == "" and GetNormalizedRealmName then
        realmName = Util.SafeStr(GetNormalizedRealmName)
    end
    -- Positional array: [schema_ver, character, realm, flags_mask] (~18B)
    CoreDomain.hubCache = {
        WowDomains.SCHEMA_VERSION,
        Util.SafeStr(UnitName, "player"),
        realmName,
        buildHubFlags(),
    }
    CoreDomain.registryCache = {
        d = Registry:GetLoadedDomains(),
        c = buildGroupedActiveCaps(),
        a = buildCompactAppsMap(),
    }
    if shouldPushStream then
        pushRegistryStream()
    end
end

local function startCoreDomain()
    if CoreDomain.app or not _G.WowBridge then
        return
    end

    local app = WowBridge.App("domain.core", {
        version = WowDomains.SCHEMA_VERSION,
        dataTier = "S",
    })
    CoreDomain.app = app

    refreshHubCache(true)

    -- Read: single ultra-compact FAST State slot (~18B)
    app:State("hub", function()
        return CoreDomain.hubCache
    end)

    -- Periodic 2s keepalive on DATA lane so late-joining Python clients get registry without uplink
    if not CoreDomain.keepaliveTicker and C_Timer and C_Timer.NewTicker then
        CoreDomain.keepaliveTicker = C_Timer.NewTicker(2.0, pushRegistryStream)
    end

    -- Read: Query("apps.list")
    app:HandleQuery("apps.list", function()
        return {
            apps = AppManager:GetAppsList(),
        }
    end)

    -- Read: Query("domains.catalog")
    app:HandleQuery("domains.catalog", function()
        return {
            schema_ver = WowDomains.SCHEMA_VERSION,
            version = WowDomains.VERSION,
            domains = Registry:GetCatalog(),
        }
    end)

    -- Write: Call("app.start")
    app:HandleCall("app.start", function(params)
        local appId = type(params) == "table" and params.app_id or nil
        if type(appId) ~= "string" or #appId == 0 then
            return { error = "missing app_id" }, "BAD_PARAMS"
        end
        local ok, status = AppManager:StartApp(appId, "external_rpc")
        refreshHubCache(true)
        if not ok then
            local entry = AppManager.apps[appId]
            return {
                app_id = appId,
                state = entry and entry.state or "UNKNOWN",
                reason = status,
                missing_deps = entry and entry.missingDeps or {},
            }, "REJECTED"
        end
        return {
            app_id = appId,
            state = status,
            active_caps = Registry:GetActiveCaps(),
        }
    end)

    -- Write: Call("app.stop")
    app:HandleCall("app.stop", function(params)
        local appId = type(params) == "table" and params.app_id or nil
        if type(appId) ~= "string" or #appId == 0 then
            return { error = "missing app_id" }, "BAD_PARAMS"
        end
        local ok, status = AppManager:StopApp(appId, "external_rpc")
        refreshHubCache(true)
        if not ok then
            return { app_id = appId, reason = status }, "BAD_PARAMS"
        end
        return {
            app_id = appId,
            state = status,
            active_caps = Registry:GetActiveCaps(),
        }
    end)

    -- Write: Call("app.stop_all")
    app:HandleCall("app.stop_all", function()
        local stopped = AppManager:StopAll("external_rpc")
        refreshHubCache(true)
        return {
            stopped = stopped,
            active_caps = Registry:GetActiveCaps(),
        }
    end)
end

-- Subscribe to Registry & AppManager changes
Registry:OnChange(function()
    refreshHubCache(true)
end)

AppManager:OnAppChanged(function(appId, fromState, toState, reason, errMsg)
    refreshHubCache(true)
    if CoreDomain.app then
        CoreDomain.app:Emit("app.changed", {
            app_id = appId,
            from = fromState,
            to = toState,
            reason = reason or "",
            error = errMsg or "",
        })
    end
end)

-- Event driver for PLAYER_LOGIN, combat end, and global UI panels
local frame = CreateFrame("Frame")
local EVENTS = {
    "PLAYER_LOGIN",
    "PLAYER_ENTERING_WORLD",
    "PLAYER_REGEN_DISABLED",
    "PLAYER_REGEN_ENABLED",
    "AUCTION_HOUSE_SHOW",
    "AUCTION_HOUSE_CLOSED",
    "MAIL_SHOW",
    "MAIL_CLOSED",
    "BANKFRAME_OPENED",
    "BANKFRAME_CLOSED",
    "GUILDBANKFRAME_OPENED",
    "GUILDBANKFRAME_CLOSED",
    "MERCHANT_SHOW",
    "MERCHANT_CLOSED",
    "TRADE_SKILL_SHOW",
    "TRADE_SKILL_CLOSE",
    "TRADE_SHOW",
    "TRADE_CLOSED",
}
for i = 1, #EVENTS do
    pcall(frame.RegisterEvent, frame, EVENTS[i])
end

frame:SetScript("OnEvent", function(_, event)
    if event == "PLAYER_LOGIN" then
        startCoreDomain()
        AppManager:BootstrapOnLogin()
        refreshHubCache(true)
    elseif event == "PLAYER_ENTERING_WORLD" then
        refreshHubCache(true)
    elseif event == "PLAYER_REGEN_DISABLED" then
        refreshHubCache(false)
    elseif event == "PLAYER_REGEN_ENABLED" then
        AppManager:OnCombatEnded()
        refreshHubCache(true)
    elseif event == "AUCTION_HOUSE_SHOW" then
        CoreDomain.ui.ah = true
        refreshHubCache(false)
    elseif event == "AUCTION_HOUSE_CLOSED" then
        CoreDomain.ui.ah = false
        refreshHubCache(false)
    elseif event == "MAIL_SHOW" then
        CoreDomain.ui.mail = true
        refreshHubCache(false)
    elseif event == "MAIL_CLOSED" then
        CoreDomain.ui.mail = false
        refreshHubCache(false)
    elseif event == "BANKFRAME_OPENED" then
        CoreDomain.ui.bank = true
        local hasWarband = (C_Bank and C_Bank.CanUseBank and Enum and Enum.BankType and Enum.BankType.Account)
            and Util.SafeBool(C_Bank.CanUseBank, Enum.BankType.Account)
            or false
        CoreDomain.ui.warband_bank = hasWarband
        refreshHubCache(false)
    elseif event == "BANKFRAME_CLOSED" then
        CoreDomain.ui.bank = false
        CoreDomain.ui.warband_bank = false
        refreshHubCache(false)
    elseif event == "GUILDBANKFRAME_OPENED" then
        CoreDomain.ui.guild_bank = true
        refreshHubCache(false)
    elseif event == "GUILDBANKFRAME_CLOSED" then
        CoreDomain.ui.guild_bank = false
        refreshHubCache(false)
    elseif event == "MERCHANT_SHOW" then
        CoreDomain.ui.merchant = true
        refreshHubCache(false)
    elseif event == "MERCHANT_CLOSED" then
        CoreDomain.ui.merchant = false
        refreshHubCache(false)
    elseif event == "TRADE_SKILL_SHOW" then
        CoreDomain.ui.profession = true
        refreshHubCache(false)
    elseif event == "TRADE_SKILL_CLOSE" then
        CoreDomain.ui.profession = false
        refreshHubCache(false)
    elseif event == "TRADE_SHOW" then
        CoreDomain.ui.trade = true
        refreshHubCache(false)
    elseif event == "TRADE_CLOSED" then
        CoreDomain.ui.trade = false
        refreshHubCache(false)
    end
end)

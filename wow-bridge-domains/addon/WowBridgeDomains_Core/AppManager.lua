-- WowDomains_Core: Unified App registry & hot start/stop lifecycle manager (no /reload).
local _, NS = ...
local Util = NS.Util
local Registry = NS.DomainRegistry
local WowDomains = _G.WowDomains

local AppManager = {
    apps = {},          -- appId -> entry
    appOrder = {},      -- deterministic registration order
    loggedIn = false,
    changeListeners = {},
}
NS.AppManager = AppManager

local function ensureDB()
    _G.WowDomainsDB = _G.WowDomainsDB or {}
    _G.WowDomainsDB.enabledApps = _G.WowDomainsDB.enabledApps or {}
    return _G.WowDomainsDB
end

function AppManager:OnAppChanged(fn)
    self.changeListeners[#self.changeListeners + 1] = fn
end

local function emitAppChanged(appId, fromState, toState, reason, errMsg)
    for i = 1, #AppManager.changeListeners do
        pcall(AppManager.changeListeners[i], appId, fromState, toState, reason, errMsg)
    end
end

local function computeMissingDeps(deps)
    local missing = {}
    for i = 1, #(deps or {}) do
        local capId = deps[i]
        if not Registry:HasCap(capId) then
            missing[#missing + 1] = capId
        end
    end
    return missing
end

local function makeAppCtx(app)
    return {
        appId = app.id,
        deps = app.deps,
        isActive = function()
            return app.state == "RUNNING" or app.state == "PENDING_START"
        end,
    }
end

local function mountApp(app)
    if app.mounted then return end
    app.mounted = true
    if type(app.onMount) == "function" then
        local ok, err = pcall(app.onMount, makeAppCtx(app))
        if not ok then
            app.lastError = tostring(err)
            Util.Print(string.format("App '%s' onMount error: %s", app.id, tostring(err)))
        end
    end
end

function AppManager:RegisterApp(spec)
    assert(type(spec) == "table", "RegisterApp: spec table required")
    assert(type(spec.id) == "string" and #spec.id > 0, "RegisterApp: spec.id required")

    local deps = {}
    for i = 1, #(spec.deps or {}) do
        deps[#deps + 1] = tostring(spec.deps[i])
    end

    local isNew = (self.apps[spec.id] == nil)
    local entry = {
        id = spec.id,
        name = tostring(spec.name or spec.id),
        version = tostring(spec.version or "0.1.0"),
        description = tostring(spec.description or ""),
        defaultEnabled = spec.defaultEnabled == true,
        deps = deps,
        onMount = spec.onMount,
        onStart = spec.onStart,
        onStop = spec.onStop,
        getStatus = spec.getStatus,
        state = "STOPPED", -- STOPPED | RUNNING | PENDING_START | PENDING_STOP | MISSING_DEPS | ERROR
        missingDeps = {},
        lastError = nil,
        mounted = false,
        acquiredCaps = {},
    }

    self.apps[spec.id] = entry
    if isNew then
        self.appOrder[#self.appOrder + 1] = spec.id
    end

    if self.loggedIn then
        mountApp(entry)
        local db = ensureDB()
        local saved = db.enabledApps[entry.id]
        if saved == true or (saved == nil and entry.defaultEnabled) then
            self:StartApp(entry.id, "auto_register")
        else
            entry.missingDeps = computeMissingDeps(entry.deps)
            if #entry.missingDeps > 0 then
                entry.state = "MISSING_DEPS"
            end
        end
    end

    return entry
end

function AppManager:StartApp(appId, reason)
    local app = self.apps[appId]
    if not app then
        return false, "UNKNOWN_APP"
    end
    if app.state == "RUNNING" or app.state == "PENDING_START" then
        return true, app.state
    end

    local prevState = app.state
    local missing = computeMissingDeps(app.deps)
    app.missingDeps = missing
    if #missing > 0 then
        app.state = "MISSING_DEPS"
        app.lastError = "Missing domain capabilities: " .. table.concat(missing, ", ")
        emitAppChanged(app.id, prevState, app.state, reason or "start", app.lastError)
        return false, "MISSING_DEPS"
    end

    -- Acquire all declared capabilities (batched per domain to avoid redundant optical rebuilds)
    local okAcq, acqStatus, acquired, failedCap = Registry:AcquireCaps(app.deps)
    if not okAcq then
        app.state = "MISSING_DEPS"
        app.lastError = "Failed to acquire " .. tostring(failedCap)
        emitAppChanged(app.id, prevState, app.state, reason or "start", app.lastError)
        return false, acqStatus
    end
    local pendingCombat = (acqStatus == "PENDING_COMBAT")
    app.acquiredCaps = acquired

    -- Invoke optional onStart lifecycle hook
    if type(app.onStart) == "function" then
        local ok, err = pcall(app.onStart, makeAppCtx(app))
        if not ok then
            Registry:ReleaseCaps(app.acquiredCaps)
            app.acquiredCaps = {}
            app.state = "ERROR"
            app.lastError = tostring(err)
            emitAppChanged(app.id, prevState, app.state, reason or "start", app.lastError)
            return false, app.lastError
        end
    end

    app.lastError = nil
    app.state = pendingCombat and "PENDING_START" or "RUNNING"

    local db = ensureDB()
    db.enabledApps[app.id] = true
    emitAppChanged(app.id, prevState, app.state, reason or "start", nil)
    return true, app.state
end

function AppManager:StopApp(appId, reason)
    local app = self.apps[appId]
    if not app then
        return false, "UNKNOWN_APP"
    end

    local prevState = app.state
    if prevState == "STOPPED" and #app.acquiredCaps == 0 then
        return true, "STOPPED"
    end

    if type(app.onStop) == "function" then
        local ok, err = pcall(app.onStop, makeAppCtx(app))
        if not ok then
            app.lastError = tostring(err)
            Util.Print(string.format("App '%s' onStop error: %s", app.id, tostring(err)))
        end
    end

    local _, relStatus = Registry:ReleaseCaps(app.acquiredCaps)
    local pendingCombat = (relStatus == "PENDING_COMBAT")
    app.acquiredCaps = {}

    local missing = computeMissingDeps(app.deps)
    app.missingDeps = missing
    if pendingCombat then
        app.state = "PENDING_STOP"
    elseif #missing > 0 then
        app.state = "MISSING_DEPS"
    else
        app.state = "STOPPED"
    end

    local db = ensureDB()
    db.enabledApps[app.id] = false
    emitAppChanged(app.id, prevState, app.state, reason or "stop", nil)
    return true, app.state
end

function AppManager:StopAll(reason)
    local stopped = {}
    for i = 1, #self.appOrder do
        local id = self.appOrder[i]
        local app = self.apps[id]
        if app and (app.state == "RUNNING" or app.state == "PENDING_START" or #app.acquiredCaps > 0) then
            self:StopApp(id, reason or "stop_all")
            stopped[#stopped + 1] = id
        end
    end
    return stopped
end

function AppManager:ToggleApp(appId, reason)
    local app = self.apps[appId]
    if not app then return false, "UNKNOWN_APP" end
    if app.state == "RUNNING" or app.state == "PENDING_START" then
        return self:StopApp(appId, reason or "toggle")
    else
        return self:StartApp(appId, reason or "toggle")
    end
end

function AppManager:OnCombatEnded()
    Registry:FlushPendingCombatRebuilds()
    for i = 1, #self.appOrder do
        local app = self.apps[self.appOrder[i]]
        if app then
            if app.state == "PENDING_START" then
                app.state = "RUNNING"
                emitAppChanged(app.id, "PENDING_START", "RUNNING", "combat_end", nil)
            elseif app.state == "PENDING_STOP" then
                app.state = (#app.missingDeps > 0) and "MISSING_DEPS" or "STOPPED"
                emitAppChanged(app.id, "PENDING_STOP", app.state, "combat_end", nil)
            end
        end
    end
end

function AppManager:GetAppsSummaryMap()
    local out = {}
    for i = 1, #self.appOrder do
        local id = self.appOrder[i]
        local app = self.apps[id]
        out[id] = {
            state = app.state,
            deps_ok = (#app.missingDeps == 0),
        }
    end
    return out
end

function AppManager:GetAppsList()
    local list = {}
    for i = 1, #self.appOrder do
        local app = self.apps[self.appOrder[i]]
        local customStatus = ""
        if type(app.getStatus) == "function" then
            local ok, s = pcall(app.getStatus)
            if ok and s ~= nil and not Util.IsSecret(s) then
                customStatus = tostring(s)
            end
        end
        list[#list + 1] = {
            id = app.id,
            name = app.name,
            version = app.version,
            description = app.description,
            state = app.state,
            deps = app.deps,
            missing_deps = app.missingDeps,
            custom_status = customStatus,
            last_error = app.lastError or "",
        }
    end
    return list
end

function AppManager:BootstrapOnLogin()
    if self.loggedIn then return end
    self.loggedIn = true
    local db = ensureDB()

    for i = 1, #self.appOrder do
        local app = self.apps[self.appOrder[i]]
        mountApp(app)
        app.missingDeps = computeMissingDeps(app.deps)
        local saved = db.enabledApps[app.id]
        if saved == true or (saved == nil and app.defaultEnabled) then
            self:StartApp(app.id, "login_restore")
        elseif #app.missingDeps > 0 then
            app.state = "MISSING_DEPS"
        end
    end
end

--- Helper for `/wd cap on|off <capId>`: manages a single lightweight manual-override app entry.
function AppManager:SetManualCap(capId, enabled)
    if not Registry:HasCap(capId) then
        return false, "Unknown or unloaded capability: " .. tostring(capId)
    end
    local manualId = "wd.manual"
    local existing = self.apps[manualId]
    local depsSet = {}
    if existing then
        for i = 1, #existing.deps do
            depsSet[existing.deps[i]] = true
        end
    end
    if enabled then
        depsSet[capId] = true
    else
        depsSet[capId] = nil
    end

    local nextDeps = Util.SortedKeys(depsSet)
    if existing and (existing.state == "RUNNING" or existing.state == "PENDING_START") then
        self:StopApp(manualId, "manual_update")
    end

    if #nextDeps == 0 then
        if existing then
            existing.deps = {}
        end
        return true, "STOPPED"
    end

    self:RegisterApp({
        id = manualId,
        name = "Manual Overrides (/wd cap)",
        version = WowDomains.VERSION,
        description = "Ad-hoc capabilities enabled via /wd cap",
        defaultEnabled = false,
        deps = nextDeps,
    })
    return self:StartApp(manualId, "manual_update")
end

-- Public App API
function WowDomains.RegisterApp(spec)
    return AppManager:RegisterApp(spec)
end

function WowDomains.StartApp(appId)
    return AppManager:StartApp(appId, "lua_api")
end

function WowDomains.StopApp(appId)
    return AppManager:StopApp(appId, "lua_api")
end

function WowDomains.StopAllApps()
    return AppManager:StopAll("lua_api")
end

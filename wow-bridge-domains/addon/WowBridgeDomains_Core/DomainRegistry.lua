-- WowDomains_Core: Domain & Capability registry with RefCount and atomic WowBridge.App lifecycle.
local _, NS = ...
local Util = NS.Util
local WowDomains = _G.WowDomains

local Registry = {
    domains = {},          -- domainName -> descriptor
    domainOrder = {},      -- sorted list of loaded domain names
    listeners = {},        -- callbacks notified on state change
    combatFrame = nil,
}
NS.DomainRegistry = Registry

local function notifyChange()
    for i = 1, #Registry.listeners do
        pcall(Registry.listeners[i])
    end
end

function Registry:OnChange(fn)
    self.listeners[#self.listeners + 1] = fn
end

--- Called by each WowDomains_<Domain> addon during load to register its capabilities.
--- `spec`:
---   * `version` (number, default 1)
---   * `addonName` (string, e.g. "WowDomains_Combat")
---   * `capabilities` (table: capName -> { tier = "none"|"S"|"M"|"L"|"XL", combatProtected = bool, mount = fn(app, ctx), unmount = fn(ctx) })
function Registry:RegisterDomain(name, spec)
    assert(type(name) == "string" and #name > 0, "RegisterDomain: name required")
    assert(type(spec) == "table", "RegisterDomain: spec table required")

    local existing = self.domains[name]
    if existing then
        -- Merge capabilities if re-registered
        for capName, capSpec in pairs(spec.capabilities or {}) do
            existing.capabilities[capName] = capSpec
            existing.refCounts[capName] = existing.refCounts[capName] or 0
        end
        notifyChange()
        return existing
    end

    local desc = {
        name = name,
        namespace = "domain." .. name,
        version = tonumber(spec.version) or 1,
        addonName = spec.addonName or ("WowBridgeDomains_" .. name:sub(1, 1):upper() .. name:sub(2)),
        capabilities = {},
        refCounts = {},
        mountedCaps = {},      -- capName -> cleanupFn or true
        appHandle = nil,
        tierBoost = nil,
        pendingRebuild = false,
        ctx = { domain = name, namespace = "domain." .. name },
    }
    for capName, capSpec in pairs(spec.capabilities or {}) do
        desc.capabilities[capName] = capSpec
        desc.refCounts[capName] = 0
    end

    self.domains[name] = desc
    self.domainOrder = Util.SortedKeys(self.domains)
    notifyChange()
    return desc
end

function Registry:HasDomain(name)
    return self.domains[name] ~= nil
end

function Registry:HasCap(capId)
    local domName, capName = Util.SplitCap(capId)
    if not domName or not capName then
        return false
    end
    local dom = self.domains[domName]
    return dom ~= nil and dom.capabilities[capName] ~= nil
end

function Registry:GetCapRefCount(capId)
    local domName, capName = Util.SplitCap(capId)
    local dom = domName and self.domains[domName]
    if not dom then return 0 end
    return dom.refCounts[capName] or 0
end

function Registry:ComputeDomainTier(dom)
    local tier = "none"
    for capName, count in pairs(dom.refCounts) do
        if count > 0 then
            local spec = dom.capabilities[capName]
            if spec and spec.tier then
                tier = Util.MaxTier(tier, spec.tier)
            end
        end
    end
    if dom.tierBoost then
        tier = Util.MaxTier(tier, dom.tierBoost)
    end
    return tier
end

local function domainTouchesCombatProtected(dom)
    for capName in pairs(dom.mountedCaps) do
        local spec = dom.capabilities[capName]
        if spec and spec.combatProtected then
            return true
        end
    end
    for capName, count in pairs(dom.refCounts) do
        if count > 0 then
            local spec = dom.capabilities[capName]
            if spec and spec.combatProtected then
                return true
            end
        end
    end
    return false
end

function Registry:RebuildDomain(dom)
    if not dom then return "OK" end
    if InCombatLockdown and InCombatLockdown() and domainTouchesCombatProtected(dom) then
        dom.pendingRebuild = true
        notifyChange()
        return "PENDING_COMBAT"
    end

    dom.pendingRebuild = false

    -- 1. Unmount currently mounted capabilities cleanly
    for capName, cleanup in pairs(dom.mountedCaps) do
        local spec = dom.capabilities[capName]
        if type(cleanup) == "function" then
            pcall(cleanup, dom.ctx)
        end
        if spec and type(spec.unmount) == "function" then
            pcall(spec.unmount, dom.ctx)
        end
    end
    dom.mountedCaps = {}

    -- 2. Unregister existing WowBridge.App to release fastSlots / GlyphModules / dataTier cleanly
    if dom.appHandle then
        pcall(dom.appHandle.Unregister, dom.appHandle)
        dom.appHandle = nil
    end

    -- 3. Collect active capabilities
    local activeNames = {}
    for capName, count in pairs(dom.refCounts) do
        if count > 0 and dom.capabilities[capName] then
            activeNames[#activeNames + 1] = capName
        end
    end
    table.sort(activeNames)

    if #activeNames == 0 then
        notifyChange()
        return "OK"
    end

    -- 4. Register WowBridge.App with exact required dataTier and mount active capabilities
    if not _G.WowBridge then
        notifyChange()
        return "NO_BRIDGE"
    end

    local tier = self:ComputeDomainTier(dom)
    dom.appHandle = WowBridge.App(dom.namespace, {
        version = dom.version,
        dataTier = tier,
    })

    for i = 1, #activeNames do
        local capName = activeNames[i]
        local spec = dom.capabilities[capName]
        if spec and type(spec.mount) == "function" then
            local ok, res = pcall(spec.mount, dom.appHandle, dom.ctx)
            if ok then
                dom.mountedCaps[capName] = (type(res) == "function") and res or true
            else
                Util.Print(string.format("Error mounting %s.%s: %s", dom.name, capName, tostring(res)))
            end
        else
            dom.mountedCaps[capName] = true
        end
    end

    notifyChange()
    return "OK"
end

function Registry:AcquireCap(capId)
    local domName, capName = Util.SplitCap(capId)
    local dom = domName and self.domains[domName]
    if not dom or not dom.capabilities[capName] then
        return false, "MISSING_CAP"
    end
    local prev = dom.refCounts[capName] or 0
    dom.refCounts[capName] = prev + 1
    if prev == 0 then
        local status = self:RebuildDomain(dom)
        return true, status
    end
    notifyChange()
    return true, "OK"
end

function Registry:ReleaseCap(capId)
    local domName, capName = Util.SplitCap(capId)
    local dom = domName and self.domains[domName]
    if not dom or not dom.capabilities[capName] then
        return false, "MISSING_CAP"
    end
    local prev = dom.refCounts[capName] or 0
    if prev <= 0 then
        return true, "OK"
    end
    local nextVal = prev - 1
    dom.refCounts[capName] = nextVal
    if nextVal == 0 then
        local status = self:RebuildDomain(dom)
        return true, status
    end
    notifyChange()
    return true, "OK"
end

--- Batch-acquire multiple capabilities, rebuilding each affected domain at most once.
function Registry:AcquireCaps(capIds)
    capIds = capIds or {}
    local parsed = {}
    for i = 1, #capIds do
        local capId = capIds[i]
        local domName, capName = Util.SplitCap(capId)
        local dom = domName and self.domains[domName]
        if not dom or not dom.capabilities[capName] then
            return false, "MISSING_CAP", {}, capId
        end
        parsed[#parsed + 1] = { capId = capId, domName = domName, dom = dom, capName = capName }
    end

    local dirtyDomains = {}
    local acquired = {}
    for i = 1, #parsed do
        local item = parsed[i]
        local prev = item.dom.refCounts[item.capName] or 0
        item.dom.refCounts[item.capName] = prev + 1
        acquired[#acquired + 1] = item.capId
        if prev == 0 then
            dirtyDomains[item.domName] = item.dom
        end
    end

    local rebuiltAny = false
    local pendingCombat = false
    for i = 1, #self.domainOrder do
        local domName = self.domainOrder[i]
        local dom = dirtyDomains[domName]
        if dom then
            rebuiltAny = true
            local status = self:RebuildDomain(dom)
            if status == "PENDING_COMBAT" then
                pendingCombat = true
            end
        end
    end
    if not rebuiltAny and #acquired > 0 then
        notifyChange()
    end
    return true, pendingCombat and "PENDING_COMBAT" or "OK", acquired
end

--- Batch-release multiple capabilities, rebuilding each affected domain at most once.
function Registry:ReleaseCaps(capIds)
    capIds = capIds or {}
    local dirtyDomains = {}
    local releasedAny = false
    for i = 1, #capIds do
        local capId = capIds[i]
        local domName, capName = Util.SplitCap(capId)
        local dom = domName and self.domains[domName]
        if dom and dom.capabilities[capName] then
            local prev = dom.refCounts[capName] or 0
            if prev > 0 then
                local nextVal = prev - 1
                dom.refCounts[capName] = nextVal
                releasedAny = true
                if nextVal == 0 then
                    dirtyDomains[domName] = dom
                end
            end
        end
    end

    local rebuiltAny = false
    local pendingCombat = false
    for i = 1, #self.domainOrder do
        local domName = self.domainOrder[i]
        local dom = dirtyDomains[domName]
        if dom then
            rebuiltAny = true
            local status = self:RebuildDomain(dom)
            if status == "PENDING_COMBAT" then
                pendingCombat = true
            end
        end
    end
    if not rebuiltAny and releasedAny then
        notifyChange()
    end
    return true, pendingCombat and "PENDING_COMBAT" or "OK"
end

--- Temporarily boost a mounted domain's dataTier (e.g. S -> XL during CallStream scan).
function Registry:BoostTier(domainName, tier)
    local dom = self.domains[domainName]
    if not dom then return false end
    dom.tierBoost = Util.NormalizeTier(tier)
    if dom.appHandle and _G.WowBridge then
        WowBridge.App(dom.namespace, { dataTier = self:ComputeDomainTier(dom) })
    end
    return true
end

function Registry:ReleaseBoost(domainName)
    local dom = self.domains[domainName]
    if not dom then return false end
    dom.tierBoost = nil
    if dom.appHandle and _G.WowBridge then
        WowBridge.App(dom.namespace, { dataTier = self:ComputeDomainTier(dom) })
    end
    return true
end

function Registry:GetLoadedDomains()
    local list = {}
    for i = 1, #self.domainOrder do
        list[#list + 1] = self.domainOrder[i]
    end
    return list
end

function Registry:GetActiveCaps()
    local caps = {}
    for i = 1, #self.domainOrder do
        local domName = self.domainOrder[i]
        local dom = self.domains[domName]
        local capNames = Util.SortedKeys(dom.capabilities)
        for j = 1, #capNames do
            local cn = capNames[j]
            if (dom.refCounts[cn] or 0) > 0 and dom.mountedCaps[cn] then
                caps[#caps + 1] = domName .. "." .. cn
            end
        end
    end
    return caps
end

function Registry:GetCatalog()
    local out = {}
    for i = 1, #self.domainOrder do
        local domName = self.domainOrder[i]
        local dom = self.domains[domName]
        local caps = {}
        local capNames = Util.SortedKeys(dom.capabilities)
        for j = 1, #capNames do
            local cn = capNames[j]
            local spec = dom.capabilities[cn]
            caps[#caps + 1] = {
                id = domName .. "." .. cn,
                name = cn,
                tier = Util.NormalizeTier(spec.tier),
                active = (dom.refCounts[cn] or 0) > 0,
                mounted = dom.mountedCaps[cn] ~= nil,
                ref_count = dom.refCounts[cn] or 0,
            }
        end
        out[#out + 1] = {
            name = dom.name,
            namespace = dom.namespace,
            addon_name = dom.addonName,
            version = dom.version,
            pending_rebuild = dom.pendingRebuild,
            capabilities = caps,
        }
    end
    return out
end

function Registry:FlushPendingCombatRebuilds()
    local flushed = false
    for i = 1, #self.domainOrder do
        local dom = self.domains[self.domainOrder[i]]
        if dom and dom.pendingRebuild then
            self:RebuildDomain(dom)
            flushed = true
        end
    end
    return flushed
end

-- Public registration API for WowDomains_<Domain> sub-addons
function WowDomains.RegisterDomain(name, spec)
    return Registry:RegisterDomain(name, spec)
end

function WowDomains.BoostDomainTier(name, tier)
    return Registry:BoostTier(name, tier)
end

function WowDomains.ReleaseDomainBoost(name)
    return Registry:ReleaseBoost(name)
end

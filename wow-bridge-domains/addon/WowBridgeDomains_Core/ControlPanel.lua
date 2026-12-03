-- WowBridgeDomains_Core: Unified in-game Control Panel UI + /wd slash commands + AddOnCompartment.
local _, NS = ...
local Util = NS.Util
local Registry = NS.DomainRegistry
local AppManager = NS.AppManager
local WowDomains = _G.WowDomains

local ControlPanel = {
    frame = nil,
    rowWidgets = {},
}
NS.ControlPanel = ControlPanel

local PANEL_W = 520
local PAD_X = 14
local CONTENT_W = PANEL_W - PAD_X * 2
local HEADER_H = 34
local FOOTER_H = 44

local STATE_COLORS = {
    RUNNING        = "|cff4ade80RUNNING|r",
    STOPPED        = "|cff94a3b8STOPPED|r",
    PENDING_START  = "|cfffbbf24PENDING_START|r",
    PENDING_STOP   = "|cfffbbf24PENDING_STOP|r",
    MISSING_DEPS   = "|cfff97316MISSING_DEPS|r",
    ERROR          = "|cfff87171ERROR|r",
}

local function formatState(s)
    return STATE_COLORS[s] or tostring(s)
end

--- Group capability IDs by domain for compact, readable display:
--- e.g. {"combat.auras", "combat.casting", "world.nav"} -> "combat(auras, casting), world(nav)"
local function formatGroupedCaps(capList)
    if not capList or #capList == 0 then
        return "(none)"
    end
    local byDom = {}
    local domOrder = {}
    for i = 1, #capList do
        local dom, cap = Util.SplitCap(capList[i])
        if dom and cap then
            if not byDom[dom] then
                byDom[dom] = {}
                domOrder[#domOrder + 1] = dom
            end
            byDom[dom][#byDom[dom] + 1] = cap
        else
            if not byDom["_"] then
                byDom["_"] = {}
                domOrder[#domOrder + 1] = "_"
            end
            byDom["_"][#byDom["_"] + 1] = tostring(capList[i])
        end
    end
    table.sort(domOrder)
    local parts = {}
    for i = 1, #domOrder do
        local dom = domOrder[i]
        table.sort(byDom[dom])
        if dom == "_" then
            parts[#parts + 1] = table.concat(byDom[dom], ", ")
        else
            parts[#parts + 1] = dom .. "(" .. table.concat(byDom[dom], ", ") .. ")"
        end
    end
    return table.concat(parts, "  |cff475569·|r  ")
end

local function createBorder(parent, r, g, b, a)
    local t = parent:CreateTexture(nil, "BORDER")
    t:SetColorTexture(r, g, b, a)
    return t
end

local function createControlPanelFrame()
    if ControlPanel.frame then
        return ControlPanel.frame
    end

    local f = CreateFrame("Frame", "WowDomainsControlPanel", UIParent)
    f:SetSize(PANEL_W, 320)
    f:SetPoint("CENTER", UIParent, "CENTER", 0, 40)
    f:SetFrameStrata("DIALOG")
    f:EnableMouse(true)
    f:SetMovable(true)
    f:SetClampedToScreen(true)
    f:RegisterForDrag("LeftButton")
    f:SetScript("OnDragStart", f.StartMoving)
    f:SetScript("OnDragStop", f.StopMovingOrSizing)
    f:Hide()

    -- Solid dark background + subtle 1px border
    local bg = f:CreateTexture(nil, "BACKGROUND")
    bg:SetAllPoints(f)
    bg:SetColorTexture(0.07, 0.09, 0.13, 0.96)

    local bTop = createBorder(f, 0.24, 0.32, 0.44, 0.9)
    bTop:SetPoint("TOPLEFT", f, "TOPLEFT", 0, 0)
    bTop:SetPoint("TOPRIGHT", f, "TOPRIGHT", 0, 0)
    bTop:SetHeight(1)
    local bBot = createBorder(f, 0.24, 0.32, 0.44, 0.9)
    bBot:SetPoint("BOTTOMLEFT", f, "BOTTOMLEFT", 0, 0)
    bBot:SetPoint("BOTTOMRIGHT", f, "BOTTOMRIGHT", 0, 0)
    bBot:SetHeight(1)
    local bLeft = createBorder(f, 0.24, 0.32, 0.44, 0.9)
    bLeft:SetPoint("TOPLEFT", f, "TOPLEFT", 0, 0)
    bLeft:SetPoint("BOTTOMLEFT", f, "BOTTOMLEFT", 0, 0)
    bLeft:SetWidth(1)
    local bRight = createBorder(f, 0.24, 0.32, 0.44, 0.9)
    bRight:SetPoint("TOPRIGHT", f, "TOPRIGHT", 0, 0)
    bRight:SetPoint("BOTTOMRIGHT", f, "BOTTOMRIGHT", 0, 0)
    bRight:SetWidth(1)

    -- Header bar
    local headerBg = f:CreateTexture(nil, "ARTWORK")
    headerBg:SetPoint("TOPLEFT", f, "TOPLEFT", 1, -1)
    headerBg:SetPoint("TOPRIGHT", f, "TOPRIGHT", -1, -1)
    headerBg:SetHeight(HEADER_H)
    headerBg:SetColorTexture(0.11, 0.16, 0.24, 1.0)

    local title = f:CreateFontString(nil, "OVERLAY", "GameFontNormalLarge")
    title:SetPoint("LEFT", headerBg, "LEFT", PAD_X, 0)
    title:SetText("WowBridge Domains 控制面  |cff64748bv" .. WowDomains.VERSION .. "|r")

    local closeBtn = CreateFrame("Button", nil, f, "UIPanelCloseButton")
    closeBtn:SetPoint("RIGHT", headerBg, "RIGHT", -2, 0)
    closeBtn:SetScript("OnClick", function() f:Hide() end)

    -- Top summary block (dynamic height, top-down flow)
    local domainSummary = f:CreateFontString(nil, "OVERLAY", "GameFontHighlightSmall")
    domainSummary:SetPoint("TOPLEFT", f, "TOPLEFT", PAD_X, -(HEADER_H + 10))
    domainSummary:SetWidth(CONTENT_W)
    domainSummary:SetJustifyH("LEFT")
    domainSummary:SetWordWrap(true)
    domainSummary:SetSpacing(2)
    f.domainSummary = domainSummary

    local capSummary = f:CreateFontString(nil, "OVERLAY", "GameFontHighlightSmall")
    capSummary:SetPoint("TOPLEFT", domainSummary, "BOTTOMLEFT", 0, -6)
    capSummary:SetWidth(CONTENT_W)
    capSummary:SetJustifyH("LEFT")
    capSummary:SetWordWrap(true)
    capSummary:SetSpacing(2)
    f.capSummary = capSummary

    local divider = f:CreateTexture(nil, "ARTWORK")
    divider:SetHeight(1)
    divider:SetColorTexture(0.20, 0.27, 0.37, 0.9)
    divider:SetPoint("TOPLEFT", capSummary, "BOTTOMLEFT", 0, -10)
    divider:SetPoint("TOPRIGHT", capSummary, "BOTTOMRIGHT", 0, -10)
    f.divider = divider

    local emptyHint = f:CreateFontString(nil, "OVERLAY", "GameFontDisable")
    emptyHint:SetPoint("TOP", divider, "BOTTOM", 0, -24)
    emptyHint:SetWidth(CONTENT_W)
    emptyHint:SetJustifyH("CENTER")
    emptyHint:SetText("暂无已注册的应用插件。\n可用 /wd cap on <domain.cap> 手动测试单个能力。")
    f.emptyHint = emptyHint

    -- Footer bar
    local footerDiv = f:CreateTexture(nil, "ARTWORK")
    footerDiv:SetHeight(1)
    footerDiv:SetColorTexture(0.20, 0.27, 0.37, 0.9)
    footerDiv:SetPoint("BOTTOMLEFT", f, "BOTTOMLEFT", PAD_X, FOOTER_H)
    footerDiv:SetPoint("BOTTOMRIGHT", f, "BOTTOMRIGHT", -PAD_X, FOOTER_H)

    local footerHint = f:CreateFontString(nil, "OVERLAY", "GameFontDisableSmall")
    footerHint:SetPoint("BOTTOMLEFT", f, "BOTTOMLEFT", PAD_X, 15)
    footerHint:SetText("所有开关实时生效，无需 /reload")

    local stopAllBtn = CreateFrame("Button", nil, f, "UIPanelButtonTemplate")
    stopAllBtn:SetSize(96, 24)
    stopAllBtn:SetPoint("BOTTOMRIGHT", f, "BOTTOMRIGHT", -PAD_X, 10)
    stopAllBtn:SetText("全部停止")
    stopAllBtn:SetScript("OnClick", function()
        AppManager:StopAll("control_panel")
        ControlPanel:Refresh()
    end)

    local refreshBtn = CreateFrame("Button", nil, f, "UIPanelButtonTemplate")
    refreshBtn:SetSize(74, 24)
    refreshBtn:SetPoint("RIGHT", stopAllBtn, "LEFT", -8, 0)
    refreshBtn:SetText("刷新")
    refreshBtn:SetScript("OnClick", function()
        ControlPanel:Refresh()
    end)

    ControlPanel.frame = f
    return f
end

function ControlPanel:Refresh()
    local f = self.frame
    if not f or not f:IsShown() then
        return
    end

    local loaded = Registry:GetLoadedDomains()
    f.domainSummary:SetText("|cff38bdf8已加载域插件:|r " .. (#loaded > 0 and table.concat(loaded, ", ") or "(none)"))

    local activeCaps = Registry:GetActiveCaps()
    f.capSummary:SetText("|cff38bdf8活跃能力 (" .. #activeCaps .. "):|r " .. formatGroupedCaps(activeCaps))

    local domH = math.max(14, f.domainSummary:GetStringHeight() or 14)
    local capH = math.max(14, f.capSummary:GetStringHeight() or 14)
    local listTopOffset = HEADER_H + 10 + domH + 6 + capH + 20

    local apps = AppManager:GetAppsList()
    f.emptyHint:SetShown(#apps == 0)

    for i = 1, #self.rowWidgets do
        self.rowWidgets[i]:Hide()
    end

    local cursorY = listTopOffset
    local textColW = CONTENT_W - 104

    for i = 1, #apps do
        local info = apps[i]
        local row = self.rowWidgets[i]
        if not row then
            row = CreateFrame("Frame", nil, f)
            row:SetWidth(CONTENT_W)

            local rbg = row:CreateTexture(nil, "BACKGROUND")
            rbg:SetAllPoints(row)
            rbg:SetColorTexture(0.12, 0.16, 0.22, 0.90)

            local nameFs = row:CreateFontString(nil, "OVERLAY", "GameFontHighlight")
            nameFs:SetPoint("TOPLEFT", row, "TOPLEFT", 10, -8)
            nameFs:SetWidth(textColW)
            nameFs:SetJustifyH("LEFT")
            nameFs:SetWordWrap(true)
            row.nameFs = nameFs

            local subFs = row:CreateFontString(nil, "OVERLAY", "GameFontHighlightSmall")
            subFs:SetPoint("TOPLEFT", nameFs, "BOTTOMLEFT", 0, -4)
            subFs:SetWidth(textColW)
            subFs:SetJustifyH("LEFT")
            subFs:SetWordWrap(true)
            subFs:SetSpacing(2)
            row.subFs = subFs

            local btn = CreateFrame("Button", nil, row, "UIPanelButtonTemplate")
            btn:SetSize(74, 24)
            btn:SetPoint("RIGHT", row, "RIGHT", -10, 0)
            row.btn = btn

            self.rowWidgets[i] = row
        end

        local extra = (info.custom_status ~= "") and ("  |cffcbd5e1[" .. info.custom_status .. "]|r") or ""
        row.nameFs:SetText(info.name .. "  " .. formatState(info.state) .. extra)

        if info.state == "MISSING_DEPS" and #info.missing_deps > 0 then
            row.subFs:SetText("|cfff97316缺少依赖: " .. table.concat(info.missing_deps, ", ") .. "|r")
        elseif info.state == "ERROR" and info.last_error ~= "" then
            row.subFs:SetText("|cfff87171" .. info.last_error .. "|r")
        else
            row.subFs:SetText("|cff94a3b8依赖: " .. formatGroupedCaps(info.deps) .. "|r")
        end

        local nameH = math.max(14, row.nameFs:GetStringHeight() or 14)
        local subH = math.max(12, row.subFs:GetStringHeight() or 12)
        local rowH = math.max(48, 8 + nameH + 4 + subH + 8)

        row:SetHeight(rowH)
        row:ClearAllPoints()
        row:SetPoint("TOPLEFT", f, "TOPLEFT", PAD_X, -cursorY)

        local running = (info.state == "RUNNING" or info.state == "PENDING_START")
        row.btn:SetText(running and "停止" or "启动")
        if row.btn.SetEnabled then
            row.btn:SetEnabled(info.state ~= "MISSING_DEPS")
        end
        row.btn:SetScript("OnClick", function()
            AppManager:ToggleApp(info.id, "control_panel")
            ControlPanel:Refresh()
        end)
        row:Show()

        cursorY = cursorY + rowH + 8
    end

    local bodyBottom = (#apps == 0) and (listTopOffset + 64) or (cursorY + 4)
    local totalH = math.max(200, math.min(600, bodyBottom + FOOTER_H))
    f:SetHeight(totalH)
end

function ControlPanel:Toggle()
    local f = createControlPanelFrame()
    if f:IsShown() then
        f:Hide()
    else
        f:Show()
        self:Refresh()
    end
end

Registry:OnChange(function() ControlPanel:Refresh() end)
AppManager:OnAppChanged(function() ControlPanel:Refresh() end)

-- WoW 10.1+ AddOnCompartment callback (referenced by ## AddonCompartmentFunc in .toc)
function _G.WowDomains_OnCompartmentClick()
    ControlPanel:Toggle()
end

-- Slash commands: /wd
SLASH_WOWDOMAINS1 = "/wd"
SlashCmdList["WOWDOMAINS"] = function(msg)
    msg = (msg or ""):match("^%s*(.-)%s*$")
    local cmd, rest = msg:match("^(%S*)%s*(.-)$")
    cmd = string.lower(cmd or "")

    if cmd == "" or cmd == "panel" or cmd == "ui" then
        ControlPanel:Toggle()
    elseif cmd == "status" then
        local loaded = Registry:GetLoadedDomains()
        local active = Registry:GetActiveCaps()
        Util.Print("Loaded domains: " .. (#loaded > 0 and table.concat(loaded, ", ") or "(none)"))
        Util.Print("Active caps (" .. #active .. "): " .. (#active > 0 and table.concat(active, ", ") or "(none)"))
        local apps = AppManager:GetAppsList()
        if #apps == 0 then
            Util.Print("Registered apps: (none)")
        else
            for i = 1, #apps do
                local a = apps[i]
                Util.Print(string.format("  [%s] %s (%s) deps=[%s]", a.id, a.name, a.state, table.concat(a.deps, ", ")))
            end
        end
    elseif cmd == "domains" then
        local cat = Registry:GetCatalog()
        for i = 1, #cat do
            local d = cat[i]
            local capStrs = {}
            for j = 1, #d.capabilities do
                local c = d.capabilities[j]
                capStrs[#capStrs + 1] = c.name .. (c.active and "(ON)" or "")
            end
            Util.Print(string.format("  %s [%s]: %s", d.namespace, d.addon_name, table.concat(capStrs, ", ")))
        end
    elseif cmd == "start" and rest ~= "" then
        local ok, st = AppManager:StartApp(rest, "slash")
        Util.Print(string.format("start %s -> %s (%s)", rest, tostring(ok), tostring(st)))
    elseif cmd == "stop" and rest ~= "" then
        local ok, st = AppManager:StopApp(rest, "slash")
        Util.Print(string.format("stop %s -> %s (%s)", rest, tostring(ok), tostring(st)))
    elseif cmd == "stopall" or cmd == "off" then
        local stopped = AppManager:StopAll("slash")
        Util.Print("Stopped apps: " .. (#stopped > 0 and table.concat(stopped, ", ") or "(none)"))
    elseif cmd == "cap" then
        local action, capId = rest:match("^(%S+)%s+(%S+)$")
        action = string.lower(action or "")
        if (action == "on" or action == "off") and capId then
            local ok, st = AppManager:SetManualCap(capId, action == "on")
            Util.Print(string.format("cap %s %s -> %s (%s)", action, capId, tostring(ok), tostring(st)))
        else
            Util.Print("Usage: /wd cap on|off <domain.capability>  (e.g. /wd cap on combat.casting)")
        end
    else
        Util.Print("Commands: /wd | /wd status | /wd domains | /wd start <id> | /wd stop <id> | /wd stopall | /wd cap on|off <dom.cap>")
    end
end

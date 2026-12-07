local _, Preview = ...
local state = {}
local INSET = 4

local function message(text)
    print("|cff31de9f[团本满载预览]|r " .. text)
end

local function createCanvas()
    local frame = CreateFrame("Frame", "WowBridgeRaidPreviewCanvas", UIParent)
    frame:Hide()
    frame:SetFrameStrata("TOOLTIP")
    frame:SetFrameLevel(10001)
    frame:EnableMouse(false)
    for _, point in ipairs({"TOPLEFT", "TOPRIGHT", "BOTTOMLEFT", "BOTTOMRIGHT"}) do
        local mark = frame:CreateTexture(nil, "OVERLAY")
        mark:SetColorTexture(49 / 255, 222 / 255, 159 / 255, 1)
        mark:SetSize(2, 2)
        mark:SetPoint(point)
    end
    state.rows = {}
    state.canvas = frame
    return frame
end

local function putRow(index, text, x, y, geo)
    local frame = state.canvas
    local row = state.rows[index]
    if not row then
        local fs = frame:CreateFontString(nil, "ARTWORK")
        fs:SetTextColor(1, 1, 1, 1)
        fs:SetShadowOffset(0, 0)
        fs:SetJustifyH("LEFT")
        fs:SetJustifyV("TOP")
        fs:SetWordWrap(false)
        fs:SetMaxLines(1)
        local backing = frame:CreateTexture(nil, "BACKGROUND")
        backing:SetColorTexture(0, 0, 0, 1)
        backing:SetPoint("TOPLEFT", fs)
        backing:SetPoint("BOTTOMRIGHT", fs, "BOTTOMRIGHT", 1, 0)
        row = { text = fs, backing = backing }
        state.rows[index] = row
    elseif row.hidden then
        row.text:Show()
        row.backing:Show()
        row.hidden = false
    end
    local fs = row.text
    fs:SetFont(geo.font, geo.size, geo.flags)
    -- WoW format strings use doubled bars to display a literal bar glyph.
    fs:SetText((text:gsub("|", "||")))
    fs:ClearAllPoints()
    fs:SetPoint("TOPLEFT", frame, "TOPLEFT", 2.25 + x, -1.75 - y)
end

local function drawRows(geo, layout)
    putRow(1, Preview.CalLine(geo.m, geo.adv, geo.gapY, layout.mode), 0, 0, geo)
    local index = 1
    for enemy = 1, 20 do
        index = index + 1
        local x = math.floor(((enemy - 1) % layout.castCols) * layout.innerW / layout.castCols)
        local y = layout.castY + math.floor((enemy - 1) / layout.castCols) * layout.castStepY
        putRow(index, Preview.CastLine(Preview.EnemyId(enemy), enemy), x, y, geo)
    end
    for member = 1, 60 do
        local unit = Preview.UnitId(member)
        local y = Preview.UnitY(member, layout)
        index = index + 1
        putRow(index, unit, 0, y, geo)
        for slot = 1, 24 do
            local x = Preview.AuraX(slot, layout)
            local name, detail = Preview.AuraParts(unit, slot)
            index = index + 1
            if layout.mode == "compact" then
                putRow(index, name, x, y, geo)
                index = index + 1
                putRow(index, detail, x, y + layout.detailY, geo)
            else
                putRow(index, name .. detail, x, y, geo)
            end
        end
    end
    for i = index + 1, #state.rows do
        local row = state.rows[i]
        if not row.hidden then
            row.text:Hide()
            row.backing:Hide()
            row.hidden = true
        end
    end
end

local function describe()
    if not state.requested then return "已关闭。" end
    if state.reason then return state.reason end
    return string.format("已显示在 Offhand 副屏，%d×%d px，客户区左上 (%d,%d)，单位行高 %d px。",
        state.width, state.height, state.x, state.y, state.unitStep)
end

local function hideWithReason(reason)
    state.reason = reason
    if state.canvas then state.canvas:Hide() end
end

local refresh

local function queueRefresh(delay)
    if not state.requested or state.pending then return end
    state.pending = true
    C_Timer.After(delay or 0, function()
        state.pending = false
        refresh()
    end)
end

refresh = function()
    if not state.requested then return end
    local workspace, reason, transitioning = Preview.GetOffhandWorkspace()
    if not workspace then
        hideWithReason(reason)
        -- Offhand only emits a geometry callback when the final rectangle changed.
        if transitioning then queueRefresh(0.5) end
        return
    end
    local glyphPanel = WowBridge and WowBridge._state and WowBridge._state.glyphPanel
    if not glyphPanel then return hideWithReason("正在等待 WowBridge 字形渲染器。") end

    local frame = state.canvas or createCanvas()
    local x, y = Preview.AnchorToWorkspace(frame, workspace, INSET)
    if not x then return hideWithReason(y) end
    if not state.probe then
        state.probe = glyphPanel.New({ getAnchorFrame = function() return frame end })
    end
    -- Measure against the preview's pixel scale after anchoring it to this workspace.
    frame:Show()
    local geo = state.probe:MeasureGeometry()
    local layout = Preview.Layout(geo.m, geo.adv, geo.rowH, workspace.width - 2 * INSET)
    if layout.width + 2 * INSET > workspace.width or layout.height + 2 * INSET > workspace.height then
        return hideWithReason(string.format("Offhand 副屏为 %d×%d px，完整预览含边距需要 %d×%d px。",
            workspace.width, workspace.height, layout.width + 2 * INSET, layout.height + 2 * INSET))
    end
    frame:SetSize(layout.width, layout.height)
    if state.size ~= geo.size or state.adv ~= geo.adv or state.rowH ~= geo.rowH or state.mode ~= layout.mode then
        drawRows(geo, layout)
    end
    state.width, state.height = layout.width, layout.height
    state.unitStep = layout.unitStep
    state.size, state.adv, state.rowH = geo.size, geo.adv, geo.rowH
    state.x, state.y = x, y
    state.mode, state.reason = layout.mode, nil
end

local function connectOffhand()
    local api = Offhand and Offhand.API
    if not state.connected and api and api.RegisterWorkspaceGeometryCallback then
        state.connected = api.RegisterWorkspaceGeometryCallback(Preview, function() queueRefresh() end)
    end
end

SLASH_WOWBRIDGERAIDPREVIEW1 = "/wbraidpreview"
SlashCmdList["WOWBRIDGERAIDPREVIEW"] = function(input)
    local command = (input or ""):lower():match("^%s*(.-)%s*$")
    if command == "status" then
        message(describe())
    elseif command == "off" or (command == "" and state.requested) then
        state.requested = false
        hideWithReason(nil)
        message(describe())
    elseif command == "" or command == "on" then
        state.requested = true
        connectOffhand()
        refresh()
        message(describe())
    else
        message("/wbraidpreview [on|off|status]")
    end
end

local events = CreateFrame("Frame")
events:RegisterEvent("ADDON_LOADED")
events:RegisterEvent("PLAYER_ENTERING_WORLD")
events:RegisterEvent("DISPLAY_SIZE_CHANGED")
events:RegisterEvent("UI_SCALE_CHANGED")
events:SetScript("OnEvent", function(_, event, name)
    if event == "ADDON_LOADED" and name ~= "Offhand" and name ~= "WowBridgeRaidPreview" then return end
    connectOffhand()
    queueRefresh()
end)

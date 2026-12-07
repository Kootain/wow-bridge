local _, Preview = ...

local function positive(value)
    return type(value) == "number" and value > 0 and value < math.huge
end

local function pixel(value)
    return math.floor(value + 0.5)
end

local function primaryRect(rects)
    if type(rects) ~= "table" then return nil end
    for _, rect in ipairs(rects) do
        if rect.isPrimary then return rect end
    end
    if #rects == 1 then return rects[1] end
end

function Preview.GetOffhandWorkspace()
    local api = _G.Offhand and _G.Offhand.API
    if not (api and api.IsEnabled and api.GetViewportMetrics and api.GetWorkspaceRects) then
        return nil, "Offhand 工作区接口尚未就绪"
    end
    if not api.IsEnabled() then return nil, "Offhand 双屏模式未启用" end
    if api.IsGeometryTransitionActive and api.IsGeometryTransitionActive() then
        return nil, "Offhand 正在切换窗口布局", true
    end

    -- Forever can report one monitor from GetPhysicalScreenSize after spanning.
    -- Offhand reconciles that report with the current UIParent aspect and the
    -- Companion plan (or a confirmed manual layout) before setting isSpanned.
    local m = api.GetViewportMetrics()
    if not (m and m.isSpanned) then return nil, "当前游戏窗口尚未形成跨屏工作区" end
    local rect = primaryRect(api.GetWorkspaceRects())
    if not rect then return nil, "Offhand 未返回可用的主工作区" end
    if not (positive(m.physicalWidth) and positive(m.physicalHeight)
        and positive(m.screenWidth) and positive(m.screenHeight)) then
        return nil, "Offhand 尚未取得客户区尺寸"
    end

    -- API rectangles use UIParent units from bottom-left. Round the four
    -- edges individually so adjacent regions can never gain or lose a pixel.
    local px, py = m.physicalWidth / m.screenWidth, m.physicalHeight / m.screenHeight
    local left, right = pixel(rect.left * px), pixel(rect.right * px)
    local top = pixel((m.screenHeight - rect.top) * py)
    local bottom = pixel((m.screenHeight - rect.bottom) * py)
    if left < 0 or top < 0 or right > m.physicalWidth or bottom > m.physicalHeight
        or right <= left or bottom <= top then
        return nil, "Offhand 返回的工作区超出当前客户区"
    end
    return {
        id = rect.id, x = left, y = top, width = right - left, height = bottom - top,
        clientWidth = m.physicalWidth, clientHeight = m.physicalHeight,
        uiWidth = m.screenWidth, uiHeight = m.screenHeight,
    }
end

function Preview.AnchorToWorkspace(frame, workspace, inset)
    if not (frame and workspace) then return nil, "预览框体或工作区尚未就绪" end
    inset = pixel(inset or 0)
    if inset < 0 or inset * 2 >= math.min(workspace.width, workspace.height) then
        return nil, "面板边距超出工作区"
    end
    local uiWidth, uiHeight = UIParent:GetWidth(), UIParent:GetHeight()
    if uiWidth ~= workspace.uiWidth or uiHeight ~= workspace.uiHeight then
        return nil, "游戏画布尺寸已变化，正在等待新的工作区"
    end
    local uiScale = UIParent:GetEffectiveScale()
    if not positive(uiScale) then return nil, "游戏画布缩放尚未就绪" end
    -- One local unit is one physical client pixel. Per-monitor Windows DPI and
    -- Offhand's optional panel scale apply to ordinary windows, not the raster.
    local effective = uiScale * uiHeight / workspace.clientHeight
    if frame.SetIgnoreParentScale then
        frame:SetIgnoreParentScale(true)
        frame:SetScale(effective)
    else
        frame:SetScale(effective / frame:GetParent():GetEffectiveScale())
    end
    -- SetPoint offsets use the moving frame's scale, even when relativeTo is
    -- UIParent. Undo that scaling separately for the two canvas dimensions.
    local factor = uiScale / frame:GetEffectiveScale()
    local x, y = workspace.x + inset, workspace.y + inset
    frame:ClearAllPoints()
    frame:SetPoint("TOPLEFT", UIParent, "TOPLEFT",
        x * uiWidth / workspace.clientWidth * factor,
        -y * uiHeight / workspace.clientHeight * factor)
    return x, y
end

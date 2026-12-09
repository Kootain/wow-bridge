-- WowBridge: Business-Agnostic Secret-Text Glyph Canvas (`GlyphPanel.lua`)
--
-- Provides a generic `WkGlyph.ttf` optical surface riding on `AUX_ROI` (Lane 2):
--   * Zero WoW game semantics inside WowBridge (pure geometric `rows` and `aura` boxes).
--   * Registration-time HTML-Flow Shelf Packing targeting configurable aspect ratio (default 1:1).
--   * Block-internal tight packing: unused rows are Hide() (transparent, 0 GPU draw calls).
--   * Self-describing wire rows `|<modId>|<f0>§<f1>§...§` + calibration header `WB01<m><adv><gap> ...`.
--   * Static module bounding boxes exported in CTRL_MANIFEST for Rust dirty-rect pixel caching.

local _, NS = ...
NS = NS or {}

local floor = math.floor
local ceil = math.ceil
local max = math.max
local min = math.min
local sqrt = math.sqrt

local GLYPH_FONT_PATH = "Interface\\AddOns\\WowBridge\\Fonts\\WkGlyph.ttf"
local CODEC_VER = 1
local GLYPH_W = 4
local GLYPH_H = 5
local GAP_Y = 1
local CAL_TAIL = " 0123456789.:smhd"
local CAL_LEN = 25
local SEP = "§"
local FIELD_GAP_PX = 1
local ANCHOR_BIAS_PX = 0.25
local ROI_PAD_PX = 2
local SAMPLE_TEXT = "0000000000"

local GlyphPanel = {}
GlyphPanel.__index = GlyphPanel

local function disableMouse(frame)
    if not frame then return end
    if frame.EnableMouse then pcall(frame.EnableMouse, frame, false) end
    if frame.SetMouseClickEnabled then pcall(frame.SetMouseClickEnabled, frame, false) end
    if frame.SetMouseMotionEnabled then pcall(frame.SetMouseMotionEnabled, frame, false) end
end

local function callFirst(obj, ...)
    for i = 1, select("#", ...) do
        local name = select(i, ...)
        if obj[name] then
            return obj[name]
        end
    end
    return nil
end

local function ensureAuraContainerLoaded()
    if not (C_AddOns and C_AddOns.LoadAddOn) then
        return false
    end
    if C_AddOns.IsAddOnLoaded and C_AddOns.IsAddOnLoaded("Blizzard_AuraContainer") then
        return true
    end
    local ok, loaded = pcall(C_AddOns.LoadAddOn, "Blizzard_AuraContainer")
    return ok and loaded == true
end

function GlyphPanel.New(opts)
    opts = opts or {}
    local self = setmetatable({}, GlyphPanel)
    self.onLayoutChanged = opts.onLayoutChanged -- fn(enabled, offsetX, offsetY, widthPx, heightPx, boxes)
    self.getOriginOffset = opts.getOriginOffset -- fn() -> (offsetX, offsetY)
    self.getAnchorFrame = opts.getAnchorFrame   -- fn() -> rootFrame

    self.aspectRatio = tonumber(opts.aspectRatio) or 1.0
    self.humanMode = false
    self.hidden = false
    self.builds = 0
    self.geo = nil
    self.containerFrame = nil
    self.calRow = nil
    self.modules = {}      -- key -> module descriptor
    self.moduleOrder = {}  -- deterministic list of keys
    self.lastBoxes = {}    -- latest ManifestGlyphBox table list
    self.totalW = 0
    self.totalH = 0
    self.auxOffsetX = 0
    self.auxOffsetY = 0
    self.pendingRebuild = false
    self.probeFrame = nil
    self.probeFs = nil
    return self
end

--- Measure runtime physical glyph metrics (`m`, `adv`, `fontSize`) against WoW's font engine
--- using the battle-tested WoW 12.x DPI scale formula (`r = h0 / 5`, `size = 5 * m / r`, MONOCHROME).
--- Falls back deterministically to `m=1, adv=4` in offline unit-test harnesses.
function GlyphPanel:MeasureGeometry()
    if self.humanMode then
        local fontPath = (GameFontNormal and GameFontNormal.GetFont and select(1, GameFontNormal:GetFont()))
            or STANDARD_TEXT_FONT
            or "Fonts\\FRIZQT__.TTF"
        return {
            m = 1,
            adv = 12,
            gapY = 3,
            size = 12,
            rowH = 15,
            font = fontPath,
            flags = "",
            human = true,
        }
    end

    local root = self.getAnchorFrame and self.getAnchorFrame() or nil
    if not (root and root.CreateFontString) then
        return {
            m = 1,
            adv = GLYPH_W,
            gapY = GAP_Y,
            size = GLYPH_H,
            rowH = GLYPH_H + GAP_Y,
            font = GLYPH_FONT_PATH,
            flags = "MONOCHROME",
            human = false,
        }
    end

    if not self.probeFs then
        local fs = root:CreateFontString(nil, "OVERLAY")
        fs:SetPoint("TOPLEFT", root, "TOPLEFT", 0, 0)
        if fs.SetAlpha then pcall(fs.SetAlpha, fs, 0) end
        self.probeFs = fs
    end

    local fs = self.probeFs
    if not (fs.GetStringWidth and fs.GetStringHeight) then
        return {
            m = 1,
            adv = GLYPH_W + 1,
            gapY = GAP_Y,
            size = GLYPH_H,
            rowH = GLYPH_H + GAP_Y,
            font = GLYPH_FONT_PATH,
            flags = "MONOCHROME",
            human = false,
        }
    end

    local function measure(size)
        local ok, applied = pcall(fs.SetFont, fs, GLYPH_FONT_PATH, size, "MONOCHROME")
        if not ok or applied == false then
            return nil
        end
        fs:SetText(SAMPLE_TEXT)
        local h, w = fs:GetStringHeight(), fs:GetStringWidth()
        if type(h) ~= "number" or type(w) ~= "number" or h <= 0 or w <= 0 then
            return nil
        end
        return h, w / #SAMPLE_TEXT
    end

    local fallback = {
        m = 1,
        adv = GLYPH_W + 1, -- 4px glyph + 1px WoW advance spacing
        gapY = GAP_Y,
        size = GLYPH_H,
        rowH = GLYPH_H + GAP_Y,
        font = GLYPH_FONT_PATH,
        flags = "MONOCHROME",
        human = false,
    }

    local h0 = measure(GLYPH_H)
    if not h0 then
        return fallback
    end
    local r = h0 / GLYPH_H -- actual scale factor from WoW DPI / UI text scaling
    for m = 1, 3 do
        local size = GLYPH_H * m / r
        local h, per = measure(size)
        if h and math.abs(h - GLYPH_H * m) < 0.3 then
            local adv = ceil(per - 0.01)
            if per < GLYPH_W * m + 0.5 then
                -- WoW reports bare glyph width while advancing by +1px in practice
                adv = GLYPH_W * m + 1
            end
            return {
                m = m,
                adv = adv,
                gapY = GAP_Y,
                size = size,
                rowH = (GLYPH_H + GAP_Y) * m,
                font = GLYPH_FONT_PATH,
                flags = "MONOCHROME",
                human = false,
            }
        end
    end

    return fallback
end

--- Compute shelf-packed static module bounding boxes targeting `self.aspectRatio` (default 1:1).
--- Pure function of `(modules, geo, aspectRatio)` — testable offline without WoW UI!
function GlyphPanel:ComputeShelfLayout(geo)
    local active = {}
    for _, key in ipairs(self.moduleOrder) do
        local mod = self.modules[key]
        if mod and not mod.unregistered then
            active[#active + 1] = mod
        end
    end
    if #active == 0 then
        return {}, 0, 0
    end

    local m = geo.m
    local adv = geo.adv
    local rowH = geo.rowH
    local gapX = 4 * m
    local gapY = 2 * m
    local calW = CAL_LEN * adv
    local calH = rowH + 2 * m

    -- Compute each module's tight physical bounding box
    local items = {}
    local totalArea = 0
    local maxBoxW = calW
    for i = 1, #active do
        local mod = active[i]
        local maxIdLen = 1
        for j = 1, #mod.modIds do
            if #mod.modIds[j] > maxIdLen then
                maxIdLen = #mod.modIds[j]
            end
        end
        local fieldSum = 0
        for j = 1, #mod.fields do
            fieldSum = fieldSum + mod.fields[j]
        end
        local fieldCount = #mod.fields
        -- |<modId>| + fields + `§` per field + 1px gaps between chained FontStrings
        local rowChars = (maxIdLen + 2) + fieldSum + fieldCount
        local boxW = rowChars * adv + (fieldCount * 2 + 2) * m
        local boxH = mod.totalMaxRows * rowH
        totalArea = totalArea + (boxW + gapX) * (boxH + gapY)
        if boxW > maxBoxW then
            maxBoxW = boxW
        end
        items[#items + 1] = {
            mod = mod,
            w = boxW,
            h = boxH,
        }
    end

    -- Sort tallest-first (tie-break by key) for compact shelf packing
    table.sort(items, function(a, b)
        if a.h ~= b.h then
            return a.h > b.h
        end
        return a.mod.key < b.mod.key
    end)

    local ratio = max(0.25, min(4.0, self.aspectRatio or 1.0))
    local targetW = max(maxBoxW, ceil(sqrt(totalArea * ratio)))

    local cursorX = 0
    local cursorY = calH
    local shelfH = 0
    local usedW = calW
    local placements = {}

    for i = 1, #items do
        local it = items[i]
        if cursorX > 0 and (cursorX + it.w) > targetW then
            cursorX = 0
            cursorY = cursorY + shelfH + gapY
            shelfH = 0
        end
        placements[#placements + 1] = {
            mod = it.mod,
            x = cursorX,
            y = cursorY,
            w = it.w,
            h = it.h,
        }
        if cursorX + it.w > usedW then
            usedW = cursorX + it.w
        end
        if it.h > shelfH then
            shelfH = it.h
        end
        cursorX = cursorX + it.w + gapX
    end

    local totalH = cursorY + shelfH
    return placements, usedW, totalH
end

local function createGlyphFontString(parent, geo, text)
    local fs = parent:CreateFontString(nil, "OVERLAY")
    pcall(fs.SetFont, fs, geo.font or GLYPH_FONT_PATH, geo.size, geo.flags ~= nil and geo.flags or "MONOCHROME")
    if fs.SetShadowOffset then pcall(fs.SetShadowOffset, fs, 0, 0) end
    if fs.SetShadowColor then pcall(fs.SetShadowColor, fs, 0, 0, 0, 0) end
    fs:SetTextColor(1, 1, 1, 1)
    if fs.SetJustifyH then pcall(fs.SetJustifyH, fs, "LEFT") end
    if fs.SetJustifyV then pcall(fs.SetJustifyV, fs, "TOP") end
    if fs.SetWordWrap then pcall(fs.SetWordWrap, fs, false) end
    if fs.SetMaxLines then pcall(fs.SetMaxLines, fs, 1) end
    if text ~= nil then
        fs:SetText(text)
    end
    return fs
end

local function createChainedRow(parent, modId, fieldCount, geo)
    local row = CreateFrame("Frame", nil, parent)
    disableMouse(row)

    local bg = row:CreateTexture(nil, "BACKGROUND")
    bg:SetColorTexture(0, 0, 0, 1)

    local prefix = createGlyphFontString(row, geo, geo.human and (modId .. " ") or ("|" .. modId .. "|"))
    prefix:SetPoint("TOPLEFT", row, "TOPLEFT", 0, 0)
    if geo.human then
        prefix:SetTextColor(1, 0.82, 0, 1)
    end

    local fields = {}
    local prev = prefix
    local lastSep = prefix
    for f = 1, fieldCount do
        local fs = createGlyphFontString(row, geo, "")
        fs:SetPoint("TOPLEFT", prev, "TOPRIGHT", FIELD_GAP_PX, 0)
        fields[f] = fs

        local sep = createGlyphFontString(row, geo, geo.human and "  " or SEP)
        sep:SetPoint("TOPLEFT", fs, "TOPRIGHT", FIELD_GAP_PX, 0)

        prev = sep
        lastSep = sep
    end

    -- Black backing covers ONLY the rendered text span (+1px right guard, transparent beyond last `§`)
    bg:SetPoint("TOPLEFT", prefix, "TOPLEFT", 0, 0)
    bg:SetPoint("BOTTOMRIGHT", lastSep, "BOTTOMRIGHT", 1, 0)

    row.prefix = prefix
    row.fields = fields
    row.bg = bg
    return row
end

function GlyphPanel:_retireFrame()
    if self.containerFrame then
        self.containerFrame:Hide()
        for _, key in ipairs(self.moduleOrder) do
            local mod = self.modules[key]
            if mod then
                if mod.auraContainer and mod.auraContainer.SetUnit then
                    pcall(mod.auraContainer.SetUnit, mod.auraContainer, nil)
                end
                mod.auraContainer = nil
                mod.rowFrames = nil
                mod.boxFrame = nil
            end
        end
        self.containerFrame = nil
        self.calRow = nil
    end
end

--- Rebuild the unified `AUX_ROI` Glyph Canvas after registration, unregistration,
--- aspect-ratio update, human/machine toggle, or display scale change.
function GlyphPanel:Rebuild()
    self.pendingRebuild = false
    self:_retireFrame()
    local geo = self:MeasureGeometry()
    self.geo = geo

    local placements, totalW, totalH = self:ComputeShelfLayout(geo)
    self.totalW = totalW
    self.totalH = totalH

    local boxes = {}
    for i = 1, #placements do
        local p = placements[i]
        boxes[#boxes + 1] = {
            k = p.mod.key,
            m = p.mod.modIds,
            x = p.x,
            y = p.y,
            w = p.w,
            h = p.h,
            f = #p.mod.fields,
            r = p.mod.totalMaxRows,
        }
    end
    self.lastBoxes = boxes

    if #placements == 0 or self.hidden then
        if self.onLayoutChanged then
            self.onLayoutChanged(false, 0, 0, 0, 0, {})
        end
        return
    end

    local ox, oy = 0, 0
    if self.getOriginOffset then
        ox, oy = self.getOriginOffset()
    end
    self.auxOffsetX = ox
    self.auxOffsetY = oy

    local root = self.getAnchorFrame and self.getAnchorFrame() or nil
    if root and CreateFrame then
        self.builds = self.builds + 1
        local panelName = (self.builds == 1) and "WowBridgeGlyphCanvas" or nil
        local panel = CreateFrame("Frame", panelName, root)
        panel:SetFrameStrata("TOOLTIP")
        panel:SetFrameLevel(10000)
        panel:SetSize(totalW, totalH)
        -- Inset by ROI_PAD_PX inside AUX_ROI so ANCHOR_BIAS_PX (+0.25, +0.25) never clips row 0 at y=-1
        panel:SetPoint("TOPLEFT", root, "TOPLEFT", ox + ROI_PAD_PX + ANCHOR_BIAS_PX, -(oy + ROI_PAD_PX - ANCHOR_BIAS_PX))
        disableMouse(panel)
        panel:Show()
        self.containerFrame = panel

        -- Row 0: Calibration header (`WB01<m><adv><gap> 0123456789.:smhd`)
        local calBg = panel:CreateTexture(nil, "BACKGROUND")
        calBg:SetColorTexture(0, 0, 0, 1)
        local calText = geo.human and "WowBridge Glyph Canvas (HUMAN)"
            or string.format("WB%02x%d%02d%d%s", CODEC_VER, geo.m, geo.adv, geo.gapY, CAL_TAIL)
        local calFs = createGlyphFontString(panel, geo, calText)
        calFs:SetPoint("TOPLEFT", panel, "TOPLEFT", 0, 0)
        if geo.human then
            calFs:SetTextColor(0.25, 0.86, 0.43, 1)
        end
        calBg:SetPoint("TOPLEFT", calFs, "TOPLEFT", 0, 0)
        calBg:SetPoint("BOTTOMRIGHT", calFs, "BOTTOMRIGHT", 1, 0)
        self.calRow = calFs

        -- Build each module inside its static shelf-packed bounding box
        for i = 1, #placements do
            local p = placements[i]
            local mod = p.mod
            if mod.kind == "aura" then
                self:_buildAuraModule(panel, mod, p, geo)
            else
                self:_buildRowsModule(panel, mod, p, geo)
            end
        end
    end

    if self.onLayoutChanged then
        self.onLayoutChanged(true, ox, oy, totalW + ROI_PAD_PX * 2, totalH + ROI_PAD_PX * 2, boxes)
    end
end

function GlyphPanel:_buildRowsModule(panel, mod, p, geo)
    local box = CreateFrame("Frame", nil, panel)
    box:SetSize(p.w, p.h)
    box:SetPoint("TOPLEFT", panel, "TOPLEFT", p.x, -p.y)
    disableMouse(box)
    if mod.hidden then box:Hide() else box:Show() end
    mod.boxFrame = box

    local rows = {}
    local modId = mod.modIds[1]
    local fieldCount = #mod.fields
    for r = 1, mod.totalMaxRows do
        local row = createChainedRow(box, modId, fieldCount, geo)
        row:SetSize(p.w, geo.rowH)
        row:SetPoint("TOPLEFT", box, "TOPLEFT", 0, -(r - 1) * geo.rowH)
        -- Replay cached plain texts if rebuilt on scale change
        local cached = mod.cachedTexts[r]
        if cached then
            for f = 1, fieldCount do
                if cached[f] ~= nil then
                    row.fields[f]:SetText(cached[f])
                end
            end
        end
        if r <= (mod.activeRows or 0) then
            row:Show()
        else
            row:Hide()
        end
        rows[r] = row
    end
    mod.rowFrames = rows

    -- Invoke optional onRebuild callback so upper-layer plugins can re-attach DurationTextBinding / Secret hooks
    if mod.onRebuild then
        pcall(mod.onRebuild, mod.handle)
    end
end

function GlyphPanel:_buildAuraModule(panel, mod, p, geo)
    if not ensureAuraContainerLoaded() then
        return
    end
    local ok, c = pcall(CreateFrame, "AuraContainer", nil, panel, "CustomAuraContainerTemplate")
    if not (ok and c) then
        return
    end
    c:SetPoint("TOPLEFT", panel, "TOPLEFT", p.x, -p.y)
    c:SetSize(p.w, p.h)
    disableMouse(c)
    if mod.hidden then c:Hide() else c:Show() end

    local setAnchor = callFirst(c, "SetFlowLayoutAnchorPoint", "SetAuraLayoutAnchorPoint")
    if setAnchor then pcall(setAnchor, c, "TOPLEFT") end
    if AnchorUtil and AnchorUtil.FlowDirection then
        local setDir = callFirst(c, "SetFlowLayoutGrowthDirection", "SetAuraLayoutGrowthDirection")
        if setDir then
            pcall(setDir, c, AnchorUtil.FlowDirection.Right, AnchorUtil.FlowDirection.Down)
        end
    end
    local setMaxW = callFirst(c, "SetFlowLayoutMaximumLineSize", "SetAuraLayoutRowWidth")
    if setMaxW then pcall(setMaxW, c, p.w) end
    local setPad = callFirst(c, "SetFlowLayoutPadding", "SetAuraLayoutPadding")
    if setPad then pcall(setPad, c, 0, 0, 0, 0) end

    local fieldCount = #mod.fields
    for gIdx = 1, #mod.groups do
        local grp = mod.groups[gIdx]
        pcall(c.AddAuraGroup, c, grp.key or grp.modId, grp.filter, {
            maxFrameCount = grp.maxRows,
            candidateFilters = {},
            layout = {
                elementWidth = p.w,
                elementHeight = geo.rowH,
                elementSpacing = 0,
                lineSpacing = 0,
            },
            initializeFrame = function(button)
                button:SetSize(p.w, geo.rowH)
                disableMouse(button)
                local row = createChainedRow(button, grp.modId, fieldCount, geo)
                row:SetAllPoints(button)
                if fieldCount >= 1 and button.SetSpellName then
                    button:SetSpellName(row.fields[1])
                end
                if fieldCount >= 2 and button.SetApplicationCount then
                    button:SetApplicationCount(row.fields[2], {})
                end
                if fieldCount >= 3 and button.SetDurationText then
                    button:SetDurationText(row.fields[3], {})
                end
            end,
        })
    end

    if mod.unit and c.SetUnit then
        pcall(c.SetUnit, c, mod.unit)
    end
    mod.auraContainer = c
end

--- Register a generic business-agnostic Glyph Module under `nsId`.
function GlyphPanel:RegisterModule(nsId, key, opts)
    assert(type(key) == "string" and #key > 0 and #key <= 24, "GlyphModule: key must be 1..24 chars")
    opts = opts or {}
    local kind = (opts.kind == "aura") and "aura" or "rows"
    local fields = opts.fields
    assert(type(fields) == "table" and #fields >= 1 and #fields <= 8, "GlyphModule: fields must be 1..8 column max-char widths")
    local cleanFields = {}
    for i = 1, #fields do
        cleanFields[i] = max(1, min(96, floor(tonumber(fields[i]) or 4)))
    end

    local modIds = {}
    local groups = nil
    local totalMaxRows = 0
    if kind == "aura" then
        assert(type(opts.groups) == "table" and #opts.groups >= 1, "GlyphModule(aura): groups required")
        groups = {}
        for i = 1, #opts.groups do
            local g = opts.groups[i]
            local mid = tostring(g.modId or g.key or key)
            local mr = max(1, min(64, floor(tonumber(g.maxRows) or 8)))
            groups[i] = {
                key = tostring(g.key or mid),
                modId = mid,
                filter = tostring(g.filter or "HELPFUL"),
                maxRows = mr,
            }
            modIds[#modIds + 1] = mid
            totalMaxRows = totalMaxRows + mr
        end
    else
        local mid = tostring(opts.modId or key)
        modIds[1] = mid
        totalMaxRows = max(1, min(64, floor(tonumber(opts.maxRows) or 1)))
    end

    local isNew = (self.modules[key] == nil)
    local mod = {
        nsId = nsId,
        key = key,
        kind = kind,
        fields = cleanFields,
        modIds = modIds,
        groups = groups,
        unit = opts.unit,
        totalMaxRows = totalMaxRows,
        activeRows = 0,
        cachedTexts = {},
        onRebuild = opts.onRebuild,
        hidden = false,
        unregistered = false,
        rowFrames = nil,
        boxFrame = nil,
        auraContainer = nil,
    }

    local panelSelf = self
    local handle = { key = key, kind = kind, modIds = modIds }
    mod.handle = handle

    function handle:SetRowCount(n)
        n = max(0, min(mod.totalMaxRows, floor(tonumber(n) or 0)))
        mod.activeRows = n
        if mod.rowFrames then
            for r = 1, mod.totalMaxRows do
                local rf = mod.rowFrames[r]
                if rf then
                    if r <= n then rf:Show() else rf:Hide() end
                end
            end
        end
    end

    function handle:GetField(rowIdx, fieldIdx)
        if not mod.rowFrames then return nil end
        local rf = mod.rowFrames[rowIdx]
        return rf and rf.fields and rf.fields[fieldIdx] or nil
    end

    function handle:SetFieldText(rowIdx, fieldIdx, value)
        if rowIdx < 1 or rowIdx > mod.totalMaxRows or fieldIdx < 1 or fieldIdx > #mod.fields then
            return false
        end
        -- Only cache non-secret plain strings for scale-rebuild replay
        if not (issecretvalue and issecretvalue(value)) then
            mod.cachedTexts[rowIdx] = mod.cachedTexts[rowIdx] or {}
            mod.cachedTexts[rowIdx][fieldIdx] = (value == nil) and "" or tostring(value)
        end
        local fs = self:GetField(rowIdx, fieldIdx)
        if fs then
            fs:SetText(value == nil and "" or value)
            return true
        end
        return false
    end

    function handle:SetUnit(unit)
        mod.unit = unit
        if mod.auraContainer and mod.auraContainer.SetUnit then
            local ok, err = pcall(mod.auraContainer.SetUnit, mod.auraContainer, unit)
            if ok and unit ~= nil then
                local refreshFn = callFirst(mod.auraContainer, "ForceUpdate", "Update", "Refresh", "MarkDirty")
                if refreshFn then
                    pcall(refreshFn, mod.auraContainer)
                end
            end
            return ok, err
        end
        return false, "no_container"
    end

    function handle:SetVisible(shown)
        mod.hidden = not shown
        local target = mod.auraContainer or mod.boxFrame
        if target then
            if shown then
                pcall(target.Show, target)
            else
                pcall(target.Hide, target)
            end
        end
    end

    function handle:Unregister()
        return panelSelf:UnregisterModule(key)
    end

    self.modules[key] = mod
    if isNew then
        self.moduleOrder[#self.moduleOrder + 1] = key
    end
    self:Rebuild()
    return handle
end

function GlyphPanel:UnregisterModule(key)
    local mod = self.modules[key]
    if not mod then
        return false
    end
    mod.unregistered = true
    self.modules[key] = nil
    local kept = {}
    for i = 1, #self.moduleOrder do
        if self.moduleOrder[i] ~= key then
            kept[#kept + 1] = self.moduleOrder[i]
        end
    end
    self.moduleOrder = kept
    self:Rebuild()
    return true
end

function GlyphPanel:UnregisterNamespace(nsId)
    local changed = false
    local kept = {}
    for i = 1, #self.moduleOrder do
        local k = self.moduleOrder[i]
        local mod = self.modules[k]
        if mod and mod.nsId == nsId then
            mod.unregistered = true
            self.modules[k] = nil
            changed = true
        elseif mod then
            kept[#kept + 1] = k
        end
    end
    if changed then
        self.moduleOrder = kept
        self:Rebuild()
    end
    return changed
end

function GlyphPanel:SetAspectRatio(ratio)
    local r = tonumber(ratio)
    if not r or r < 0.25 or r > 4.0 then
        return false
    end
    self.aspectRatio = r
    self:Rebuild()
    return true
end

function GlyphPanel:SetHumanMode(human)
    self.humanMode = not not human
    self:Rebuild()
end

function GlyphPanel:SetHidden(hidden)
    self.hidden = not not hidden
    self:Rebuild()
end

--- Safe rebuild request: defers until PLAYER_REGEN_ENABLED if currently in combat lockdown.
function GlyphPanel:RequestRebuild()
    if #self.moduleOrder == 0 then
        return false
    end
    if InCombatLockdown and InCombatLockdown() then
        self.pendingRebuild = true
        return false
    end
    self:Rebuild()
    return true
end

--- Out-of-combat periodic geometry drift check (handles window resize / DPI changes cleanly).
function GlyphPanel:CheckGeometry()
    if #self.moduleOrder == 0 or self.hidden or self.humanMode then
        return false
    end
    if InCombatLockdown and InCombatLockdown() then
        return false
    end
    if self.pendingRebuild then
        self:Rebuild()
        return true
    end
    local prev = self.geo
    if not prev then
        self:Rebuild()
        return true
    end
    local cur = self:MeasureGeometry()
    if cur.m ~= prev.m or cur.adv ~= prev.adv or math.abs((cur.size or 0) - (prev.size or 0)) > 0.05 then
        self:Rebuild()
        return true
    end
    return false
end

function GlyphPanel:GetManifestBoxes()
    return self.lastBoxes or {}
end

function GlyphPanel:GetStats()
    return {
        modules = #self.moduleOrder,
        width = self.totalW,
        height = self.totalH,
        aspectRatio = self.aspectRatio,
        humanMode = self.humanMode,
        hidden = self.hidden,
        m = self.geo and self.geo.m or 1,
        adv = self.geo and self.geo.adv or GLYPH_W,
    }
end

NS.GlyphPanel = GlyphPanel
return GlyphPanel

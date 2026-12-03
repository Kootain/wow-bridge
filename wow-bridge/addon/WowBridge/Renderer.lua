-- WowBridge: Fixed Control Beacon (20x4 @ 4px) + Dynamic Optical Lanes Renderer
-- Features:
--   * Permanent 80x16 px Control Beacon carrying 4-corner anchors, 4-level gray ramp,
--     primary R/G/B 3x3 ICC calibration patches, focus flags & up to 4 dynamic Lane descriptors.
--   * Lazy Texture Pool per dynamic lane (zero WoW Texture leaks, combat-safe Show/Hide/Resize).
--   * 1:1 physical pixel alignment (`SetIgnoreParentScale` + `alignPixels`) + dirty-cell cache.

local _, NS = ...
NS = NS or {}

local Protocol = NS.Protocol
local floor = math.floor

local Renderer = {}
Renderer.__index = Renderer

local LEVELS_4 = { 0 / 255, 85 / 255, 170 / 255, 255 / 255 }
local LEVELS_8 = {
    0 / 255, 36 / 255, 73 / 255, 109 / 255,
    146 / 255, 182 / 255, 219 / 255, 255 / 255,
}

-- Precompute the 65 data cell coordinates (0-based col, row) inside the fixed 20x4 Control Beacon
local BEACON_DATA_COORDS = {}
do
    -- Row 0: cols 6..17 (12 cells)
    for c = 6, 17 do BEACON_DATA_COORDS[#BEACON_DATA_COORDS + 1] = { c, 0 } end
    -- Row 1: cols 0..19 (20 cells)
    for c = 0, 19 do BEACON_DATA_COORDS[#BEACON_DATA_COORDS + 1] = { c, 1 } end
    -- Row 2: cols 0..19 (20 cells)
    for c = 0, 19 do BEACON_DATA_COORDS[#BEACON_DATA_COORDS + 1] = { c, 2 } end
    -- Row 3: cols 5..17 (13 cells)
    for c = 5, 17 do BEACON_DATA_COORDS[#BEACON_DATA_COORDS + 1] = { c, 3 } end
end

Renderer.BEACON_DATA_COORDS = BEACON_DATA_COORDS

-- Preset DATA lane specifications (also used for manual `/wb9 profile` overrides)
Renderer.DATA_TIERS = {
    S     = { name = "S",     cols = 32, rows = 6,  cellPx = 4, levels = 4, localCal8 = false, holdSec = 0.085 },
    M     = { name = "M",     cols = 40, rows = 10, cellPx = 4, levels = 4, localCal8 = false, holdSec = 0.065 },
    L     = { name = "L",     cols = 48, rows = 16, cellPx = 4, levels = 4, localCal8 = false, holdSec = 0.050 },
    XL    = { name = "XL",    cols = 64, rows = 20, cellPx = 4, levels = 4, localCal8 = false, holdSec = 0.050 },
    TURBO = { name = "TURBO", cols = 56, rows = 16, cellPx = 4, levels = 8, localCal8 = true,  holdSec = 0.050 },
}

-- Canonical per-block byte budgets corresponding to each preset tier (computed from Protocol)
Renderer.TIER_BYTES = {
    none  = 0,
    S     = Protocol.MaxDataBlockBytes(32, 6,  4, false), -- 131 B
    M     = Protocol.MaxDataBlockBytes(40, 10, 4, false), -- 287 B
    L     = Protocol.MaxDataBlockBytes(48, 16, 4, false), -- 563 B
    XL    = Protocol.MaxDataBlockBytes(64, 20, 4, false), -- 947 B
    TURBO = Protocol.MaxDataBlockBytes(56, 16, 8, true),  -- 986 B
}

Renderer.MAX_SUM_DATA_BYTES = 1440

--- Synthesize a single unified DATA lane specification matching the summed byte budget
--- of all registered apps (capped at MAX_SUM_DATA_BYTES to protect viewport footprint).
function Renderer.BuildDataSpecForBytes(targetBytes, useTurbo)
    if not targetBytes or targetBytes <= 0 then
        return nil
    end
    local capped = math.min(Renderer.MAX_SUM_DATA_BYTES, math.ceil(targetBytes))

    if useTurbo then
        if capped <= Renderer.TIER_BYTES.TURBO then
            return Renderer.DATA_TIERS.TURBO
        end
        local cols = 64
        local dataCells = math.ceil(((capped + Protocol.LANE_OVERHEAD) * 8) / 9)
        local rows = math.max(10, math.min(24, math.ceil((dataCells + 8) / cols)))
        local cap = Protocol.MaxDataBlockBytes(cols, rows, 8, true)
        return {
            name = string.format("TURBO(%dB)", cap),
            cols = cols,
            rows = rows,
            cellPx = 4,
            levels = 8,
            localCal8 = true,
            holdSec = 0.050,
        }
    end

    if capped <= Renderer.TIER_BYTES.S then
        return Renderer.DATA_TIERS.S
    elseif capped <= Renderer.TIER_BYTES.M then
        return Renderer.DATA_TIERS.M
    elseif capped == Renderer.TIER_BYTES.L then
        return Renderer.DATA_TIERS.L
    elseif capped == Renderer.TIER_BYTES.XL then
        return Renderer.DATA_TIERS.XL
    end

    local cols = (capped <= 600) and 48 or ((capped <= 960) and 56 or 64)
    local cells = math.ceil(((capped + Protocol.LANE_OVERHEAD) * 8) / 6)
    local rows = math.max(6, math.min(32, math.ceil(cells / cols)))
    local cap = Protocol.MaxDataBlockBytes(cols, rows, 4, false)
    return {
        name = string.format("SUM(%dB)", cap),
        cols = cols,
        rows = rows,
        cellPx = 4,
        levels = 4,
        localCal8 = false,
        holdSec = (cap <= 300) and 0.065 or 0.050,
    }
end

local function frac(v)
    return v - floor(v + 0.5)
end

local function createSurface(parent, name)
    local f = CreateFrame("Frame", name, parent)
    f:SetFrameStrata("TOOLTIP")
    f:SetFrameLevel(10000)
    local bg = f:CreateTexture(nil, "BACKGROUND")
    bg:SetAllPoints(f)
    bg:SetColorTexture(0, 0, 0, 1)
    return {
        frame = f,
        bg = bg,
        cells = {},   -- 1-based reusable Texture pool
        painted = {}, -- 1-based packed color cache (r*65536 + g*256 + b)
        cols = 0,
        rows = 0,
        cellPx = 4,
        visible = false,
    }
end

local function ensureSurfaceGrid(surf, cols, rows, cellPx, anchorParent, offsetX, offsetY)
    local geomChanged = (surf.cols ~= cols or surf.rows ~= rows or surf.cellPx ~= cellPx)
    surf.cols = cols
    surf.rows = rows
    surf.cellPx = cellPx

    surf.frame:SetSize(cols * cellPx, rows * cellPx)
    surf.frame:ClearAllPoints()
    surf.frame:SetPoint("TOPLEFT", anchorParent, "TOPLEFT", offsetX, -offsetY)

    local needed = cols * rows
    if geomChanged then
        for idx = 1, needed do
            local tex = surf.cells[idx]
            if not tex then
                tex = surf.frame:CreateTexture(nil, "ARTWORK")
                if tex.SetSnapToPixelGrid then pcall(tex.SetSnapToPixelGrid, tex, true) end
                if tex.SetTexelSnappingBias then pcall(tex.SetTexelSnappingBias, tex, 0) end
                surf.cells[idx] = tex
            end
            local r = floor((idx - 1) / cols)
            local c = (idx - 1) % cols
            tex:ClearAllPoints()
            tex:SetSize(cellPx, cellPx)
            tex:SetPoint("TOPLEFT", surf.frame, "TOPLEFT", c * cellPx, -r * cellPx)
            tex:SetColorTexture(0, 0, 0, 1)
            tex:Show()
            surf.painted[idx] = 0
        end
        for idx = needed + 1, #surf.cells do
            if surf.cells[idx] then
                surf.cells[idx]:Hide()
            end
        end
    end
end

local function setSurfaceCellRGB(surf, col, row, r, g, b)
    local idx = row * surf.cols + col + 1
    local key = floor(r * 255 + 0.5) * 65536 + floor(g * 255 + 0.5) * 256 + floor(b * 255 + 0.5)
    if surf.painted[idx] == key then
        return
    end
    surf.painted[idx] = key
    local tex = surf.cells[idx]
    if tex then
        tex:SetColorTexture(r, g, b, 1)
    end
end

function Renderer.New(opts)
    opts = opts or {}
    local self = setmetatable({}, Renderer)
    self.beaconCellPx = opts.beaconCellPx or 4
    self.offsetX = opts.offsetX or 4
    self.offsetY = opts.offsetY or 4
    self.alignDx = 0
    self.alignDy = 0
    self.layoutGen = 0
    self.toggleBit = false

    -- Root 1:1 physical pixel frame
    local root = _G.WowBridgeRootFrame or CreateFrame("Frame", "WowBridgeRootFrame", UIParent)
    root:SetFrameStrata("TOOLTIP")
    root:SetFrameLevel(10000)
    if root.SetIgnoreParentScale then
        pcall(root.SetIgnoreParentScale, root, true)
    end
    self.root = root

    self.beacon = createSurface(root, "WowBridgeControlBeacon")
    self.fastLane = createSurface(root, "WowBridgeFastLane")
    self.dataLane = createSurface(root, "WowBridgeDataLane")
    self.fastLane.frame:Hide()
    self.dataLane.frame:Hide()

    self.fastSpec = nil -- active LaneDescriptor table or nil
    self.dataSpec = nil -- active LaneDescriptor table or nil
    self.auxSpec = nil  -- optional AUX_ROI LaneDescriptor table (e.g., WkGlyph panel)

    self:FitPixels()
    self:BuildBeacon()
    return self
end

function Renderer:GetAnchorFrame()
    return self.beacon.frame
end

function Renderer:PixelsPerUnit()
    if not GetPhysicalScreenSize then
        return 1.0
    end
    local _, h = GetPhysicalScreenSize()
    if not (h and h > 0 and self.root.GetEffectiveScale) then
        return 1.0
    end
    return self.root:GetEffectiveScale() * h / 768.0
end

function Renderer:AlignPixels()
    if not (self.root.GetLeft and self.root.GetTop) then
        return
    end
    local k = self:PixelsPerUnit()
    local l, t = self.root:GetLeft(), self.root:GetTop()
    if type(l) ~= "number" or type(t) ~= "number" then
        return
    end
    local ex, ey = frac(l * k), frac(t * k)
    if math.abs(ex) < 0.01 and math.abs(ey) < 0.01 then
        return
    end
    self.alignDx = self.alignDx - ex / k
    self.alignDy = self.alignDy - ey / k
    self.root:ClearAllPoints()
    self.root:SetPoint("TOPLEFT", UIParent, "TOPLEFT", self.offsetX + self.alignDx, -(self.offsetY + self.alignDy))
end

function Renderer:FitPixels()
    if GetPhysicalScreenSize and self.root.SetScale then
        local _, h = GetPhysicalScreenSize()
        if h and h > 0 then
            self.root:SetScale(768.0 / h)
        end
    end
    self.alignDx = 0
    self.alignDy = 0
    self.root:SetSize(Protocol.BEACON_COLS * self.beaconCellPx, Protocol.BEACON_ROWS * self.beaconCellPx)
    self.root:ClearAllPoints()
    self.root:SetPoint("TOPLEFT", UIParent, "TOPLEFT", self.offsetX, -self.offsetY)
end

function Renderer:BuildBeacon()
    ensureSurfaceGrid(
        self.beacon,
        Protocol.BEACON_COLS,
        Protocol.BEACON_ROWS,
        self.beaconCellPx,
        self.root,
        0,
        0
    )
    self.beacon.frame:Show()
    self.beacon.visible = true
    self:RenderBeaconChrome()
end

function Renderer:RenderBeaconChrome()
    local b = self.beacon
    local cMax = Protocol.BEACON_COLS - 1
    local rMax = Protocol.BEACON_ROWS - 1
    -- 4 corner finder anchors
    setSurfaceCellRGB(b, 0, 0, 1, 0, 1)          -- TL Magenta
    setSurfaceCellRGB(b, 1, 0, 0, 1, 1)          -- TL Cyan
    setSurfaceCellRGB(b, cMax - 1, 0, 1, 1, 0)   -- TR Yellow
    setSurfaceCellRGB(b, cMax, 0, 0, 0, 1)       -- TR Blue
    setSurfaceCellRGB(b, 0, rMax, 0, 1, 0)       -- BL Green
    setSurfaceCellRGB(b, 1, rMax, 1, 0, 0)       -- BL Red
    setSurfaceCellRGB(b, cMax - 1, rMax, 1, 1, 1)-- BR White
    setSurfaceCellRGB(b, cMax, rMax, 1, 0, 1)    -- BR Magenta
    -- Row 0 cols 2..5: 4-level gray ramp
    for i = 0, 3 do
        local v = LEVELS_4[i + 1]
        setSurfaceCellRGB(b, 2 + i, 0, v, v, v)
    end
    -- Row 3 cols 2..4: Primary RGB calibration patches for 3x3 ICC matrix inversion
    setSurfaceCellRGB(b, 2, rMax, 1, 0, 0)
    setSurfaceCellRGB(b, 3, rMax, 0, 1, 0)
    setSurfaceCellRGB(b, 4, rMax, 0, 0, 1)
end

function Renderer:GetActiveLanes()
    local lanes = {}
    if self.fastSpec then lanes[#lanes + 1] = self.fastSpec end
    if self.dataSpec then lanes[#lanes + 1] = self.dataSpec end
    if self.auxSpec  then lanes[#lanes + 1] = self.auxSpec  end
    return lanes
end

local function specsEqual(a, b)
    if a == nil and b == nil then return true end
    if a == nil or b == nil then return false end
    return a.cols == b.cols and a.rows == b.rows and a.cellPx == b.cellPx
        and a.levels == b.levels and a.localCal8 == b.localCal8
        and a.offsetX == b.offsetX and a.offsetY == b.offsetY
end

--- Configure (or hide when spec == nil) the dynamic FAST lane (Lane 0).
--- Automatically increments layoutGen for atomic zero-tear handoff.
function Renderer:ConfigureFastLane(cols, rows, cellPx)
    local newSpec = nil
    if cols and rows and cols > 0 and rows > 0 then
        cellPx = cellPx or self.beaconCellPx
        local beaconH = Protocol.BEACON_ROWS * self.beaconCellPx
        newSpec = {
            laneId = 0,
            laneType = Protocol.LANE_FAST,
            levels = 4,
            cellPx = cellPx,
            localCal8 = false,
            offsetX = 0,
            offsetY = beaconH + 4,
            cols = cols,
            rows = rows,
        }
    end
    if specsEqual(self.fastSpec, newSpec) then
        return false
    end
    self.fastLane.frame:Hide()
    self.fastSpec = newSpec
    self.layoutGen = (self.layoutGen + 1) % 256
    if newSpec then
        ensureSurfaceGrid(self.fastLane, newSpec.cols, newSpec.rows, newSpec.cellPx, self.root, newSpec.offsetX, newSpec.offsetY)
        self.fastLane.frame:Show()
        self.fastLane.visible = true
    else
        self.fastLane.visible = false
    end
    return true
end

function Renderer:ComputeDataOffsetX()
    local beaconW = Protocol.BEACON_COLS * self.beaconCellPx
    local fastW = self.fastSpec and (self.fastSpec.cols * self.fastSpec.cellPx) or 0
    return math.max(beaconW, fastW) + 4
end

--- Compute the lowest physical Y coordinate occupied by ControlBeacon + FAST + DATA
--- so an AUX_ROI canvas anchored at `(0, GetOpticalBottomY() + 4)` NEVER overlaps any lane.
function Renderer:GetOpticalBottomY()
    local bottom = Protocol.BEACON_ROWS * self.beaconCellPx
    if self.fastSpec then
        local fb = self.fastSpec.offsetY + self.fastSpec.rows * self.fastSpec.cellPx
        if fb > bottom then bottom = fb end
    end
    if self.dataSpec then
        local db = self.dataSpec.offsetY + self.dataSpec.rows * self.dataSpec.cellPx
        if db > bottom then bottom = db end
    end
    return bottom
end

--- Configure (or hide when tier == nil) the dynamic DATA lane (Lane 1).
function Renderer:ConfigureDataLane(tier)
    local newSpec = nil
    if tier then
        newSpec = {
            laneId = 1,
            laneType = Protocol.LANE_DATA,
            levels = tier.levels or 4,
            cellPx = tier.cellPx or self.beaconCellPx,
            localCal8 = tier.localCal8 or false,
            offsetX = self:ComputeDataOffsetX(),
            offsetY = 0,
            cols = tier.cols,
            rows = tier.rows,
        }
    end
    if specsEqual(self.dataSpec, newSpec) then
        return false
    end
    self.dataLane.frame:Hide()
    self.dataSpec = newSpec
    self.layoutGen = (self.layoutGen + 1) % 256
    if newSpec then
        ensureSurfaceGrid(self.dataLane, newSpec.cols, newSpec.rows, newSpec.cellPx, self.root, newSpec.offsetX, newSpec.offsetY)
        if newSpec.localCal8 then
            for i = 0, 7 do
                local v = LEVELS_8[i + 1]
                setSurfaceCellRGB(self.dataLane, i, 0, v, v, v)
            end
        end
        self.dataLane.frame:Show()
        self.dataLane.visible = true
    else
        self.dataLane.visible = false
    end
    return true
end

--- Declare (or clear) an optional AUX_ROI lane (e.g., WkGlyph panel below Control Beacon).
function Renderer:SetAuxRoi(enabled, offsetX, offsetY, widthPx, heightPx)
    local newSpec = nil
    if enabled and widthPx and heightPx and widthPx > 0 and heightPx > 0 then
        local unit = 8
        local cols = math.min(255, math.max(1, math.ceil(widthPx / unit)))
        local rows = math.min(255, math.max(1, math.ceil(heightPx / unit)))
        newSpec = {
            laneId = 2,
            laneType = Protocol.LANE_AUX_ROI,
            levels = 4,
            cellPx = unit,
            localCal8 = false,
            offsetX = offsetX or 0,
            offsetY = offsetY or (Protocol.BEACON_ROWS * self.beaconCellPx + 24),
            cols = cols,
            rows = rows,
        }
    end
    if specsEqual(self.auxSpec, newSpec) then
        return false
    end
    self.auxSpec = newSpec
    self.layoutGen = (self.layoutGen + 1) % 256
    return true
end

--- Render the 48-byte Control Beacon payload into the 65 data cells.
function Renderer:RenderControlBeacon(raw48)
    local rT, gT, bT = Protocol.BytesToLevelTriples(raw48, #BEACON_DATA_COORDS, 4)
    local b = self.beacon
    for i = 1, #BEACON_DATA_COORDS do
        local coord = BEACON_DATA_COORDS[i]
        setSurfaceCellRGB(b, coord[1], coord[2], LEVELS_4[rT[i] + 1], LEVELS_4[gT[i] + 1], LEVELS_4[bT[i] + 1])
    end
end

local function renderLaneBytes(surf, spec, rawBytes)
    if not spec or not surf.visible then
        return
    end
    local cols, rows, levels = spec.cols, spec.rows, spec.levels
    local skip = spec.localCal8 and 8 or 0
    local totalDataCells = cols * rows - skip
    local tbl = (levels == 8) and LEVELS_8 or LEVELS_4
    local rT, gT, bT = Protocol.BytesToLevelTriples(rawBytes, totalDataCells, levels)

    for i = 1, totalDataCells do
        local cellIdx = skip + i - 1
        local row = floor(cellIdx / cols)
        local col = cellIdx % cols
        setSurfaceCellRGB(surf, col, row, tbl[rT[i] + 1], tbl[gT[i] + 1], tbl[bT[i] + 1])
    end
end

function Renderer:RenderFastLaneBytes(rawBytes)
    renderLaneBytes(self.fastLane, self.fastSpec, rawBytes)
end

function Renderer:RenderDataLaneBytes(rawBytes)
    renderLaneBytes(self.dataLane, self.dataSpec, rawBytes)
end

function Renderer:SetVisible(visible)
    if visible then
        self.root:Show()
    else
        self.root:Hide()
    end
end

NS.Renderer = Renderer
return Renderer

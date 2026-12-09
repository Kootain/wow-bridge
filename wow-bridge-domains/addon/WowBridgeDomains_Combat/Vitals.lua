-- WowBridgeDomains_Combat: Capability `combat.vitals` (12.x Secret-piercing HP/Power + meta State).
-- Includes P0 player/target/focus HP & Mana + P1 secondary power, shapeshift form, pet status, and target name.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Vitals = {}
NS.Vitals = Vitals

-- Resolve secondary class resource power type (ComboPoints=4, SoulShards=7, HolyPower=9, Chi=12, ArcaneCharges=16).
local function detectSecondaryPowerType(Util)
    if not UnitClass then
        return -1
    end
    local ok, _, classFile = pcall(UnitClass, "player")
    if not ok or not classFile or Util.IsSecret(classFile) then
        return -1
    end
    local PT = Enum and Enum.PowerType or {}
    if classFile == "ROGUE" or classFile == "DRUID" then
        return PT.ComboPoints or 4
    elseif classFile == "WARLOCK" then
        return PT.SoulShards or 7
    elseif classFile == "PALADIN" then
        return PT.HolyPower or 9
    elseif classFile == "MONK" then
        return PT.Chi or 12
    end
    return -1
end

function Vitals.Mount(app)
    local Util = getUtil()
    local glyphMod = nil
    local secondaryPowerType = detectSecondaryPowerType(Util)

    local function bindRow(mod, rowIdx, tag, unit)
        mod:SetFieldText(rowIdx, 1, tag)
        local okHp, hp = pcall(UnitHealth, unit)
        local okHpM, hpM = pcall(UnitHealthMax, unit)
        local okPw, pw = pcall(UnitPower, unit)
        local okPwM, pwM = pcall(UnitPowerMax, unit)
        mod:SetFieldText(rowIdx, 2, (okHp and hp ~= nil) and hp or "")
        mod:SetFieldText(rowIdx, 3, (okHpM and hpM ~= nil) and hpM or "")
        mod:SetFieldText(rowIdx, 4, (okPw and pw ~= nil) and pw or "")
        mod:SetFieldText(rowIdx, 5, (okPwM and pwM ~= nil) and pwM or "")
    end

    local function refreshGlyph(mod)
        mod = mod or glyphMod
        if not mod then return end
        local rowIdx = 1
        bindRow(mod, rowIdx, "p", "player")
        if Util.SafeBool(UnitExists, "target") then
            rowIdx = rowIdx + 1
            bindRow(mod, rowIdx, "t", "target")
        end
        if Util.SafeBool(UnitExists, "focus") then
            rowIdx = rowIdx + 1
            bindRow(mod, rowIdx, "f", "focus")
        end
        mod:SetRowCount(rowIdx)
    end

    glyphMod = app:GlyphModule("dom_v", {
        kind = "rows",
        fields = { 2, 10, 10, 8, 8 },
        maxRows = 4, -- 3 units max (p/t/f) + 1 spare row so wb-glyph never flags cap-hit as incomplete
        onRebuild = refreshGlyph,
    })
    refreshGlyph(glyphMod)

    -- Positional array (10 elements; indices 1..5 backward-compatible):
    -- [flags_mask, power_type, player_hp_max, player_power_max, target_hp_max,
    --  shapeshift_form, secondary_power_type, secondary_power, secondary_power_max, target_name]
    app:State("vitals_meta", function()
        local powerType = 0
        if UnitPowerType then
            local ok, pt = pcall(UnitPowerType, "player")
            if ok and type(pt) == "number" and not Util.IsSecret(pt) then
                powerType = pt
            end
        end
        local targetExists = Util.SafeBool(UnitExists, "target")
        local petExists = Util.SafeBool(UnitExists, "pet")
        local flags = 0
        if Util.SafeBool(InCombatLockdown) then flags = flags + 1 end
        if Util.SafeBool(UnitIsDeadOrGhost, "player") then flags = flags + 2 end
        if targetExists then flags = flags + 4 end
        if targetExists and Util.SafeBool(UnitIsDeadOrGhost, "target") then flags = flags + 8 end
        if targetExists and Util.SafeBool(UnitCanAttack, "player", "target") then flags = flags + 16 end
        if Util.SafeBool(UnitExists, "focus") then flags = flags + 32 end
        if petExists then flags = flags + 64 end
        if petExists and Util.SafeBool(UnitIsDeadOrGhost, "pet") then flags = flags + 128 end

        local form = GetShapeshiftForm and Util.SafeNum(GetShapeshiftForm) or 0
        local secCur = -1
        local secMax = -1
        if secondaryPowerType >= 0 then
            local sm = Util.SafeNumOrNil(UnitPowerMax, "player", secondaryPowerType)
            if sm ~= nil and sm > 0 then
                secMax = sm
                local sc = Util.SafeNumOrNil(UnitPower, "player", secondaryPowerType)
                if sc ~= nil then
                    secCur = sc
                end
            end
        end
        local targetName = targetExists and string.sub(
            Util.SafeUnitName and Util.SafeUnitName("target") or Util.SafeStr(UnitName, "target"),
            1,
            48
        ) or ""

        return {
            flags,
            powerType,
            Util.SafeNum(UnitHealthMax, "player"),
            Util.SafeNum(UnitPowerMax, "player"),
            targetExists and Util.SafeNum(UnitHealthMax, "target") or 0,
            form,
            secondaryPowerType,
            secCur,
            secMax,
            targetName,
        }
    end)

    local evFrame = CreateFrame("Frame")
    local events = {
        "UNIT_HEALTH",
        "UNIT_MAXHEALTH",
        "UNIT_POWER_UPDATE",
        "UNIT_MAXPOWER",
        "UNIT_DISPLAYPOWER",
        "UPDATE_SHAPESHIFT_FORM",
        "UNIT_PET",
        "PLAYER_TARGET_CHANGED",
        "PLAYER_FOCUS_CHANGED",
        "PLAYER_REGEN_DISABLED",
        "PLAYER_REGEN_ENABLED",
        "PLAYER_DEAD",
        "PLAYER_ALIVE",
        "PLAYER_UNGHOST",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event, unit)
        if (event == "UNIT_HEALTH" or event == "UNIT_MAXHEALTH"
            or event == "UNIT_POWER_UPDATE" or event == "UNIT_MAXPOWER"
            or event == "UNIT_DISPLAYPOWER")
            and unit ~= "player" and unit ~= "target" and unit ~= "focus" then
            return
        end
        refreshGlyph(glyphMod)
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        if glyphMod and glyphMod.Unregister then
            pcall(glyphMod.Unregister, glyphMod)
        end
        glyphMod = nil
    end
end

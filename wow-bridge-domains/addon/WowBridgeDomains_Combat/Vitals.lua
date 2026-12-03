-- WowDomains_Combat: Capability `combat.vitals` (12.x Secret-piercing HP/Power + meta State).
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local Vitals = {}
NS.Vitals = Vitals

function Vitals.Mount(app)
    local Util = getUtil()
    local glyphMod = nil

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

    -- Positional array: [flags_mask, power_type, player_hp_max, player_power_max, target_hp_max] (~14B)
    app:State("vitals_meta", function()
        local powerType = 0
        if UnitPowerType then
            local ok, pt = pcall(UnitPowerType, "player")
            if ok and type(pt) == "number" and not Util.IsSecret(pt) then
                powerType = pt
            end
        end
        local targetExists = Util.SafeBool(UnitExists, "target")
        local flags = 0
        if Util.SafeBool(InCombatLockdown) then flags = flags + 1 end
        if Util.SafeBool(UnitIsDeadOrGhost, "player") then flags = flags + 2 end
        if targetExists then flags = flags + 4 end
        if targetExists and Util.SafeBool(UnitIsDeadOrGhost, "target") then flags = flags + 8 end
        if targetExists and Util.SafeBool(UnitCanAttack, "player", "target") then flags = flags + 16 end
        if Util.SafeBool(UnitExists, "focus") then flags = flags + 32 end
        return {
            flags,
            powerType,
            Util.SafeNum(UnitHealthMax, "player"),
            Util.SafeNum(UnitPowerMax, "player"),
            targetExists and Util.SafeNum(UnitHealthMax, "target") or 0,
        }
    end)

    local evFrame = CreateFrame("Frame")
    local events = {
        "UNIT_HEALTH",
        "UNIT_MAXHEALTH",
        "UNIT_POWER_UPDATE",
        "UNIT_MAXPOWER",
        "UNIT_DISPLAYPOWER",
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

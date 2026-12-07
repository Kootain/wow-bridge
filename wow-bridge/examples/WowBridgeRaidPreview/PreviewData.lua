-- Synthetic examples shared with offline renderers. No unit or combat API calls.
local _, Preview = ...

local helpful = {
    "真言术韧", "奥术智慧", "野性印记", "王者祝福",
    "力量祝福", "智慧祝福", "神圣之灵", "暗影防护",
    "防护恐惧结界", "恢复", "回春术", "愈合",
    "迅捷", "战斗怒吼", "寒冰护体", "法力护盾",
}
local harmful = {
    "破甲攻击", "暗言术痛", "腐蚀术", "割裂",
    "撕裂", "冰霜震击", "烈焰震击", "虚弱诅咒",
}
local casts = {
    "暗影箭", "烈焰风暴", "奥术爆炸", "寒冰箭",
    "治疗波", "闪电链", "烈焰震击", "精神鞭笞",
}

-- The sample names and filler contain only three-byte UTF-8 Han characters.
local suffix = "甲乙丙丁戊己庚辛壬癸子丑"
local function fullName(name)
    return name .. suffix:sub(1, 36 - #name)
end

function Preview.UnitId(index)
    if index <= 40 then return string.format("R%02d", index) end
    return Preview.EnemyId(index - 40)
end

function Preview.EnemyId(index)
    if index <= 4 then return string.format("B%02d", index) end
    return string.format("M%02d", index - 4)
end

function Preview.CalLine(m, adv, gapY, mode)
    local version = mode == "compact" and "03" or "02"
    return string.format("RP%s%d%02d%d 0123456789.:smhd", version, m, adv, gapY)
end

function Preview.AuraParts(unitId, slot)
    local ordinal = tonumber(unitId:sub(2))
    local buff = slot <= 16
    local index = buff and slot or slot - 16
    local names = buff and helpful or harmful
    local name = fullName(names[1 + (index + ordinal - 2) % #names])
    local stacks = 10 + (ordinal + index - 2) % 90
    local seconds = 100 + (ordinal * 7 + index * 11) % 900
    return name, string.format("%02d%03d s", stacks, seconds)
end

function Preview.AuraLine(unitId, slot)
    local name, detail = Preview.AuraParts(unitId, slot)
    return name .. detail
end

function Preview.CastLine(unitId, index)
    local spell = fullName(casts[1 + (index - 1) % #casts])
    local kind = index % 4 == 0 and "H" or "C"
    local interrupt = index % 3 == 0 and "N" or "Y"
    local tenths = 11 + (index * 7) % 24
    return string.format("|%sC|%s§%s§%s§%d.%d s§4.0 s§",
        unitId, spell, kind, interrupt, math.floor(tenths / 10), tenths % 10)
end

function Preview.Layout(m, adv, rowH, availableWidthPx)
    local idWidth = 3 * adv + 3 * m
    local fixedWidth = idWidth + 23 * m + 3 * m
    local wideWidth = fixedWidth + 24 * 19 * adv + 4
    local compact = availableWidthPx ~= nil and wideWidth > availableWidthPx
    local auraWidth = (compact and 12 or 19) * adv
    local innerW = fixedWidth + 24 * auraWidth
    local castY = rowH + 2 * m
    local castCols = compact and 8 or 10
    local bodyY = castY + math.ceil(20 / castCols) * (rowH + 2 * m)
    local unitStep = (compact and 10 or 5) * m
    return {
        width = innerW + 4, height = bodyY + 60 * unitStep + 2 * m + 4,
        m = m, innerW = innerW, idWidth = idWidth, slotStep = auraWidth + m,
        bodyY = bodyY, unitStep = unitStep, castY = castY, castStepY = rowH + 2 * m,
        castCols = castCols, mode = compact and "compact" or "wide", detailY = 5 * m,
    }
end

function Preview.AuraX(slot, layout)
    local groupGap = slot > 16 and 3 * layout.m or 0
    return layout.idWidth + (slot - 1) * layout.slotStep + groupGap
end

function Preview.UnitY(index, layout)
    local gap = index > 44 and 2 * layout.m or index > 40 and layout.m or 0
    return layout.bodyY + (index - 1) * layout.unitStep + gap
end

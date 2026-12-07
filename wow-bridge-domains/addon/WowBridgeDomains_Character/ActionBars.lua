-- WowBridgeDomains_Character: Capability `character.actionbars`
-- Out-of-combat action bar slot & physical keybinding mapper normalized to `wb-input` allowlist.
-- Shared foundation for both Coach HUD keybind hints and `combat.dispatch` execution.
local _, NS = ...
NS = NS or {}

local function getUtil()
    return _G.WowDomains and _G.WowDomains.Util
end

local ActionBars = {}
NS.ActionBars = ActionBars

-- Canonical `wb-input` physical key allowlist (mirrors `wb-input/src/validate.rs`)
local ALLOWED_KEYS = {
    ["1"] = "1", ["2"] = "2", ["3"] = "3", ["4"] = "4", ["5"] = "5",
    ["6"] = "6", ["7"] = "7", ["8"] = "8", ["9"] = "9", ["0"] = "0",
    ["q"] = "q", ["w"] = "w", ["e"] = "e", ["r"] = "r", ["t"] = "t",
    ["y"] = "y", ["u"] = "u", ["i"] = "i", ["o"] = "o", ["p"] = "p",
    ["a"] = "a", ["s"] = "s", ["d"] = "d", ["f"] = "f", ["g"] = "g",
    ["h"] = "h", ["j"] = "j", ["k"] = "k", ["l"] = "l",
    ["z"] = "z", ["x"] = "x", ["c"] = "c", ["v"] = "v", ["b"] = "b",
    ["n"] = "n", ["m"] = "m",
    ["f1"] = "f1", ["f2"] = "f2", ["f3"] = "f3", ["f4"] = "f4", ["f5"] = "f5",
    ["f6"] = "f6", ["f7"] = "f7", ["f8"] = "f8", ["f9"] = "f9",
    -- f10 intentionally omitted (reserved for emergency hardware Kill Switch)
    ["f11"] = "f11", ["f12"] = "f12",
    ["-"] = "-", ["minus"] = "-",
    ["="] = "=", ["equals"] = "=",
    ["["] = "[", ["]"] = "]", ["\\"] = "\\", [";"] = ";", ["'"] = "'",
    ["`"] = "`", ["grave"] = "`", ["tilde"] = "`",
    [","] = ",", ["."] = ".", ["/"] = "/",
    ["space"] = "space", ["tab"] = "tab",
    ["enter"] = "enter", ["return"] = "enter",
    ["escape"] = "escape", ["esc"] = "escape",
    ["backspace"] = "backspace",
    ["up"] = "up", ["down"] = "down", ["left"] = "left", ["right"] = "right",
    ["home"] = "home", ["end"] = "end",
    ["pageup"] = "pageup", ["pgup"] = "pageup",
    ["pagedown"] = "pagedown", ["pgdn"] = "pagedown",
    ["insert"] = "insert", ["ins"] = "insert",
    ["delete"] = "delete", ["del"] = "delete",
    ["num0"] = "num0", ["numpad0"] = "num0",
    ["num1"] = "num1", ["numpad1"] = "num1",
    ["num2"] = "num2", ["numpad2"] = "num2",
    ["num3"] = "num3", ["numpad3"] = "num3",
    ["num4"] = "num4", ["numpad4"] = "num4",
    ["num5"] = "num5", ["numpad5"] = "num5",
    ["num6"] = "num6", ["numpad6"] = "num6",
    ["num7"] = "num7", ["numpad7"] = "num7",
    ["num8"] = "num8", ["numpad8"] = "num8",
    ["num9"] = "num9", ["numpad9"] = "num9",
    ["num+"] = "num+", ["numpadplus"] = "num+",
    ["num-"] = "num-", ["numpadminus"] = "num-",
    ["num*"] = "num*", ["numpadmultiply"] = "num*",
    ["num/"] = "num/", ["numpaddivide"] = "num/",
    ["num."] = "num.", ["numpaddecimal"] = "num.",
}

local function normalizeBindingString(rawKey)
    if type(rawKey) ~= "string" or rawKey == "" then
        return nil
    end

    local hasShift, hasCtrl, hasAlt, hasMeta = false, false, false, false
    local rest = rawKey
    while true do
        local prefix, tail = rest:match("^(%a+)%-(.+)$")
        if not prefix then
            break
        end
        local p = string.upper(prefix)
        if p == "SHIFT" or p == "LSHIFT" or p == "RSHIFT" then
            hasShift = true
            rest = tail
        elseif p == "CTRL" or p == "LCTRL" or p == "RCTRL" then
            hasCtrl = true
            rest = tail
        elseif p == "ALT" or p == "LALT" or p == "RALT" then
            hasAlt = true
            rest = tail
        elseif p == "META" or p == "LMETA" or p == "RMETA" then
            hasMeta = true
            rest = tail
        else
            break
        end
    end

    local mods = {}
    if hasShift then mods[#mods + 1] = "shift" end
    if hasCtrl  then mods[#mods + 1] = "ctrl"  end
    if hasAlt   then mods[#mods + 1] = "alt"   end

    local lowerKey = string.lower(rest)
    local canonical = ALLOWED_KEYS[lowerKey]
    local dispatchable = true
    local rejectReason = nil

    if hasMeta then
        dispatchable = false
        rejectReason = "meta_modifier_unsupported"
    elseif lowerKey == "f10" then
        dispatchable = false
        rejectReason = "reserved_kill_switch"
        canonical = "f10"
    elseif lowerKey:match("^button%d+$") or lowerKey:match("^mousewheel") then
        dispatchable = false
        rejectReason = "mouse_binding_unsupported"
        canonical = lowerKey
    elseif not canonical then
        dispatchable = false
        rejectReason = "key_not_allowlisted"
        canonical = lowerKey
    elseif hasAlt and (canonical == "f4" or canonical == "tab" or canonical == "escape") then
        dispatchable = false
        rejectReason = "forbidden_os_shortcut"
    elseif hasCtrl and canonical == "escape" then
        dispatchable = false
        rejectReason = "forbidden_os_shortcut"
    elseif hasCtrl and hasAlt and canonical == "delete" then
        dispatchable = false
        rejectReason = "forbidden_os_shortcut"
    end

    local out = {
        raw = rawKey,
        key = canonical,
        modifiers = mods,
        dispatchable = dispatchable,
    }
    if rejectReason then
        out.reject_reason = rejectReason
    end
    return out
end

-- Map Blizzard action slot (1..180) to its binding command prefix and button index (1..12)
local function slotToBarCommand(slot)
    if slot >= 1 and slot <= 12 then
        return "ACTIONBUTTON", slot
    elseif slot >= 25 and slot <= 36 then
        return "MULTIACTIONBAR3BUTTON", slot - 24
    elseif slot >= 37 and slot <= 48 then
        return "MULTIACTIONBAR4BUTTON", slot - 36
    elseif slot >= 49 and slot <= 60 then
        return "MULTIACTIONBAR2BUTTON", slot - 48
    elseif slot >= 61 and slot <= 72 then
        return "MULTIACTIONBAR1BUTTON", slot - 60
    elseif slot >= 145 and slot <= 156 then
        return "MULTIACTIONBAR5BUTTON", slot - 144
    elseif slot >= 157 and slot <= 168 then
        return "MULTIACTIONBAR6BUTTON", slot - 156
    elseif slot >= 169 and slot <= 180 then
        return "MULTIACTIONBAR7BUTTON", slot - 168
    elseif slot >= 13 and slot <= 24 then
        return "ACTIONBUTTON_PAGE2", slot - 12
    elseif slot >= 73 and slot <= 120 then
        return "ACTIONBUTTON_STANCE", ((slot - 1) % 12) + 1
    end
    return "ACTIONSLOT", slot
end

local function collectBindingsForSlot(slot, barPrefix, btnIdx)
    if not GetBindingKey then
        return {}
    end
    local commands = {}
    if barPrefix == "ACTIONBUTTON"
        or barPrefix:match("^MULTIACTIONBAR%d+BUTTON$") then
        commands[#commands + 1] = barPrefix .. tostring(btnIdx)
    end
    -- Support popular action bar addons (Bartender4 / Dominos) if bound directly via CLICK
    commands[#commands + 1] = "CLICK BT4Button" .. tostring(slot) .. ":LeftButton"
    commands[#commands + 1] = "CLICK DominosActionButton" .. tostring(slot) .. ":LeftButton"

    local seen = {}
    local bindings = {}
    for c = 1, #commands do
        local ok, k1, k2 = pcall(GetBindingKey, commands[c])
        if ok then
            local keys = { k1, k2 }
            for j = 1, 2 do
                local raw = keys[j]
                if type(raw) == "string" and raw ~= "" and not seen[raw] then
                    seen[raw] = true
                    local norm = normalizeBindingString(raw)
                    if norm then
                        bindings[#bindings + 1] = norm
                    end
                end
            end
        end
    end
    return bindings
end

local function resolveSpellName(Util, spellId)
    if not spellId or spellId <= 0 then
        return ""
    end
    if C_Spell and C_Spell.GetSpellName then
        local n = Util.SafeStr(C_Spell.GetSpellName, spellId)
        if n ~= "" then return n end
    end
    if GetSpellInfo then
        local ok, n = pcall(GetSpellInfo, spellId)
        if ok and type(n) == "string" and not Util.IsSecret(n) then
            return n
        end
    end
    return ""
end

local function resolveItemName(Util, itemId)
    if not itemId or itemId <= 0 then
        return ""
    end
    if C_Item and C_Item.GetItemNameByID then
        local n = Util.SafeStr(C_Item.GetItemNameByID, itemId)
        if n ~= "" then return n end
    end
    if GetItemInfo then
        local ok, n = pcall(GetItemInfo, itemId)
        if ok and type(n) == "string" and not Util.IsSecret(n) then
            return n
        end
    end
    return ""
end

local function scanActionBars(Util)
    if not GetActionInfo then
        return {}
    end
    local slots = {}

    for slot = 1, 180 do
        local hasAct = (not HasAction) or Util.SafeBool(HasAction, slot)
        if hasAct then
            local ok, actionType, id, subType = pcall(GetActionInfo, slot)
            if ok and type(actionType) == "string" and actionType ~= "" then
                local barPrefix, btnIdx = slotToBarCommand(slot)
                local numId = tonumber(Util.SafeVal(id, nil))
                local safeSubType = Util.SafeVal(subType, nil)
                local kind = actionType
                if kind ~= "spell" and kind ~= "item" and kind ~= "macro" and kind ~= "equipmentset" then
                    kind = "other"
                end

                local name = ""
                local resolvedSpellId = nil
                local resolvedItemId = nil
                local macroBody = nil
                local hasStopcasting = false

                if kind == "spell" then
                    if numId and numId > 0 then
                        resolvedSpellId = numId
                        name = resolveSpellName(Util, numId)
                    end
                elseif kind == "item" then
                    if numId and numId > 0 then
                        resolvedItemId = numId
                        name = resolveItemName(Util, numId)
                    end
                elseif kind == "macro" then
                    -- Modern WoW / _forever_ returns ("macro", spellOrItemId, "spell"|"item") instead of macro index!
                    if safeSubType == "spell" and numId and numId > 0 then
                        resolvedSpellId = numId
                    elseif safeSubType == "item" and numId and numId > 0 then
                        resolvedItemId = numId
                    end

                    -- 1. Resolve macro index/name via GetActionText(slot) (works on modern WoW & _forever_)
                    local macroKey = nil
                    if GetActionText then
                        local okT, rawText = pcall(GetActionText, slot)
                        local actionText = okT and Util.SafeVal(rawText, nil) or nil
                        if type(actionText) == "string" and actionText ~= "" then
                            name = actionText
                            if GetMacroIndexByName then
                                local okIdx, mIdx = pcall(GetMacroIndexByName, actionText)
                                local safeIdx = okIdx and tonumber(Util.SafeVal(mIdx, 0)) or 0
                                if safeIdx > 0 then
                                    macroKey = safeIdx
                                end
                            end
                            if not macroKey then
                                macroKey = actionText
                            end
                        end
                    end

                    -- 2. Legacy client fallback: GetActionInfo("macro", macroIdx, nil) where id is 1..138
                    if not macroKey and (safeSubType == nil or safeSubType == "") and numId and numId >= 1 and numId <= 138 then
                        macroKey = numId
                    end

                    -- 3. Fallback when macro has blank/invisible name (e.g. single space) and spell/item ID is known:
                    -- scan global + per-character macros (1..138) matching resolvedSpellId (and texture if available)
                    if not macroKey and resolvedSpellId and GetMacroSpell and GetMacroInfo then
                        local slotTex = GetActionTexture and Util.SafeVal(select(2, pcall(GetActionTexture, slot)), nil) or nil
                        local bestIdx = nil
                        for mIdx = 1, 138 do
                            local okM, _, mTex = pcall(GetMacroInfo, mIdx)
                            if okM and mTex ~= nil then
                                local okS, s1, _, s3 = pcall(GetMacroSpell, mIdx)
                                if okS then
                                    local sid = tonumber(Util.SafeVal(s1, nil)) or tonumber(Util.SafeVal(s3, nil))
                                    if sid == resolvedSpellId then
                                        bestIdx = mIdx
                                        if slotTex ~= nil and Util.SafeVal(mTex, nil) == slotTex then
                                            break
                                        end
                                    end
                                end
                            end
                        end
                        if bestIdx then
                            macroKey = bestIdx
                        end
                    end

                    if macroKey and GetMacroInfo then
                        local okM, mName, _, mBody = pcall(GetMacroInfo, macroKey)
                        if okM then
                            local safeName = tostring(Util.SafeVal(mName, ""))
                            if safeName ~= "" then
                                name = safeName
                            end
                            local bodyStr = Util.SafeVal(mBody, nil)
                            if type(bodyStr) == "string" then
                                macroBody = bodyStr
                                if string.lower(bodyStr):find("/stopcasting", 1, true) ~= nil then
                                    hasStopcasting = true
                                end
                            end
                        end
                    end
                    if not resolvedSpellId and macroKey and GetMacroSpell then
                        local okS, s1, _, s3 = pcall(GetMacroSpell, macroKey)
                        if okS then
                            -- Modern WoW returns spellID directly; legacy returns (name, rank, spellID)
                            local sid = tonumber(Util.SafeVal(s1, nil)) or tonumber(Util.SafeVal(s3, nil))
                            if sid and sid > 0 then
                                resolvedSpellId = sid
                            end
                        end
                    end
                    if not resolvedItemId and macroKey and GetMacroItem then
                        local okI, _, itemLink = pcall(GetMacroItem, macroKey)
                        if okI and type(itemLink) == "string" and not Util.IsSecret(itemLink) then
                            local iid = tonumber(itemLink:match("item:(%d+)"))
                            if iid and iid > 0 then
                                resolvedItemId = iid
                            end
                        end
                    end
                    -- Fallback: detect `/use 13` or `/use 14` (equipped trinket/weapon slot)
                    if not resolvedItemId and macroBody and GetInventoryItemID then
                        local useSlot = tonumber(string.lower(macroBody):match("/use%s+(%d+)"))
                        if useSlot and useSlot >= 1 and useSlot <= 19 then
                            local okEq, eqId = pcall(GetInventoryItemID, "player", useSlot)
                            local iid = okEq and tonumber(Util.SafeVal(eqId, 0)) or 0
                            if iid > 0 then
                                resolvedItemId = iid
                            end
                        end
                    end
                    -- Ensure readable display name even when macro was named with spaces or blank
                    if (name == "" or name:match("^%s+$")) and resolvedSpellId then
                        name = resolveSpellName(Util, resolvedSpellId)
                    elseif (name == "" or name:match("^%s+$")) and resolvedItemId then
                        name = resolveItemName(Util, resolvedItemId)
                    end
                elseif kind == "equipmentset" then
                    name = tostring(Util.SafeVal(id, ""))
                end

                local entry = {
                    slot = slot,
                    kind = kind,
                    name = name,
                    has_stopcasting = hasStopcasting,
                    bindings = collectBindingsForSlot(slot, barPrefix, btnIdx),
                    page_or_bar = barPrefix,
                }
                if numId then
                    entry.id = numId
                end
                if resolvedSpellId then
                    entry.resolved_spell_id = resolvedSpellId
                end
                if resolvedItemId then
                    entry.resolved_item_id = resolvedItemId
                end
                if macroBody then
                    entry.macro_body = macroBody
                end
                slots[#slots + 1] = entry
            end
        end
    end

    return slots
end

function ActionBars.Mount(app)
    local Util = getUtil()
    local cachedSlots = nil
    local revision = 0

    local emitChanged = Util.Debounce(0.25, function(reason)
        revision = revision + 1
        if not Util.SafeBool(InCombatLockdown) then
            cachedSlots = scanActionBars(Util)
        end
        app:Emit("actionbars.changed", {
            reason = reason or "changed",
            revision = revision,
        })
    end)

    app:HandleQuery("actionbars.snapshot", function()
        if Util.SafeBool(InCombatLockdown) then
            if cachedSlots then
                return { revision = revision, slots = cachedSlots }
            end
            return { error = "in combat lockdown" }, "BUSY"
        end
        local slots = scanActionBars(Util)
        cachedSlots = slots
        return {
            revision = revision,
            slots = slots,
        }
    end)

    if not Util.SafeBool(InCombatLockdown) then
        pcall(function()
            cachedSlots = scanActionBars(Util)
        end)
    end

    local evFrame = CreateFrame("Frame")
    local events = {
        "ACTIONBAR_SLOT_CHANGED",
        "UPDATE_BINDINGS",
        "UPDATE_MACROS",
        "ACTIONBAR_PAGE_CHANGED",
        "PLAYER_EQUIPMENT_CHANGED",
    }
    for i = 1, #events do
        pcall(evFrame.RegisterEvent, evFrame, events[i])
    end
    evFrame:SetScript("OnEvent", function(_, event)
        emitChanged(event)
    end)

    return function()
        evFrame:UnregisterAllEvents()
        evFrame:SetScript("OnEvent", nil)
        cachedSlots = nil
    end
end

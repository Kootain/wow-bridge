-- Declarative apps for live verification.
if not _G.WowDomains then
    return
end

-- Default capability bundle for live verification.
WowDomains.RegisterApp({
    id = "demo.phase1",
    name = "Phase 1 全能力验证",
    version = "0.1.0",
    description = "激活 Combat / World / Inventory 和拍卖行读取能力用于实机联调",
    defaultEnabled = true,
    deps = {
        "combat.vitals",
        "combat.auras",
        "combat.casting",
        "combat.cooldowns",
        "combat.events",
        "combat.log",
        "combat.meter",
        "world.zone",
        "world.nav",
        "inventory.summary",
        "inventory.items",
        "inventory.loot",
        "inventory.actions",
        "auction.read",
    },
    getStatus = function()
        return "一期验证就绪"
    end,
})

-- 2. Intentional missing-dependency app to verify MISSING_DEPS reporting (mail domain is not installed)
WowDomains.RegisterApp({
    id = "demo.missing_mail",
    name = "缺失依赖测试 (Mail)",
    version = "0.1.0",
    description = "用于验证未启用 WowDomains_Mail 时的 MISSING_DEPS 提示",
    defaultEnabled = false,
    deps = {
        "mail.read",
    },
})

WowDomains.RegisterApp({
    id = "demo.auction.read",
    name = "拍卖行读取验证",
    version = "0.1.0",
    description = "查看拍卖行状态、全量快照、盯盘与挂单清单",
    defaultEnabled = false,
    deps = { "auction.read" },
})

WowDomains.RegisterApp({
    id = "demo.auction.trade",
    name = "拍卖行交易验证",
    version = "0.1.0",
    description = "验证拍卖行购买、上架、撤单与挂单对账",
    defaultEnabled = false,
    deps = { "auction.read", "auction.trade" },
})

WowDomains.RegisterApp({
    id = "demo.raid",
    name = "团本底座验证",
    version = "0.1.0",
    description = "验证 combat.boss / combat.log / combat.events / combat.meter / social.group 与 world.zone",
    defaultEnabled = false,
    deps = {
        "combat.vitals",
        "combat.auras",
        "combat.casting",
        "combat.cooldowns",
        "combat.events",
        "combat.log",
        "combat.meter",
        "combat.boss",
        "social.group",
        "world.zone",
    },
    getStatus = function()
        return "团本底座验证就绪"
    end,
})

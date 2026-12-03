# `wow-bridge-domains` 游戏领域能力中间层架构设计

> **状态**：架构设计（v1.2，单例 Rust 守护进程与双层 IPC）  
> **定位**：位于 **Layer 1 `wow-bridge` 纯传输微内核** 与 **Layer 3 终端业务应用** 之间的**独立游戏领域能力中间层（Game Domain Layer）**。按《魔兽世界》游戏领域收敛标准的**数据采集（Read）**与**原子操作（Write）**，让 90% 的终端应用实现 **0 行业务 Lua 开发**。

---

## 1. 设计理念与三层边界

### 1.1 为什么独立为 `wow-bridge-domains`

1. **物理彻底解耦**：`wow-bridge` 仓库永远只维护 Layer 1 纯传输微内核（0% 游戏语义、跨版本稳定）；`wow-bridge-domains` 作为独立项目随暴雪游戏版本（12.x / 13.0）演进，两者独立发版、严格单向依赖。
2. **绝大多数终端应用不应该自己写 WoW Addon**：拍卖行扫货/上下架、邮箱收发、背包整理、制造订单、血量/光环监控等游戏内操作高度标准化；真正有差异化的是外部应用里的价格模型、策略引擎、数据库、AI 与桌面 UI。
3. **收口暴雪 API 复杂性**：把 WoW 12.x 的 Secret Value 穿透（含 `GlyphModule` 排版与 `onRebuild` 自愈）、拍卖行异步限流拼装、两阶段硬件点击确认、战斗锁定保护全部消化在 Layer 2 内部，对 Layer 3 完全透明。
4. **双层按需启停，零空闲浪费**：
   - **安装/加载层（WoW 插件组）**：每个 Domain 是独立子插件（`WowBridgeDomains_<Domain>`），玩家可在游戏原生的「插件列表」里按需勾选启用/禁用；
   - **运行层（统一总控）**：已加载的 Domain 内部拆分为 `Capability` 切片，按应用开关做引用计数热启停，无需 `/reload`，零空闲流量、零空闲像素占位。

### 1.2 三层架构与硬性红线

```mermaid
flowchart TB
    L3["Layer 3: 终端应用 & 外部生态<br/>(拍卖行套利 / 地精制造 / 战斗 HUD / 采集统计 / 桌面 Overlay)<br/>承载全部业务策略、编排状态机、数据库与 UI；绝大多数 0 行业务 Lua"]
    L2["Layer 2: wow-bridge-domains 游戏领域能力层（独立项目）<br/>WoW 插件组 + Rust 域引擎 + Python 领域 SDK<br/>内置统一插件控制面（App 注册 / 生命周期启停 / Capability 引用计数）"]
    L1["Layer 1: wow-bridge 纯传输微内核（独立项目，永远 0% 游戏语义）<br/>Color-Block 总线 + Glyph Canvas + 安全上行 + Localhost IPC"]

    L3 -->|"通过高层 IPC 消费领域能力与应用控制面"| L2
    L3 -.->|"同连接使用低层协议或沿用现有 CLI"| L1
    L2 -->|"使用公开原语和通用 DaemonExtension"| L1
```

**四条不可突破的架构红线**：
1. **严格单向依赖**：`wow-bridge-domains` 依赖 `wow-bridge`；**`wow-bridge`（`addon/WowBridge/`、`daemon/`、`sdk/python`）永远不得反向依赖 `wow-bridge-domains`**。
2. **Layer 1 保持业务无关**。`wb-daemon` 提供通用 `DaemonExtension` 插槽与 `Ext` 通道。扩展回调只做非阻塞处理，通过运行时动作提交本地 RPC。游戏领域协议、解码和仲裁位于 `wd-core`。
3. **只做事实与原子能力，绝不包含业务策略**：提供 `auction.trade.buy_commodity(item_id, qty, max_unit_price)`、`combat.auras.has_player_buff("奥术智慧")`，绝不包含“压价 1 铜逻辑”、“循环扫 50 个热门材料”或“职业输出循环”。
4. **插件做薄，应用做厚**：Lua 侧只做事实采集、参数/护栏校验、原子执行与事件桥接；重试对账、历史库、策略编排全部留在 Layer 3。

### 1.3 单例进程与双层 IPC

`wow-domains-daemon.exe` 在同一进程运行 `wb-daemon` 和 `WowDomainsExtension`，复用 Layer 1 的 `SingleInstanceLock`、托盘和 `%LOCALAPPDATA%\wow-bridge\daemon.json`，默认监听 `127.0.0.1:19730`。原有 `wow-bridge-daemon.exe` 与新进程共享单例锁。现有 CLI 和低层客户端继续使用发现文件与原有低层协议。

```mermaid
flowchart LR
    WoW["WoW 插件<br/>State / Event / Stream / Glyph"]
    subgraph Daemon["wow-domains-daemon.exe"]
        L1["wb-daemon<br/>光学捕获 / 上行 / IPC Hub"]
        L2["wd-core<br/>域状态 / 查询缓存 / 写锁 / 客户端追踪"]
        L1 -->|"进程内推送已解帧数据"| L2
        L2 -->|"本地 RPC，client_id = 0"| L1
    end
    Client["SDK / Overlay / CLI"]
    WoW <-->|"现有光学线协议与上行"| L1
    Client <-->|"同一 TCP 连接承载低层消息与 Ext"| L1
```

- WoW 插件继续使用既有 Plan A 位置数组和位掩码、Plan B 注册表流以及 Glyph 表格。`wd-core` 合并这些输入，维护带 `epoch_id` 与 `rev` 的域状态。客户端通过 `domain.subscribe` 获取 `domain.snapshot`，再应用 `domain.delta` 和其中的 `removed`。`/reload` 切换 epoch 后重新对齐全量快照。离散事件经 `domain.event` 有序推送。
- `domain.get` 读取内存状态或发起慢查询。守护进程按域、方法和参数维护共享 TTL 缓存并合并相同的并发请求。注册表变化、库存事件、成功写操作及 epoch 切换按对应范围使缓存失效。
- `domain.action` 由守护进程检查依赖并进入全局 FIFO 写队列。`domain.session` 管理客户端角色、游戏内 App 绑定和 Interactive 租约。低层客户端仍可使用既有 Query、Call、CallStream、按键与控制命令。

具体帧格式、请求和推送字段见重构规格第 5 节与交接文档第 4 节。 [Rust 守护进程重构规格](RUST_DAEMON_REFACTOR_SPEC.md) · [WP-3 交接契约](RUST_DAEMON_REFACTOR_PROGRESS.md)

---

## 2. 统一插件总控与插件组加载模型

### 2.1 WoW 插件组机制（每个 Domain 独立可开关）

`addon/` 目录采用经典 WoW **插件组（Addon Group）** 模式——每个子目录拥有独立的 `.toc` 文件，部署到 `Interface\AddOns\` 后，玩家在游戏自带的插件管理界面里可以对每个域独立勾选启用或禁用：

- **`WowBridgeDomains_Core`**（必需核心插件，`## Dependencies: WowBridge`）：
  - 提供全局注册中心 `_G.WowDomains`、`DomainRegistry`（接收各域子插件自注册）、`AppManager`（应用生命周期与引用计数）、统一总控面板（`/wd` + 小地图 `AddOnCompartment`）以及 `domain.core` 命名空间。
- **`WowBridgeDomains_<Domain>`**（独立域插件，`## Dependencies: WowBridge, WowBridgeDomains_Core`）：
  - 例如 `WowBridgeDomains_Auction`、`WowBridgeDomains_Inventory`、`WowBridgeDomains_Combat` 等；
  - 启动时调用 `WowDomains.RegisterDomain("auction", { version = 1, capabilities = { ... } })` 向核心自注册；
  - 若玩家在游戏插件列表里禁用了 `WowBridgeDomains_Auction`，该域压根不加载进内存，0 RAM / 0 CPU。
- **下游业务应用插件（Layer 3）的依赖声明**：
  - `.toc` 只需声明 `## Dependencies: WowBridge, WowBridgeDomains_Core`（不需要硬依赖各个域插件），通过 `WowDomains.RegisterApp({ deps = { ... } })` 声明逻辑依赖；
  - 当某个业务插件所依赖的 Domain 子插件未在游戏里勾选启用时，`AppManager` 自动将其状态标为 **`MISSING_DEPS`**（明确提示缺少哪个 `WowBridgeDomains_<Domain>` 插件），不会报错崩溃，并在游戏控制面与外部 Overlay 中清晰展示。

### 2.2 统一应用注册协议（`_G.WowDomains.RegisterApp`）

所有接入 `wow-bridge-domains` 的业务插件（无论是纯声明式 0 业务 Lua 的外部应用壳，还是含少量游戏内定制逻辑的混合插件）均实现同一套标准声明与生命周期接口，由 `WowBridgeDomains_Core` 统一展示与启停：

```lua
-- 形态 A：纯声明式应用（0 行业务 Lua，仅声明依赖的 Domain + Capability）
WowDomains.RegisterApp({
    id = "ah-sniper",
    name = "拍卖行套利助手",
    version = "1.0.0",
    description = "外部拍卖行扫盘、压价监控与一键补货",
    defaultEnabled = false,
    deps = {
        "auction.read",
        "auction.trade",
        "inventory.items",
        "mail.read",
    },
})

-- 形态 B：混合型应用插件（包含游戏内专属按钮/辅助逻辑，实现标准生命周期钩子）
WowDomains.RegisterApp({
    id = "my-raid-helper",
    name = "团本战术助手",
    version = "1.0.0",
    defaultEnabled = false,
    deps = {
        "combat.vitals",
        "combat.auras",
        "combat.events",
        "world.zone",
    },
    -- 可选：插件注册完成时回调（仅执行一次，适合初始化配置/静态句柄）
    onMount = function(ctx) end,
    -- 可选：应用开启时回调（在所有 deps 激活就绪后触发，无需 /reload）
    onStart = function(ctx) end,
    -- 可选：应用停止时回调（清理自定义定时器、事件帧或专属 Topic，无需 /reload）
    onStop = function(ctx) end,
    -- 可选：向统一控制面返回当前业务状态摘要（如 "监控中" / "已暂停"）
    getStatus = function() return "监控中" end,
})
```

**工程健壮性保障**：
- **错误隔离**：`onMount` / `onStart` / `onStop` / `getStatus` 全部由 `AppManager` 用 `pcall` 包裹执行，单个插件异常不会拖垮总控或其他插件。
- **无需 `/reload` 热启停**：切换应用开关时，实时更新依赖的 Capability 引用计数、触发 `onStart`/`onStop`，并按需调用 `WowBridge.App` 注册或 `Unregister()` 回收全部 `State` / `GlyphModule` / 带宽槽位。
- **战斗锁定保护（`InCombatLockdown()`）**：若在战斗中停用/启用涉及受保护框架或 `GlyphModule` 布局变更的插件，逻辑上立刻标记状态为 `PENDING_STOP` / `PENDING_START`（非受保护事件立即止发），并在 `PLAYER_REGEN_ENABLED` 脱战瞬间自动完成底层帧回收/挂载。
- **零空闲事件挂钩**：每个 `Capability` 独立维护自己的 WoW 事件帧；当引用计数为 `0` 时直接 `UnregisterAllEvents()`，做到真正的 0 事件回调 CPU 开销。

### 2.3 统一激活链路与两态状态机（一期不做门控）

一期架构刻意保持极简，**不做复杂的 UI/场景自动门控逻辑**，完全以**应用插件开关**作为唯一激活驱动源：

```text
游戏内统一控制面点击开关 ──┐
斜杠命令 (/wd start/stop) ─┼─▶ AppManager (ON / OFF) ─▶ Capability RefCount ─▶ Domain 挂载/卸载
外部应用发指令唤起对应 App ─┘   (无 /reload 热切换)       (0 ↔ >=1)             (WowBridge.App / Unregister)
```

1. **所有控制收口到 App 开关**：
   - 外部应用不直接操作底层 `Domain + Capability` 注册，而是通过 `domain.core` 发起 `app.start(app_id)` / `app.stop(app_id)` 唤起或停止自己对应的应用插件，由插件走统一的生命周期与依赖激活流程。
2. **两态引用计数模型**：
   - `INACTIVE`（`RefCount == 0`）：未监听 WoW 事件、未占 `FAST` 槽、未画 `GlyphModule`、未占 `dataTier` 预算。
   - `ACTIVE`（`RefCount > 0`）：向 `wow-bridge` 挂载对应能力；多应用同时依赖同一 Capability 时只采集一份、只传一份。
3. **Domain 级命名空间与按需重建**：
   - 命名空间分段约定：Layer 2 官方领域层统一保留 `domain.<name>` 前缀（如 `domain.core`、`domain.auction`、`domain.combat`）；Layer 3 自定义业务插件若需注册专属原语，建议使用 `app.<name>` 或 `<author>.<plugin>`，与领域层天然隔离防冲突。
   - 当某 Domain 下活跃 Capability 集合发生变化时：
     - 若活跃数归零 → 调用 `handle:Unregister()` 彻底释放色块带宽、队列、状态槽与字形模块；
     - 若活跃数变化但 `> 0` → 原子重建该 Domain 的 `WowBridge.App("domain.<domain>", { dataTier = computedTier })` 并仅挂载当前活跃 Capabilities。
   - **重型域临时升档**：利用 `wow-bridge` 运行期热更新 `dataTier` 的能力，`domain.auction` 启用读取时使用 `"L"`，批量扫盘期间临时升为 `"XL"`，传输完成后恢复基础档位。

### 2.4 统一控制面与状态可观测（僵尸状态务实闭环）

- **游戏内控制面（`WowBridgeDomains_Core/ControlPanel.lua`）**：
  - 入口：`/wd` 斜杠命令 + WoW 原生小地图旁 `AddOnCompartmentFrame`（插件收纳按钮）一键呼出统一总控窗口。
  - 展示内容：已加载的 Domain 插件列表、已注册 App 列表、当前状态（`RUNNING` / `STOPPED` / `MISSING_DEPS` / `PENDING_COMBAT` / `ERROR`）、插件自定义摘要（`getStatus`）、依赖的 Capabilities、单键启停开关，以及全局急停按钮（一键停止所有 App）。
- **桌面 Domain Inspector**。`Core` 页读取守护进程推送的 `core.hub`、`core.external_clients` 和 `core.write_lock`，展示游戏内 App 与活跃能力、连接与绑定、持锁客户端、等待队列和 Interactive 租约计数。
- **外部客户端生命周期**。守护进程在 TCP 断连时清理域订阅、写锁等待和 Interactive 租约。客户端可通过 `domain.session` 将一个或多个游戏内 App 绑定到连接。断连的客户端为该绑定开启了 `auto_stop_on_disconnect`，且已无其他客户端绑定该 App 时，守护进程发起 `app.stop`。

---

## 3. Domain & Capability 详细规格清单

> **分层阅读说明**：下表中的「底层原语」与「实现要点」描述的是 **Layer 2（`wow-bridge-domains`）内部如何基于 Layer 1 原语实现**；Layer 3 通过 Python SDK 的强类型对象与方法消费领域数据。现有拍卖行流式方法由 SDK 在同一连接上使用低层原语。
>
> **原语速查约定**：
> - `State`：高频最新快照（`FAST` 通道，中途接入可读，严禁放抖动时间戳）；**所有固定结构 `State` 线上统一采用「位置数组 + Bitmask 位掩码」紧凑编码**，消除英文 Key 开销，由 `wd-core` 还原为域状态，Python SDK 将具名字段映射为 `dataclass`
> - `Event`：可靠离散事件（带递增 `seq` 与 `lost` 丢包计数）
> - `Stream(ordered|latest)`：大流量分包压缩流（亦用于承载低频变长元数据如 `domain.core.registry`，配合 2s 保活重推不占 `FAST` 面积）
> - `Query` / `Call` / `CallStream`：双向 RPC（需 `Interactive` 模式，写操作必须走 `Call`）
> - `GlyphModule(rows|aura)`：WoW 12.x Secret Value 字形画布穿透（三态完整性 `complete`）

---

### Domain 0：`domain.core`（总控底座与全局 UI 感知域）

- **对应插件**：`WowBridgeDomains_Core`（必需） | **Python 目录**：`core/`
- **定位**：唯一常驻极轻命名空间，负责插件总控注册表、外部应用唤起入口、已加载 Domain 清单与全局交互窗口感知。
- **推荐 `dataTier`**：`"S"`（常驻，负载极小）。

#### Capability：`core.registry`（`core/registry.py` — 内置常驻）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点（WoW API / 机制） |
|---|---|---|---|---|
| **Read** | `hub` | `State` | 位置数组 `[schema_ver, character, realm, flags_mask]`（~18B，bit 0=`combat`，bit 1..8=8 个 UI 开关） | 监听各核心窗口 `*_SHOW` / `*_CLOSED` 事件更新缓存数组（零帧开销、极省 `FAST` 面积） |
| **Read** | `registry` | `Stream(latest)` | `{ d: loaded_domains, c: grouped_active_caps, a: { [id] = state_enum_int } }` | 低频变长注册表走 `DATA` 通道 `Stream(mode="latest")`：变更即推 + 每 2s 保活，守护进程将注册表与 `hub` 合并为 `HubState` 并推送 |
| **Read** | `app.changed` | `Event` | `{ app_id, from, to, reason, error? }` | App 状态发生启停/异常变更时触发 |
| **Read** | `apps.list` | `Query` | 返回所有已注册 App 详情（`id`, `name`, `version`, `state`, `deps`, `missing_deps`, `custom_status`） | 外部应用或 Overlay 初始化时一次拉全量元信息 |
| **Read** | `domains.catalog` | `Query` | 返回当前已加载的 Domain 插件列表、版本号及支持的 Capability 清单 | 供外部 SDK 做版本与能力兼容性校验 |
| **Write** | `app.start` | `Call` | 入参 `{ app_id }` → 返回 `{ state, active_caps, missing_deps? }` | 唤起指定应用插件（走与控制面点击完全一致的 `AppManager:Start` 路径，不需硬件点击；缺域插件时返回 `REJECTED`） |
| **Write** | `app.stop` | `Call` | 入参 `{ app_id }` → 返回 `{ state }` | 停止指定应用插件（引用计数归零自动卸载对应 Capability） |
| **Write** | `app.stop_all` | `Call` | 入参 `{}` → 返回 `{ stopped: [id] }` | 一键停止所有活跃应用，释放所有业务域通道与画布 |

---

### Domain 1：`domain.auction`（拍卖行域 — 经济读写标杆）

- **对应插件**：`WowBridgeDomains_Auction` | **Python 目录**：`auction/`
- **定位**：完整收敛拍卖行数据采集、盘口查询、挂单管理与交易执行。
- **带宽**：读取使用 `"L"`，市场快照和分页浏览临时使用 `"XL"`。单独启用交易使用 `"S"`。
- 全量快照、盯盘和交易的具体协议见 [拍卖行详细设计](AUCTION_DESIGN.md)。

#### Capability 1.1：`auction.read`（`auction/read.py` — 只读查询与盘口扫描）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点（WoW API / 机制） |
|---|---|---|---|---|
| **Read** | `status` | `State` | `{ open: bool, busy: bool, throttled: bool, owned_count: int }` | 监听 `AUCTION_HOUSE_SHOW/CLOSED`、`AUCTION_HOUSE_THROTTLED_SYSTEM_READY` |
| **Read** | `sold` | `Event` | `{ item_name, item_id?, quantity?, total_copper? }` | 解析拍卖行售出通知中的 `ERR_AUCTION_SOLD_S` |
| **Read** | `outbid` | `Event` | `{ auction_id?, item_name }` | 监听竞拍被超/流拍相关事件 |
| **Read** | `scan.commodity` | `CallStream` | 入参 `{ item_id, max_tiers?: int }` → 返回 `{ item_id, total_qty, tiers: [{ unit_price, qty }] }` | 封装 `C_AuctionHouse.SendSearchQuery` + 异步等待 `COMMODITY_SEARCH_RESULTS_UPDATED` 后单批 `Finish` 回传（见注 1） |
| **Read** | `scan.item` | `CallStream` | 入参 `{ item_id, item_level?, item_suffix?, battle_pet_species_id? }` → 分批 `Yield` `{ listings: [{ auction_id, buyout, bid, qty, time_left, ilvl, bonus_ids }] }` | 封装 `C_AuctionHouse.SendSearchQuery(itemKey, ...)` + `ITEM_SEARCH_RESULTS_UPDATED` + 翻页限流等待 |
| **Read** | `scan.browse` | `CallStream` | 入参 `{ search_text?, filters?, category?, max_pages? }` → 按页 `Yield` `{ page, results: [{ item_key, min_price, total_qty }] }` → `Finish({ total_rows })` | 封装 `C_AuctionHouse.SendBrowseQuery` + `RequestMoreBrowseResults` + `AUCTION_HOUSE_BROWSE_RESULTS_UPDATED`，扫盘期间自动升 `XL` 档 |
| **Read** | `owned.list` | `CallStream` | 入参 `{}` → 回传 `{ auctions: [{ auction_id, item_key, qty, buyout, bid, time_left, status }] }` | 封装 `C_AuctionHouse.QueryOwnedAuctions` + `OWNED_AUCTIONS_UPDATED`，用于压价检查与交易对账 |
| **Read** | `bids.list` | `CallStream` | 入参 `{}` → 回传当前竞拍中列表 | 封装 `C_AuctionHouse.QueryBids` + `BIDS_UPDATED` |

> **注 1（异步查询原语选型）**：`wow-bridge` 的 `HandleQuery` 为同步返回，而暴雪拍卖行查询均需向服务器发请求后等待异步事件回包。因此凡是需要发包等服务器响应的查询，统一采用 **`HandleStreamCall`（`CallStream`）** 实现（单次查询只需 `Finish(result)` 即可），避免阻塞游戏主线程；本地已缓存立即可读的数据才用 `HandleQuery`。

#### Capability 1.2：`auction.trade`（`auction/trade.py` — 标准原子交易操作）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点与安全护栏 |
|---|---|---|---|---|
| **Write** | `post.commodity` | `Call` (`WithHardwareClick`) | 入参 `{ bag, slot, expected_item_id, qty, unit_price, duration }` → `{ posted: true }` | 阶段 1 校验：AH 打开、非战斗、`(bag, slot)` 物品 ID == `expected_item_id`、堆叠数 `>= qty`、`unit_price > 0`；阶段 2 硬件点击执行 `C_AuctionHouse.PostCommodity` |
| **Write** | `post.item` | `Call` (`WithHardwareClick`) | 入参 `{ bag, slot, expected_item_id, qty, buyout, bid?, duration }` → `{ posted: true }` | 阶段 1 同上校验；阶段 2 硬件点击执行 `C_AuctionHouse.PostItem` |
| **Write** | `cancel` | `Call` (`WithHardwareClick`) | 入参 `{ auction_id, expected_item_id? }` → `{ canceled: true }` | 校验 `C_AuctionHouse.CanCancelAuction(auction_id)` 且物品匹配后，执行 `C_AuctionHouse.CancelAuction` |
| **Write** | `buy.commodity` | `Call` (`WithHardwareClick`) | 入参 `{ item_id, qty, max_unit_price, max_total_price }` → `{ bought: true, paid_total }` | **双阶段锁价护栏**：先调用 `StartCommoditiesPurchase` 获取服务端确认报价 `COMMODITY_PRICE_UPDATED`，强校验 `unit_price <= max_unit_price` 且 `total <= max_total_price`；若超价立即返回 `REJECTED (PRICE_CHANGED)`；通过后由硬件点击执行 `ConfirmCommoditiesPurchase` |
| **Write** | `buy.item` | `Call` (`WithHardwareClick`) | 入参 `{ auction_id, expected_item_id, max_buyout }` → `{ bought: true, paid }` | 阶段 1 核对目标 `auction_id` 存在、物品匹配且 `buyout <= max_buyout`；阶段 2 硬件点击执行 `C_AuctionHouse.PlaceBid(auction_id, buyout)` |

---

### Domain 2：`domain.inventory`（资产、背包、银行与货币域）

- **对应插件**：`WowBridgeDomains_Inventory` | **Python 目录**：`inventory/`
- **定位**：覆盖随身背包、材料包、装备栏、角色/战团/公会银行、金币与货币。
- **推荐 `dataTier`**：仅 `summary` 时 `"none"`；含 `items`/`loot`/`actions` 时 `"M"`。

#### Capability 2.1：`inventory.summary`（`inventory/summary.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `summary` | `State` | `{ copper, free_slots, total_slots, reagent_free, reagent_total, bank_open, warband_bank_open, guild_bank_open }` | 监听 `PLAYER_MONEY`、`BAG_UPDATE_DELAYED`、`BANKFRAME_OPENED/CLOSED` 更新缓存表 |

#### Capability 2.2：`inventory.items`（`inventory/items.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `changed` | `Event` | `{ source: "bags"\|"bank"\|"equipment"\|"currency", revision }` | 监听 `BAG_UPDATE_DELAYED`、`PLAYER_EQUIPMENT_CHANGED`、`CURRENCY_DISPLAY_UPDATE`（做短时间防抖聚合，防止整理背包时事件风暴） |
| **Read** | `bags.snapshot` | `Query` / `Stream(latest)` | `{ bags: [{ bag, slot, item_id, item_link?, count, quality, ilvl, bound, locked }] }` | 遍历 `0..NUM_TOTAL_EQUIPPED_BAG_SLOTS`（含材料包），使用 `C_Container.GetContainerItemInfo` |
| **Read** | `bags.item_count` | `Query` | 入参 `{ item_ids: [int], include_bank?: bool, include_warband?: bool }` → `{ counts: { [id] = int } }` | 封装 `C_Item.GetItemCount`，支持一次性批量查询多个 itemID |
| **Read** | `bank.snapshot` | `Query` | 入参 `{ scope: "character"\|"warband"\|"guild" }` → 对应容器全量槽位清单 | 银行未打开时返回 `UNREADABLE`；打开时遍历对应容器槽位 |
| **Read** | `equipment.snapshot` | `Query` | `{ avg_ilvl, equipped_ilvl, slots: [{ slot_id, item_id, ilvl, durability, max_durability, enchant_id? }] }` | 遍历 `1..19` 装备槽，读取耐久度与装等 |
| **Read** | `currencies.list` | `Query` | 入参 `{ currency_ids?: [int] }` → `[{ id, name, quantity, max_qty, weekly_earned }]` | 封装 `C_CurrencyInfo.GetCurrencyInfo` |

#### Capability 2.3：`inventory.loot`（`inventory/loot.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `loot.item` | `Event` | `{ item_id, count, is_self, raw_text }` | 监听 `CHAT_MSG_LOOT`，解析 itemID 与数量 |
| **Read** | `loot.money` | `Event` | `{ copper, raw_text }` | 监听 `CHAT_MSG_MONEY` |

#### Capability 2.4：`inventory.actions`（`inventory/actions.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点与安全护栏 |
|---|---|---|---|---|
| **Write** | `bags.sort` | `Call` | 入参 `{}` → `{ ok: true }` | 非战斗校验，调用 `C_Container.SortBags()` / `SortReagentBankBags()` |
| **Write** | `item.move` | `Call` | 入参 `{ from_bag, from_slot, to_bag, to_slot, expected_item_id, split_qty? }` → `{ moved: true }` | 校验源槽位匹配且未锁定，执行 `PickupContainerItem` / `SplitContainerItem` + 放入目标槽 |
| **Write** | `bank.deposit_reagents` | `Call` | 入参 `{}` → `{ ok: true }` | 校验银行已打开，调用材料一键存入 API |
| **Write** | `bank.transfer` | `Call` | 入参 `{ direction: "deposit"\|"withdraw", bag, slot, expected_item_id, target_scope }` → `{ ok: true }` | 校验银行打开、物品 ID 匹配、目标容器有空位 |
| **Write** | `item.use` | `Call` (`WithHardwareClick`) | 入参 `{ bag, slot, expected_item_id }` → `{ used: true }` | 非战斗 + 物品校验，经硬件点击执行使用（如开箱/吃合剂/拆解） |

---

### Domain 3：`domain.mail`（邮箱域）

- **对应插件**：`WowBridgeDomains_Mail` | **Python 目录**：`mail/`
- **定位**：与 `auction` 和小号倒货强配合，覆盖收件箱读取、一键收货收钱与寄信操作。
- **推荐 `dataTier`**：`"M"`。

#### Capability 3.1：`mail.read`（`mail/read.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `status` | `State` | `{ open: bool, inbox_count: int, total_items: int, has_new_mail: bool }` | 监听 `MAIL_SHOW`、`MAIL_CLOSED`、`MAIL_INBOX_UPDATE`、`UPDATE_PENDING_MAIL` |
| **Read** | `inbox.updated` | `Event` | `{ inbox_count, total_items }` | 邮箱刷新/收到新邮件时触发 |
| **Read** | `inbox.list` | `Query` | `{ mails: [{ index, sender, subject, money, cod, days_left, item_count, was_read, is_ah_sale, is_ah_won, items: [{ attach_idx, item_id, count }] }] }` | 邮箱未打开返回 `UNREADABLE`；遍历 `GetInboxNumItems()` + `GetInboxHeaderInfo` + `GetInboxItem` |

#### Capability 3.2：`mail.actions`（`mail/actions.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点与安全护栏 |
|---|---|---|---|---|
| **Write** | `take.money` | `Call` | 入参 `{ mail_index, expected_money }` → `{ taken: true }` | 校验邮箱打开、邮件索引对应金额 `== expected_money`，调用 `TakeInboxMoney` |
| **Write** | `take.item` | `Call` | 入参 `{ mail_index, attach_index, expected_item_id }` → `{ taken: true }` | 校验背包有空位且附件物品匹配，调用 `TakeInboxItem` |
| **Write** | `take.mail` | `Call` | 入参 `{ mail_index, skip_cod?: true }` → `{ ok: true }` | 自动跳过付费取信（COD）邮件，安全收取单封邮件的金币与全部附件 |
| **Write** | `send` | `Call` (`WithHardwareClick`) | 入参 `{ recipient, subject, body?, copper?, attachments?: [{ bag, slot, expected_item_id, count? }] }` → `{ sent: true }` | **强防呆护栏**：校验收件人非空、最多 12 个附件、所有附件物品 ID 与数量完全匹配、金币余额足够且 `<=` 上限，经硬件点击确认调用 `SendMail` |

---

### Domain 4：`domain.profession`（专业与制造订单域）

- **对应插件**：`WowBridgeDomains_Profession` | **Python 目录**：`profession/`
- **定位**：支撑地精制造、利润核算、补货生产与制造订单接单自动化。
- **推荐 `dataTier`**：`"M"`。

#### Capability 4.1：`profession.read`（`profession/read.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `status` | `State` | `{ open: bool, profession_id, skill_line_id, casting_craft: bool, orders_open: bool }` | 监听 `TRADE_SKILL_SHOW/CLOSE`、`CRAFTINGORDERS_SHOW_CUSTOMER/CRAFTER` |
| **Read** | `craft.completed` | `Event` | `{ recipe_id, item_id?, quantity?, quality? }` | 监听 `TRADE_SKILL_ITEM_CRAFTED_RESULT` |
| **Read** | `orders.personal_new` | `Event` | `{ order_count }` | 监听 `CRAFTINGORDERS_UPDATE_PERSONAL_ORDER_COUNTS` |
| **Read** | `professions.list` | `Query` | `[{ skill_line_id, name, skill_level, max_skill, is_primary }]` | 封装 `GetProfessions()` + `GetProfessionInfo()` |
| **Read** | `recipes.list` | `CallStream` | 入参 `{ skill_line_id?, learned_only?: true }` → 分批回传 `[{ recipe_id, name, output_item_id, reagents: [{ item_id, qty, required }] }]` | 需打开对应专业面板，封装 `C_TradeSkillUI.GetAllRecipeIDs()` + `GetRecipeSchematic()` 分帧分批 `Yield` 防卡顿 |
| **Read** | `orders.list` | `CallStream` | 入参 `{ order_type: "public"\|"guild"\|"personal" }` → 回传订单清单（`order_id`, `recipe_id`, `tip_copper`, `min_quality`, `reagents_provided`, `customer_name`） | 封装 `C_CraftingOrders.RequestCrafterOrders` + 异步事件回包 |

#### Capability 4.2：`profession.craft`（`profession/craft.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点与安全护栏 |
|---|---|---|---|---|
| **Write** | `craft.recipe` | `Call` (`WithHardwareClick`) | 入参 `{ recipe_id, count, reagents?: [{ slot_index, item_id, qty }] }` → `{ started: true }` | 校验专业面板已打开、配方已知、材料充足、非战斗，硬件点击执行 `C_TradeSkillUI.CraftRecipe` |
| **Write** | `order.claim` | `Call` | 入参 `{ order_id, order_type }` → `{ claimed: true }` | 校验制造台打开且订单仍存在，调用 `C_CraftingOrders.ClaimOrder` |
| **Write** | `order.fulfill` | `Call` (`WithHardwareClick`) | 入参 `{ order_id, note?, reagents?: [...] }` → `{ fulfilled: true }` | 校验订单已接取且满足品质/材料要求后完成并交付 |

---

### Domain 5：`domain.vendor`（NPC 商人、修理与交易域）

- **对应插件**：`WowBridgeDomains_Vendor` | **Python 目录**：`vendor/`
- **定位**：商人物资补货、自动清垃圾与修装。
- **推荐 `dataTier`**：`"S"`。

#### Capability 5.1：`vendor.read`（`vendor/read.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `status` | `State` | `{ open: bool, can_repair: bool, repair_cost: int, can_guild_repair: bool }` | 监听 `MERCHANT_SHOW`、`MERCHANT_CLOSED`、`MERCHANT_UPDATE` |
| **Read** | `items.list` | `Query` | `[{ index, item_id, name, price, stack_count, num_available, is_usable }]` | 商人未打开返回 `UNREADABLE`；遍历 `GetMerchantNumItems()` |

#### Capability 5.2：`vendor.actions`（`vendor/actions.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点与安全护栏 |
|---|---|---|---|---|
| **Write** | `buy` | `Call` | 入参 `{ merchant_index, expected_item_id, qty, max_total_price }` → `{ bought: true }` | 校验商人打开、物品匹配、总价 `<= max_total_price` 且金币充足，调用 `BuyMerchantItem` |
| **Write** | `sell.item` | `Call` | 入参 `{ bag, slot, expected_item_id }` → `{ sold: true }` | 校验商人打开、物品 ID 匹配、非不可出售物品，调用 `C_Container.UseContainerItem` |
| **Write** | `sell.junk` | `Call` | 入参 `{ max_items?: int }` → `{ sold_count, estimated_copper }` | 仅出售品质为 `Poor (0)` 的灰色物品（调用 `C_MerchantFrame.SellAllJunkItems()` 或受控逐件出售） |
| **Write** | `repair` | `Call` | 入参 `{ use_guild_bank?: bool, max_cost?: int }` → `{ repaired: true, cost }` | 校验 `CanMerchantRepair()` 且费用 `<= max_cost`，调用 `RepairAllItems` |

---

### Domain 6：`domain.world`（世界、位置与移动感知域）

- **对应插件**：`WowBridgeDomains_World` | **Python 目录**：`world/`
- **定位**：提供极低延迟的空间坐标、移动态与副本环境事实（全程只读）。
- **推荐 `dataTier`**：`"none"`（纯 `State` 走 `FAST` 通道，不占 DATA 色块区）。

#### Capability 6.1：`world.zone`（`world/zone.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `zone` | `State` | `{ map_id, zone, subzone, instance_name, instance_type, difficulty_id, resting, indoors }` | 监听 `ZONE_CHANGED*`、`PLAYER_ENTERING_WORLD`、`PLAYER_UPDATE_RESTING` 更新缓存 |

#### Capability 6.2：`world.nav`（`world/nav.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `nav` | `State` | `{ pos_x, pos_y, facing, speed, moving, mounted, flying, skyriding, swimming, falling }` | 坐标按万分位定点整数编码、速度乘 10 取整防浮点抖动；全部字段过 `SafeNum`/`issecretvalue` 保护 |

---

### Domain 7：`domain.combat`（单位、战斗与 12.x Secret 感知域 — 纯只读）

- **对应插件**：`WowBridgeDomains_Combat` | **Python 目录**：`combat/`
- **定位**：集中封装 WoW 12.x 战斗敏感的 Secret Value 穿透与战斗事件，**全程支持 `ReadOnly` 零上行消费**。
- **推荐 `dataTier`**：仅启用 `vitals`/`auras`/`cooldowns` 时 `"none"`（纯 `GlyphModule` + `FAST`）；同时启用 `events` 时 `"S"`。

#### Capability 7.1：`combat.vitals`（`combat/vitals.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `vitals_meta` | `State` | `{ combat, player_dead, target_exists, target_dead, target_hostile, focus_exists, power_type, hp_max?, power_max? }` | 仅放非 Secret 元信息与非 Secret 上限值 |
| **Read** | `dom_v` | `GlyphModule(kind="rows")` | 表格行：`[unit_tag, hp, hp_max, power, power_max]`（覆盖 `player` / `target` / `focus`） | 绑定 `UnitHealth` / `UnitPower` Secret 文本；内部通过 `onRebuild` 处理窗口缩放重建（对 Layer 3 透明） |

#### Capability 7.2：`combat.auras`（`combat/auras.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `dom_pb` / `dom_pd` / `dom_tb` / `dom_td` | `GlyphModule(kind="aura")` | 每组输出行：`[name, stacks, remaining_text]`（覆盖 player/target 增益与减益） | 托管原生 `AuraContainer`（由暴雪 C++ 引擎直接渲染动态光环）；Python 侧统一解析 `"12s"/"2.5m"` 为秒数，并严格按 `glyph_available && mod.complete` 提供 `True / False / None` 三态查询 |

#### Capability 7.3：`combat.casting`（`combat/casting.py` — 读条与引导状态）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `casting` | `State` | `{ casting: bool, channeling: bool, empowered: bool, spell_id, spell_name, start_ms, end_ms, not_interruptible, is_trade_skill, target_casting, target_channeling, target_spell_id, target_spell_name, target_not_interruptible }` | 监听 `UNIT_SPELLCAST_*`（start/stop/failed/interrupted/delayed/channel/empower）与 `PLAYER_TARGET_CHANGED`，调用 `UnitCastingInfo` / `UnitChannelInfo` 并过 `SafeNum`/`SafeStr`/`SafeBool` 过滤 12.x Secret |
| **Read** | `cast` | `Event` | `{ unit: "player"\|"target", kind: "start"\|"succeeded"\|"interrupted"\|"failed"\|"channel_start"\|"channel_stop"\|"empower_start"\|"empower_stop", spell_id, spell_name? }` | 离散施法/打断/读条完成事件流 |

#### Capability 7.4：`combat.cooldowns`（`combat/cooldowns.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `dom_cd` | `GlyphModule(kind="rows")` | 表格行：`[spell_id_or_gcd, spell_name, remaining_text, charges]`（首行固定 `gcd`，其余**仅列正在冷却中的技能**） | 脱战期扫描法术书并按同名最高级去重；在 `SPELL_UPDATE_COOLDOWN` 中通过 `isOnGCD` 过滤 GCD 技能、通过同帧批量阈值（`LOCK_MIN=5`）与 `ownDuration` 过滤魔杖公共锁定（借其时长给 `gcd` 行）；用 `C_DurationUtil.CreateDurationTextBinding()` + `SecondsFormatter` 穿透 Secret 倒计时 |

#### Capability 7.5：`combat.events`（`combat/events.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `combat.state` | `Event` | `{ entered: bool }` | `PLAYER_REGEN_DISABLED` / `PLAYER_REGEN_ENABLED` |
| **Read** | `encounter` | `Event` | `{ phase: "start"\|"end", encounter_id, name, difficulty_id, success? }` | `ENCOUNTER_START` / `ENCOUNTER_END` |
| **Read** | `player.dead` | `Event` | `{ alive: bool }` | `PLAYER_DEAD` / `PLAYER_ALIVE` / `PLAYER_UNGHOST` |

---

### Domain 8：`domain.character`（角色档案域）

- **对应插件**：`WowBridgeDomains_Character` | **Python 目录**：`character/`
- **定位**：角色静态身份、专精、装等与天赋配置（极低频变化）。
- **推荐 `dataTier`**：`"S"`。

#### Capability 8.1：`character.profile`（`character/profile.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `identity` | `State` | `{ name, realm, faction, class_file, spec_id, spec_name, level, ilvl }` | 登录/升级/切专精/换装时刷新缓存 |
| **Read** | `profile.detail` | `Query` | 返回完整档案（含种族、当前天赋导出串 `C_Traits.GenerateImportString`、英雄天赋树 ID、装等、已学专业 ID） | 按需查询，避免常驻塞入 `FAST` 通道 |

---

### Domain 9：`domain.social`（聊天与组队扩展域 — 按需二/三期）

- **对应插件**：`WowBridgeDomains_Social` | **Python 目录**：`social/`
- **定位**：交易喊话监控、密语提醒、队伍/团队状态感知。
- **推荐 `dataTier`**：`"S"` 或 `"M"`。

#### Capability 9.1：`social.chat`（`social/chat.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `chat.msg` | `Event` | `{ channel: "whisper"\|"trade"\|"guild"\|"party"\|"raid"\|"say", sender, text }` | 仅订阅配置白名单频道，防止刷屏打满队列 |

#### Capability 9.2：`social.group`（`social/group.py`）

| 方向 | 操作 / Topic 名 | 底层原语 | 参数 / 返回数据结构 | 实现要点 |
|---|---|---|---|---|
| **Read** | `group.state` | `State` | `{ in_group, in_raid, size, is_leader }` | 监听 `GROUP_ROSTER_UPDATE` |
| **Read** | `group.members` | `Query` | `[{ unit, name, class_file, role, online, dead }]` | 遍历 `party1..4` 或 `raid1..40` |

---

## 4. 应用侧 SDK（`sdk/python`）

`WowDomainsClient` 持有一条支持 Ext 的同步 `WowBridgeClient`。`domains` 支持域名、能力名和 `"*"`。高层订阅建立后，状态属性从服务端快照镜像读取，事件通过高层回调分发。连接恢复时重新注册角色、绑定 App 和订阅，高层状态从新的全量快照恢复。

```python
from wow_domains import WowDomainsClient

with WowDomainsClient(client_name="combat-hud", domains=["core", "combat", "world"]) as dom:
    hp = dom.combat.vitals.player_hp
    has_int = dom.combat.auras.has_player_buff("奥术智慧")
    pos = dom.world.nav.state
    fps = dom.bridge.status().fps
```

此处的战斗和世界能力由已启动的游戏内 App 激活。`low_level=False` 为默认值。客户端推迟初始低层重放，关闭低层 State、Event、Stream、Glyph、AuxRoi 推送，并保留 Status。运行中的 Manifest 更新仍可经低层协议广播。`dom.bridge` 直接复用该 TCP 连接。需要同时订阅低层 State、Event、Stream 或 Glyph 时，可以指定 `low_level=True`。

`CoreDomain(bridge)`、`CombatDomain(bridge)` 等既有构造方式继续使用。域门面可接收 `WowDomainsClient`，也可接收已连接且支持 Ext 的 `WowBridgeClient`，后者复用挂载到该连接的适配器和订阅。

### 4.1 运行期依赖与错误

- 高层门面根据 `domains` 校验订阅，订阅范围缺少目标能力时抛出 `NamespaceNotSubscribedError`。关闭高层事件时，注册域事件回调会抛出 `ChannelDisabledError`。直接传入低层 `WowBridgeClient` 的兼容入口仍按原有命名空间与通道配置校验。
- 状态门面使用 `core.hub` 镜像判断域加载与能力激活。查询与写操作的依赖校验由守护进程处理。SDK 保留 `CoreHubUnavailableError`、`DomainNotLoadedError`、`CapabilityNotActiveError`、`DomainCallError` 和 `ActionResult`。`assert_ready()` 可要求 Hub 已就绪。
- `dom.inventory.items.bags_snapshot()` 仍返回 `list[BagItem]`。需要记录命中率或区分缓存策略时，调用 `dom.get("inventory", "items", "bags.snapshot")` 获取 `data`、`from_cache`、`age_ms` 和 `rtt_ms`。可指定 `cache_policy="refresh"` 刷新缓存或 `"cache_only"` 仅读缓存。

### 4.2 拍卖行流式能力与 Overlay

拍卖行状态与生命周期、成交等事件使用高层推送，单次写操作进入 `domain.action` 写队列。市场快照、扫描、分页结果和大宗报价仍使用同一连接上的低层 `CallStream`，SDK 在流式上行期间持有服务端 Interactive 租约。持续盘口 `book.depth` 使用低层 Stream。订阅 `dom.auction.read.on_book_depth(...)` 会按需打开该通道。

Domain Inspector 默认使用 `domains=["*"]`、`low_level=False`。Core 页显示连接和写锁，Combat、World、Inventory、Auction 页读取高层快照。首次打开 Auction 页时在原连接启用盘口 Stream。

---

## 5. 写操作安全契约与防呆规范

因为 `wow-bridge-domains` 收敛了直接涉及金币与物品的标准写操作，所有 Write 能力必须强制遵守以下 5 条安全契约：

1. **强制护栏参数**：凡花钱、上架、寄信、售卖的 `Call`，必须携带预期校验值（`expected_item_id`、`max_unit_price`、`max_total_price`、`expected_money` 等）；Lua 端在 `validateFn` 中复验不通过直接返回 `REJECTED`，绝不盲目执行。
2. **两阶段硬件点击（`WithHardwareClick`）**：暴雪要求硬件触发或高危资金操作（购买、上架、取消、寄信、使用物品、制造），全部使用 `wow-bridge` 的 `ctx:WithHardwareClick`，并与 Daemon 的 `ReadOnly/Interactive` 模式及 `F10` 急停联动。
3. **写能力独立切片**：`auction.trade`、`mail.actions`、`inventory.actions`、`profession.craft`、`vendor.actions` 与各自的 `.read` 彻底解耦，只读型应用绝不声明写依赖。
4. **`TIMEOUT_UNCERTAIN` 禁止自动重试**：SDK 对任何返回 `TIMEOUT_UNCERTAIN` 的写操作绝不自动重试，交由上层应用通过配套的只读查询（`owned.list` / `bags.snapshot` / `inbox.list`）完成对账后再做业务决策。
5. **非战斗前置拦截**：所有 NPC 交互、背包移动、交易邮寄类操作在入口统一检查 `InCombatLockdown()`，战斗中直接返回 `REJECTED ("IN_COMBAT")`。

高层 `domain.action` 写队列一次执行一个动作，排队超时返回 `WRITE_LOCK_TIMEOUT`。守护进程按需临时进入 Interactive，最后一个相关引用释放时恢复此前的 ReadOnly。操作前已手动启用 Interactive 时保留该模式。F10 急停可中止当前及等候中需要自动 Interactive 的动作。显式租约可通过 `wow_domains.interactive_session(client)` 获取，断连也会清理租约。低层 Call 和 CallStream 兼容路径继续由 Layer 1 执行上行限制与安全护栏。

---

## 6. 独立仓库物理结构与分期落地路线

### 6.1 仓库目录结构（`e:\Code\wow\wow-bridge-domains\`）

已落地的域在 Rust、Lua 和 Python SDK 中按业务边界拆分。Lua 侧每个域为独立子插件，Python 侧每种能力由门面模块暴露。下面的目录包含已实现的组件和标注为规划的域目录。

```text
wow-bridge-domains/
├── docs/
│   └── DESIGN.md                            # 本架构设计文档
├── scripts/
│   ├── install_addons.ps1                   # 部署 WoW 插件组
│   ├── run_overlay.py                      # 启动 Domain Inspector
│   └── verify_live.py                      # 观测域状态、双层连接与跨进程共享缓存
├── daemon/                                  # Layer 2 Rust workspace
│   └── crates/
│       ├── wd-types/                       # 具名协议 DTO、域类型与错误码
│       ├── wd-core/                        # 扩展、解码、状态、订阅、缓存、写队列与连接追踪
│       └── wd-daemon/                      # wow-domains-daemon.exe 入口
├── addon/                                   # WoW 插件组（每个子目录独立 .toc，游戏插件设置里可单独启停）
│   ├── WowBridgeDomains_Core/                     # [必需] 总控核心插件（## Dependencies: WowBridge）
│   │   ├── WowBridgeDomains_Core.toc
│   │   ├── DomainRegistry.lua               # 域插件自注册表（检测哪些域子插件已启用）
│   │   ├── AppManager.lua                   # RegisterApp、生命周期(pcall)、引用计数、脱战队列
│   │   ├── ControlPanel.lua                 # /wd 命令 + 统一插件总控窗口 + AddOnCompartment
│   │   ├── CoreDomain.lua                   # domain.core 命名空间（core.registry）
│   │   └── Util.lua                         # SafeNum / SafeStr / IsSecret / 防抖工具
│   ├── WowBridgeDomains_Auction/                  # [可选] 拍卖行域插件（## Dependencies: WowBridge, WowBridgeDomains_Core）
│   │   ├── WowBridgeDomains_Auction.toc
│   │   ├── Domain.lua                       # 注册 domain.auction & Capability 装配
│   │   ├── Read.lua                         # auction.read
│   │   └── Trade.lua                        # auction.trade
│   ├── WowBridgeDomains_Inventory/                # [可选] 资产/背包/银行/货币域插件
│   │   ├── WowBridgeDomains_Inventory.toc
│   │   ├── Domain.lua
│   │   ├── Summary.lua                      # inventory.summary
│   │   ├── Items.lua                        # inventory.items
│   │   ├── Loot.lua                         # inventory.loot
│   │   └── Actions.lua                      # inventory.actions
│   ├── WowBridgeDomains_Mail/                 # 规划，暂未部署
│   │   └── README.md
│   ├── WowBridgeDomains_Profession/           # 规划，暂未部署
│   │   └── README.md
│   ├── WowBridgeDomains_Vendor/                 # 规划，暂未部署
│   │   └── README.md
│   ├── WowBridgeDomains_World/                    # [可选] 世界/位置/移动域插件
│   │   ├── WowBridgeDomains_World.toc
│   │   ├── Domain.lua
│   │   ├── Zone.lua                         # world.zone
│   │   └── Nav.lua                          # world.nav
│   ├── WowBridgeDomains_Combat/                   # [可选] 单位/战斗/12.x Secret 域插件
│   │   ├── WowBridgeDomains_Combat.toc
│   │   ├── Domain.lua
│   │   ├── Vitals.lua                       # combat.vitals
│   │   ├── Auras.lua                        # combat.auras
│   │   ├── Cooldowns.lua                    # combat.cooldowns
│   │   └── Events.lua                       # combat.events
│   ├── WowBridgeDomains_Character/            # 规划，暂未部署
│   │   └── README.md
│   └── WowBridgeDomains_Social/                 # 规划，暂未部署
│       └── README.md
└── sdk/
    └── python/                              # Python 应用层 SDK（按 Domain 分目录、按 Capability 分文件）
        ├── pyproject.toml                   # 依赖 wow-bridge
        ├── src/
        │   └── wow_domains/
        │       ├── __init__.py
        │       ├── base.py                  # DomainBase / CapabilityBase / 公共结果与异常模型
        │       ├── client.py                # WowDomainsClient / 同连接订阅与 Ext RPC
        │       ├── tools/                   # Domain Inspector 与拍卖行界面
        │       ├── core/                    # domain.core
        │       │   ├── __init__.py          # CoreDomain
        │       │   └── registry.py          # core.registry
        │       ├── auction/                 # domain.auction
        │       │   ├── __init__.py          # AuctionDomain
        │       │   ├── read.py              # auction.read
        │       │   └── trade.py             # auction.trade
        │       ├── inventory/               # domain.inventory
        │       │   ├── __init__.py          # InventoryDomain
        │       │   ├── summary.py           # inventory.summary
        │       │   ├── items.py             # inventory.items
        │       │   ├── loot.py              # inventory.loot
        │       │   └── actions.py           # inventory.actions
        │       ├── mail/                    # 规划目录
        │       │   └── __init__.py
        │       ├── profession/              # 规划目录
        │       │   └── __init__.py
        │       ├── vendor/                    # 规划目录
        │       │   └── __init__.py
        │       ├── world/                   # domain.world
        │       │   ├── __init__.py          # WorldDomain
        │       │   ├── zone.py              # world.zone
        │       │   └── nav.py               # world.nav
        │       ├── combat/                  # domain.combat
        │       │   ├── __init__.py          # CombatDomain
        │       │   ├── vitals.py            # combat.vitals
        │       │   ├── auras.py             # combat.auras
        │       │   ├── cooldowns.py         # combat.cooldowns
        │       │   └── events.py            # combat.events
        │       ├── character/               # 规划目录
        │       │   └── __init__.py
        │       └── social/                  # 规划目录
        │           └── __init__.py
        └── tests/                           # 跨语言 Schema 一致性测试 + AppManager 引用计数测试
```

### 6.2 分期实施路线

- **第一期**落地 Core、Combat、World、Inventory，以及可加载的 Auction 状态壳。
- **第二期**扩展 Auction 的流式扫描、盯盘和交易。Mail 保留规划，尚无可部署的插件。
- **守护进程重构**覆盖已实现的五个域。Rust 守护进程兼容现有 Lua 线协议并继续接收原有 Layer 1 客户端。同步 Python 域门面在同一 TCP 连接上使用 Ext，拍卖行保留已有的流式协议。Domain Inspector 增加连接与写锁观测。
- **后续域开发**包含 Mail、Profession、Vendor、Character 和 Social。UI 与场景自动门控仍为可选演进，可在 AppManager 与域挂载之间加入。

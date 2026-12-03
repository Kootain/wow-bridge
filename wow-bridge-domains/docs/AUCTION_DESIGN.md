# `domain.auction` 详细设计方案（Phase 2）

> **所属仓库**：`wow-bridge-domains`（Layer 2 标准业务域）  
> **插件目录**：`addon/WowBridgeDomains_Auction/` | **Python 目录**：`sdk/python/src/wow_domains/auction/`  
> **依赖基座**：`wow-bridge`（零改动即可落地；纯色块总线，无需 `GlyphModule`）

---

## 1. 设计目标与架构原则

`domain.auction` 负责收敛魔兽世界拍卖行的**低频全盘采集、高频加权盯盘、按需点查、自有挂单对账与原子交易执行**，严格遵循以下 5 条架构原则：

1. **控制面极简上行，数据面纯下行（能推就别拉）**
   - 高频盯盘（`watch_start`）仅在启动或修改清单时走 **1 次上行 `/wb9`**；启动后外部立即切回 **`ReadOnly`** 模式，WoW 放后台照常以 `1.05s` 节拍持续推盘口，**0 持续上行、0 焦点抢占**。
2. **按需分配带宽**
   - `auction.read` 以 `dataTier = "L"` 承载盯盘和点查，市场快照和浏览扫描期间申请 `"XL"`，发送队列排空或等待达到上限后恢复基础档位。`auction.trade` 声明 `"S"`，停用时通过 `Unregister` 归还预算。
3. **交易默认从 `/wb9` 回车的硬件事件发起**
   - 大宗商品锁价和上架确认通过独立命令执行。每条交易命令可单独启用 `WithHardwareClick` 回退。详见实机验收清单。
4. **严格分离“写提交（Submitted）”与“服务端落盘（Settled）”**
   - `HandleCall` 返回 `{ submitted = true, order_id }` 仅代表已发往暴雪服务器；最终成交/失败由暴雪异步事件触发可靠 **`Event("trade.settled")`** 回传。
5. **插件内统一调度原生请求**
   - `Operations.lua` 在游戏内维护原生请求槽、写操作预留和下次允许发送的时间。盯盘、查询、复制和交易走同一套限流。写操作在当前原生请求到达安全边界后优先进入。

---

## 2. 模块拆分与资源预算

### 2.1 双 Capability 权限隔离

| Capability | 职责范围 | `dataTier` | `fastBytes` | `GlyphModule` | 典型消费端 |
|---|---|---|---|---|---|
| **`auction.read`** | 实时状态、15 分钟全量 dump、1.05s 加权打散高频盯盘、按需点查、自有挂单/竞价、成交/被超事件 | `"L"`，批量查询临时升 `"XL"` | `32 B` | 无 | `Interactive` 发起查询或配置盯盘，`ReadOnly` 持续接收行情 |
| **`auction.trade`** | 买大宗、买单件、上架大宗、上架单件、撤单、交易落盘事件 | `"S"`（131 B/块） | `0 B` | 无 | 自动扫货、自动补货/压价（按需短时 `Interactive`） |

### 2.2 代码目录规划

```text
addon/WowBridgeDomains_Auction/
├── WowBridgeDomains_Auction.toc
├── Domain.lua          -- 注册 domain.auction (read / trade)
├── Rows.lua            -- 商品和单件搜索的原生卖家、拍卖编号与剩余时间字段
├── Operations.lua      -- 共享原生请求槽、写操作预留与全局间隔
├── Market.lua          -- 按子区域和角色阵营识别当前拍卖行
├── Scheduler.lua       -- 平滑加权打散排程器 (SWRR) + 1.05s 节拍 + 暴雪限流退避
├── Replicate.lua       -- 15 分钟全量 ReplicateItems 分帧预处理与聚合引擎
├── DumpSchedule.lua    -- 游戏内 930 秒定时器与快照下推
├── Queries.lua         -- 商品、单件、浏览、自有挂单和竞价查询
├── Read.lua            -- auction.read 挂载：State / Stream / Event / Call / CallStream
└── Trade.lua           -- auction.trade 挂载：5 类原子写操作 + 安全护栏 + 异步落盘事件

sdk/python/src/wow_domains/auction/
├── __init__.py
├── types.py            -- AuctionStatusState / BookDepth / MarketDumpItem / OwnedAuction / TradeResult ...
├── read.py             -- AuctionRead 顶层接口
└── trade.py            -- AuctionTrade 顶层接口（含自动两步确认与 wait_settled）
```

---

## 3. 底层 `wow-bridge` 原语总览

| 原语 | 通道 | Topic / Method | 所属能力 | 语义特点 |
|---|---|---|---|---|
| **`State`** | `FAST` | `status` | `read` | 60Hz 常驻快照，含拍卖行会话、限流、盯盘与 dump 冷却 |
| **`Stream`** | `DATA` | `book.depth` | `read` | 高频盯盘盘口深度推送（`mode="ordered"`，纯下行） |
| **`Event`** | `DATA` | `ah.lifecycle` | `read` | AH 打开/关闭、盯盘挂起/恢复/异常通知（`repeat=3`） |
| **`Event`** | `DATA` | `sold` | `read` | 本角色挂单售出，使用暴雪 `AuctionSold` 通知并兼容本地化售出消息 |
| **`Event`** | `DATA` | `outbid` | `read` | 竞价被超 / 流拍提示 |
| **`Event`** | `DATA` | `trade.settled` | `trade` | 暴雪服务端异步交易终态（`order_id` 关联，`repeat=3`） |
| **`HandleQuery`** | `DATA` | `watch.status` | `read` | 同步读取当前盯盘排程、游标与轮次（本地缓存，不发暴雪请求） |
| **`HandleQuery`** | `DATA` | `operations.status` | `read` | 本地调度器版本、限流和请求槽状态 |
| **`HandleCall`** | `DATA` | `watch.start` / `watch.stop` | `read` | 1 次上行下发/更新加权盯盘清单或停止盯盘 |
| **`HandleStreamCall`** | `DATA` | `dump.market` | `read` | 15 分钟 1 次全服 `ReplicateItems` + 分帧聚合流式回传 |
| **`HandleCall` / `HandleQuery`** | `DATA` | `dump.schedule.start` / `dump.schedule.stop` / `dump.schedule.status` | `read` | 设置游戏内定时器，兼容手动查询 |
| **`Stream`** | `DATA` | `dump.scheduled` | `read` | 定时快照顺序下推，按运行 ID、批次序号和总行数校验 |
| **`HandleStreamCall`** | `DATA` | `scan.commodity` / `scan.item` / `scan.browse` | `read` | 异步单次点查 / 分类浏览（`Yield` 分批 + `Finish`） |
| **`HandleStreamCall`** | `DATA` | `owned.list` / `bids.list` | `read` | 异步刷新并分批回传自有挂单与竞价（对账核心） |
| **`HandleStreamCall` / `HandleCall`** | `DATA` | `buy.commodity.quote` / `buy.commodity.start` / `buy.commodity.confirm` | `trade` | 大宗商品锁价购买，启用硬件点击时单独启动报价 |
| **`HandleStreamCall`** | `DATA` | `trade.prepare` | `trade` | 等待写入优先插入点，返回短期许可；可分批返回等待进度 |
| **`HandleCall`** | `DATA` | `buy.item` | `trade` | 单件物品一口价/竞价购买（1 次键盘回车） |
| **`HandleCall`** | `DATA` | `post.commodity` / `post.commodity.confirm` | `trade` | 大宗商品上架（普通 1 次回车；`needsConfirm` 自动补确认） |
| **`HandleCall`** | `DATA` | `post.item` / `post.item.confirm` | `trade` | 单件物品上架（触发 `needsConfirm` 时补确认） |
| **`HandleCall`** | `DATA` | `cancel` | `trade` | 撤销单个自有挂单（1 次键盘回车） |

> **为什么异步只读查询走 `HandleStreamCall` 而非 `HandleQuery`？**  
> `wow-bridge` 的 `HandleQuery` 为同步返回，而暴雪拍卖行查询（`SendSearchQuery`、`QueryOwnedAuctions`、`ReplicateItems`）都需等待服务端异步事件回包。统一走 `HandleStreamCall`（单次查询只需 `ctx:Finish(data)`，大结果分批 `ctx:Yield`），既不阻塞 WoW 主线程，又能持续续期 `idle_timeout`。

### 3.1 调度与插入规则

游戏内 Lua 是原生拍卖行操作的调度入口。Agent 和 SDK 传递请求并等待脚本发放许可。新请求至少相隔 1 秒，并检查客户端拍卖行限流是否就绪。盯盘仍采用加权游标、配置节拍和查询失败退避。已经持有报价的购买确认属于同一笔交易，可在其有效期内接续，随后的请求继续遵守全局间隔。

| 顺位 | 操作 | 插入点和状态 |
|---|---|---|
| 1 | 购买、上架、撤单 | 先预留下一次发送机会，拦住后续读取。等当前原生读取结束后发放绑定订单和参数的短期许可。SDK 用新的 Bridge 命令提交，保留原有价格校验、回执和去重。 |
| 2 | 即时查询、本人挂单 | 等当前原生请求结束后发起。逐页请求在页与页之间让出机会。 |
| 3 | 全量导出 | 发起复制后等待 `REPLICATE_ITEM_LIST_UPDATE` 或超时。收到原生快照即释放请求槽，保留原始快照、当前索引和输出批次。 |
| 4 | 实时盯盘 | 有空闲机会时读下一项。写操作插入后，从原游标继续扫描。 |

全量导出的行处理和分批上传可以暂停。有待执行交易时优先让出光学传输带宽，交易结束后继续同一份快照。复制请求的 15 分钟冷却从实际发出开始计算。尚在等待游戏回包的请求必须等到匹配事件或超时，避免把同一组原生事件误配给另一操作。

网页命令队列优先领取当前 Agent 的交易。有支持该调度版本的脚本时，Agent 在导出流继续接收数据的同时也能把交易交给脚本。脚本负责判定真正的发出时刻。旧插件继续使用独占的导出流程。命令进入购买、上架或撤单确认后，结算不明时继续使用原订单 ID 核对回执。

---

## 4. `auction.read` 详细设计

### 4.1 实时状态：`State("status")`

固定位置数组：

```lua
-- [flags_mask, owned_count, replicate_cd_sec, watch_cycle_len, watch_cursor, watch_round, busy_op]
-- flags_mask 位定义:
--   bit0 (1)  = open            (AuctionHouseFrame:IsShown())
--   bit1 (2)  = busy            (当前存在进行中的 dump/scan/trade 事务)
--   bit2 (4)  = throttled       (not C_AuctionHouse.IsThrottledMessageSystemReady())
--   bit3 (8)  = watching        (高频盯盘已开启)
--   bit4 (16) = watch_paused    (盯盘因高优事务临时挂起)
--   bit5 (32) = replicate_ready (15 分钟全量 dump 冷却就绪)
-- busy_op: 0=idle, 1=dump, 2=scan, 3=owned/bids, 4=trade
```

第 8 至 10 槽为 `[dump_phase, dump_processed, dump_total]`，阶段依次为排队、等游戏回包、处理原生行和发送结果。处理进度以原生挂单行数计，快照空闲时这三个槽均为 `0`。

第 11 个槽位携带当前拍卖行种类，`0` 表示未知，`1` 表示联盟，`2` 表示部落，`3` 表示中立。Lua 在拍卖行打开时先匹配旧插件的中立子区域，再判断角色阵营。拍卖行关闭或信息无法读取时返回未知。Bridge 解码保持兼容，旧数组缺少该槽位时由 SDK 返回 `None`。

第 12 个槽位为 `auction_session`。同一游戏运行期内，每次打开拍卖行都会生成更大的会话值，关闭时返回 `0`。旧 Bridge 状态缺少该槽位时，SDK 返回 `None`。

第 13 个槽位为 `dump_schedule`，包含定时开关、所有者、执行状态、预计到期时间和配置版本。它随 FAST 状态被动上报，重载后即使拍卖行关闭也可读取。配置版本和开启、关闭回执一致，Agent 可识别早于回执的状态。

---

### 4.2 市场全量 Dump：`dump_market`（`HandleStreamCall("dump.market")`）

使用暴雪 15 分钟一次的 `C_AuctionHouse.ReplicateItems()` 全量拉取全服拍卖行快照，在 Lua 侧完成分帧预处理与聚合后流式推送。

`wow-ah` 的全市场扫描走 `SendBrowseQuery` 和 `RequestMoreBrowseResults`，逐页读取每个 `itemKey` 的最低价和总数量。要获取这类全市场摘要，调用 `scan_browse(max_pages=None)`，或在 Overlay 的「浏览拍卖行」中将页数上限设为「全部」。SDK 会确认服务器已返回全部浏览页。逐条挂单仍使用 `dump_market(mode="raw")`。

#### 入参规范
```json
{
  "mode": "aggregate",           // "aggregate" (默认推荐) | "raw"
  "top_levels": 5,               // aggregate 模式下每个 item_id 最多保留的最低价档位数 (0..20)
  "item_ids": null,              // 可选白名单 [item_id, ...]；null 表示全市场
  "min_qty": 1,                  // aggregate 按物品总数量过滤，raw 按挂单数量过滤
  "exclude_zero_buyout": true,   // 过滤仅竞价无一口价的拍卖单
  "exclude_pets": false,         // 是否过滤战斗宠物笼 (itemID == 82800)
  "batch_size": 150              // 每批最多回传的聚合商品条数，深度档较多时按字节预算提前分批 (raw 默认 250)
}
```

#### 执行流程与预处理
1. **前置校验与冷却保护**：
   - AH 未打开 → `ctx:Fail("UNREADABLE:ah_closed")`；
   - 已有导出事务 → `ctx:Fail("BUSY")`；
   - 距上次 `last_replicate_ts` 不足 `900s` → `ctx:Fail("REJECTED:replicate_cooldown:" .. retry_after_sec)`（不盲目触发暴雪限流）；
   - 等待统一的原生请求槽，盯盘暂时让出下一次发送机会。
2. **触发拉取**：
   - 调用 `C_AuctionHouse.ReplicateItems()` 后等待 `REPLICATE_ITEM_LIST_UPDATE`，首包超时为 90 秒。收到首包后，插件以 20 秒检测处理停滞。SDK 默认允许连续 120 秒无批次。
3. **分帧预处理（防卡死 / 防光学掉锁）**：
   - 收到 `REPLICATE_ITEM_LIST_UPDATE` 后读取 `total = C_AuctionHouse.GetNumReplicateItems()`；
   - `OnUpdate` 每帧最多读取 600 条。开始下一条前检查累计 4 ms 的读取预算。
   - 从索引 0 开始，使用 `C_AuctionHouse.GetReplicateItemInfo(idx)` 读取数量、最低出价、一口价与物品 ID。原始挂单的剩余时段由 `GetReplicateItemTimeLeft(idx)` 提供。
     - 过滤无效记录、`exclude_zero_buyout`、`exclude_pets`、白名单 `item_ids`；
     - **`mode == "aggregate"`**：按 `item_id` 聚合：
       - 沿用 `wow-ah` `FullScanner.lua` 的价格校准。将原生一口价及其除以数量的值分别与已盯盘商品的最低单件价比较，按对数距离投票。至少两票才记住计价口径，最多取十二票，平票按件计。证据不足时当轮按件计，后续轮次可重新校准。仅判为整组价时除以数量，最终向下取整到铜。
       - 从最低价起按件数累计，取覆盖 `ceil(总量 × 0.25)` 的价格为 `p25_price`，覆盖 `ceil(总量 × 0.50)` 的价格为 `median_price`。`l1_qty` 只计精确最低价的件数。
       - `depth_q25` 从最低价起将不高于当前档起始价 102% 的价格合并，档价为四舍五入到铜的数量加权均价。保留覆盖 25% 的整档，最多 32 档。`top_levels` 继续返回指定数量的精确低价档。
     - **`mode == "raw"`**：原始行格式为 `[item_id, count, buyout, min_bid, time_left]`。设置 `include_details=true` 时，末尾附加原生卖家名和跨服全名。原始快照的 `time_left` 保留原生时段。
4. **流式回传与收尾**：
   - 原始记录随扫描分批发送，聚合记录在扫描完成后分批发送。每帧最多调用一次 `ctx:Yield`，由 Layer 1 压缩并刷新 `idle_timeout`。
     ```lua
     -- aggregate 批次项格式: [item_id, min_unit_price, total_qty, auction_count, top_levels,
     --                          p25_price, median_price, l1_qty, depth_q25]
     -- top_levels 与 depth_q25 均为 [[单价, 数量], ...]
     ```
   - 末批调用 `ctx:Finish({ raw_count = total, item_count = n, elapsed_ms = ..., replicated_at = GetServerTime() })`；
   - 从发出复制请求时开始计算 15 分钟冷却。当前会话使用单调时间，`/reload` 后从账户 SavedVariables 中的服务器时间恢复。收到 `REPLICATE_ITEM_LIST_UPDATE` 后即释放原生请求槽，盯盘可恢复，快照继续按批次发送。
5. **传输完整性**
   - 队列积压时暂停发送新批次。等待复制事件、处理停滞和队列积压有独立的超时报错。当前 Layer 1 的 `CallStream` 批次走单次传输，SDK 按连续批次序号和结束汇总校验整份快照，发现缺失时抛出异常。

---

#### 游戏内定时快照

Agent 调用 `dump.schedule.start` 时提交 `owner` 和 `mode`。同一所有者重复开启会保留原定时进度。Lua 将开关与下次到期时间保存在 `WowDomainsDB`，每次从原生复制实际发起开始计 930 秒。到期后等待拍卖行打开、市场可识别、原生冷却结束，并通过统一调度进入复制。后续轮次直接由 Lua 触发，游戏保持拍卖行打开时可以在后台执行。

Agent 从 FAST 同步定时器状态。重连和开关回执丢失都由后续 FAST 状态恢复。网页点击开始或停止时，Agent 才发送对应的游戏命令。

快照通过 `dump.scheduled` 依次发送起始帧、数据批次和汇总帧。起始帧包含运行 ID、所有者、复制发起时的服、角色和拍卖行。SDK 校验相邻批次序号及汇总行数，Agent 接收完整快照后持久化上报。关闭定时器时，等待发送的请求被撤回，已经发起复制的一轮继续运行。

### 4.3 加权打散高频扫描：`watch_start` / `watch_stop` / `watch_status` + `Stream("book.depth")`

#### 控制面入参：`watch_start`（`HandleCall("watch.start")`）
```json
{
  "items": [
    { "item_id": 210781, "weight": 5, "kind": "commodity", "top_n": 20 },
    { "item_id": 210782, "weight": 3, "kind": "commodity", "top_n": 20 },
    { "item_id": 210783, "weight": 2, "kind": "commodity", "top_n": 15 },
    { "item_id": 212345, "weight": 1, "kind": "item", "item_level": 0, "item_suffix": 0, "top_n": 20 }
  ],
  "interval_ms": 1050,     // 基础扫描节拍，默认 1050ms（硬下限 >= 1000ms）
  "diff_only": false,      // true: 盘口无变化且未到 heartbeat_ms 时跳过推送；false: 每扫必推
  "heartbeat_ms": 10000,   // diff_only=true 时的强制保活推送间隔
  "include_details": true  // 附带原生结果行，Python SDK 默认开启
}
```
- **返回**：`{ started = true, item_count = 4, cycle_len = 11, est_cycle_sec = 11.55, schedule_preview = [...] }`
- 接受 1 至 64 个互不重复的物品 ID。每项权重为 1 至 5，`interval_ms >= 1000`。非法参数返回 `BAD_PARAMS`，拍卖行关闭时返回 `UNREADABLE`。
- 大清单可以使用紧凑条目 `[item_id, weight, kind, top_n, item_level, item_suffix, battle_pet_species_id]`，其中 `kind` 为 0（大宗商品）或 1（单件物品）。SDK 自动选择编码。
- 调用完成后可切回 `ReadOnly`，游戏后台持续推流。

#### 平滑加权打散算法（SWRR）

- `watch.start` 预先生成一轮完整排程。轮长为所有权重之和，每个物品每轮恰好出现其权重指定的次数。
- 先用平滑加权轮询生成排程，平票时优先选择与上一步不同的物品，其次选择较高权重。若相同物品在轮内或首尾仍然相邻，而且最高权重至多为轮长的一半，则按权重排序后依次填入奇数位和偶数位，消除环形相邻重复。权重超过一半时保留平滑加权轮询结果。
- 基础节拍为 1.05 秒，暴雪限流系统未就绪时延后发送。盯盘的回包等待与 `wow-ah` 一致，收到响应提示后给明细事件 0.4 秒，否则正常等待最多 4.5 秒。掉包或超时将节拍乘以 1.45，默认上限 4 秒。连续 6 次有效回包后乘以 0.88，逐步回到配置的基础节拍。连续失败时发送生命周期通知。
- 前台查询挂起盯盘，已发出的查询继续等待结果或超时。交易接管空闲查询槽时也挂起盯盘。前台操作结束后从保留的游标恢复。

#### 数据面输出：`Stream("book.depth", payload, { mode = "ordered", priority = "normal" })`
- **为什么必须是 `mode = "ordered"` 而非 `latest`？**  
  `wow-bridge` 的 `latest` 覆盖粒度是 `(nsId, topicId)`；多物品共用 `book.depth` 时若用 `latest`，队列中商品 B 会覆盖尚未发出的商品 A。使用 `ordered` 配合 1.05s 单步串行节流天然无积压，且在推送前检查 `WowBridge:GetStats().queuePackets > 64` 时可主动丢弃旧帧兜底背压。
- **线协议**：
  ```lua
  -- commodity (kind=0): [item_id, 0, server_ts, round_idx, total_qty, complete_flag, [[unit_price, qty], ...]]
  -- item      (kind=1): [item_id, 1, server_ts, round_idx, total_qty, complete_flag, [[auction_id, buyout, bid, qty, time_left, ilvl], ...]]
  ```
- `include_details=true` 时第八项为明细数组，否则第八项留空。商品保留前 `top_n` 条原生结果，再按单价排序，同价行保持原生次序及各自的拍卖编号和卖家。单件明细与第七项挂单逐行对应，附带卖家名、最低出价、原生物品签名和可用的剩余秒数。
- 第九项是查询发起时的 `[market_house, auction_session]`。关闭拍卖行后，Lua 保留旧盯盘请求的读槽，等到匹配的结果或原请求超时。失效会话的回包会释放读槽，但不会更新价格缓存、改动去重状态或推送给 Agent。新会话会重新建立盘口去重基线。
- 原生搜索结果事件只提供物品键。旧请求超时且同一物品已发起新请求后，Lua 无法从事件区分极晚到达的旧回包。Agent 以当前 FAST 中的市场和会话校验已推送的数据，处理传输期间的状态切换。
- `diff_only` 比较原生卖家和拍卖编号。剩余秒数按两次观测之间的经过时间比较，容许 3.5 秒的自然倒计时误差。

#### 辅助方法与事件
- **`watch.stop`**（`HandleCall`）：停止轮询并清空 `schedule`（幂等）。
- **`watch.status`**（`HandleQuery`）：同步返回 `{ watching, paused, interval_ms, cycle_len, cursor, round, pushed_frames, skipped_unchanged, items }`。
- **`ah.lifecycle`**（`Event`）：AH 打开/关闭、盯盘自动挂起/恢复、连续超时告警。

---

### 4.4 按需点查与自有清单（`HandleStreamCall`）

保留并实现以下按需一次性查询（均受 `ahBusy` 保护，执行期间自动挂起 `watch`）：

| Method | 入参 | 回传内容 | 用途 |
|---|---|---|---|
| `scan.commodity` | `{ item_id, max_tiers = 50, include_details? }` | `Finish` 返回按单价合并的数量。请求明细时另分批 `Yield({levels})` | 核对商品盘口和原生结果 |
| `scan.item` | `{ item_id, item_level?, item_suffix?, battle_pet_species_id?, max_results = 100 }` | 分批 `Yield` 拍卖编号、买断价、当前和最低出价、卖家、剩余时间、物品签名等字段 | 读取单件挂单 |
| `scan.browse` | `{ search_text?, filters?, category?, max_pages = 5 }`，`0` 表示全部页面 | 按页 `Yield` 物品键、最低价和总数量。结束报告 `complete` | 快速搜索或全市场浏览导出 |
| `owned.list` | `{ refresh = true }` | 分批 `Yield` 自有挂单 `[auction_id, item_id, qty, buyout_or_unit, bid, time_left, status]` | 压价检测 + **交易 `TIMEOUT_UNCERTAIN` 对账** |
| `bids.list` | `{ refresh = true }` | 分批 `Yield` 竞价列表 | 竞价跟踪 |

商品明细行采用 `[unit_price, qty, auction_id, total_owners, owners, time_left_seconds?]`。汇总位置数组前四项仍为 `[item_id, server_ts, total_qty, tiers]`。请求明细时，第五、第六项记录发送条数和所选价位的明细是否齐全。一次最多传输 1,000 条明细，汇总数量仍包含所选价格中的全部已读取数量。

字段与 `wow-ah` 的解码结果对齐。卖家名和数量保留游戏原生结果，单条商品结果可能包含多个卖家，名字列表也可能只覆盖一部分卖家。`wow-ah` 的卖家数字编号用于传输字典。原生拍卖编号由 `auction_id` 表示。商品时间采用 `wow-ah` 的 0 至 86,400 秒范围，未知时间留空。可用的剩余秒数与观测服务器时间相加，得到预计到期时间。 [Forever 拍卖行字段定义](https://github.com/Gethe/wow-ui-source/blob/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseDocumentation.lua)

`auction.read.on_sold()` 接收本角色的售出提示，提供物品名以及客户端附带的物品 ID、拍卖 ID。通知本身没有成交数量或金额。通过 SDK 下单、上架或撤单的回执由 `auction.trade.on_trade_settled()` 按 `order_id` 接收，上架回执的成功表示挂单已创建。

---

## 5. `auction.trade` 写操作与安全护栏

### 5.1 默认使用 `/wb9` 回车，可按操作启用 `WithHardwareClick`

| 场景 | 触发方式 | 所需上行次数 | 是否移动鼠标 | 是否弹暴雪确认框 |
|---|---|---|---|---|
| `cancel` / `buy.item` / 常规上架 | `trade.prepare` → 原生提交 | 2 次，由 SDK 发起 | 否 | 实机待验 |
| 上架触发 `needsConfirm` | `trade.prepare` → `post.*` → `post.*.confirm` | 3 次，由 SDK 发起 | 否 | 实机待验 |
| `buy.commodity`（暴雪两步锁价） | 客户端报价 → 购买确认 | 由 SDK 发起 | 报价时可选择启用 | 实机待验 |

> `Trade.lua` 的 `USE_HARDWARE_CLICK_FALLBACK` 支持按写入命令启用显式点击，SDK 调用方须传入 `allow_hardware_click=True`。客户端是否接受键盘触发、是否显示原生上架警告，均以实机验收为准。

### 5.2 统一前置护栏与异步终态契约

- **统一前置校验（任意一项不通过直接拒绝，绝不调用暴雪写 API）**：
  1. `AuctionHouseFrame` 已打开（否则返回 `UNREADABLE`）；
  2. 非战斗状态 `not InCombatLockdown()`（否则返回 `REJECTED`）；
  3. 校验短期许可与订单参数一致，预留期间盯盘暂停；
  4. 统一请求槽和客户端限流均允许发送（否则返回 `BUSY`）；
  5. **幂等去重**：检查 `order_id` 是否在最近 60s 已提交缓存中，若重复则直接返回原结果（防网络/超时误重发造成双倍买卖）。
- **两段式结果模型**：
  1. `HandleCall` 同步返回 `{ submitted = true, order_id, op, ... }` 作为提交回执。同步调用抛错时回执附带 `TIMEOUT_UNCERTAIN` 结算。
  2. Lua 监听暴雪异步回包事件（配 8s 兜底超时），收到后发送可靠 **`Event("trade.settled")`** 并释放 `ahBusy` 恢复 `watch`：
     ```json
     {
       "order_id": "ord_1764660001_1",
       "op": "buy.commodity",
       "ok": true,
       "reason": null,
       "item_id": 210781,
       "auction_id": null,
       "qty": 50,
       "unit_price": 12500,
       "total_price": 625000
     }
     ```

### 5.3 5 类原子写操作详细规范

#### ① 买大宗商品：`buy_commodity`
- **Python 顶层签名**：`buy_commodity(item_id, qty, max_unit_price, max_total_price=None, order_id=None, wait_settled=True, allow_hardware_click=False)`
- **Step 1 — `HandleStreamCall("buy.commodity.quote")`**（调用原生接口后异步等待报价）：
  - 入参：`{ item_id, qty, max_unit_price, max_total_price, order_id }`
  - 暂停盯盘并等待已发出的查询和拍卖行限流恢复。插件准备好后先返回 `{ ready_for_click = true }`，SDK 再发出独立的 `buy.commodity.start` 命令启动报价，随后调用 `buy.commodity.quote` 取结果。准备阶段与原生报价各有 8 秒期限。调用方也可显式开启 `allow_hardware_click`，改为由游戏内点击回调启动报价。
  - 使用 `C_AuctionHouse.StartCommoditiesPurchase(item_id, qty, max_unit_price)` 发起请求。收到 `COMMODITY_PRICE_UPDATED(unitPrice, totalPrice)` 后分别检查两个限价。开始请求前收到的价格事件不归属此订单。
    - WoW 在报价调用栈内报告插件拦截时，返回 `REJECTED:quote_client_blocked`。这一步没有提交购买确认。
    - 若不可用 → `CancelCommoditiesPurchase()` → `Fail("UNREADABLE:price_unavailable")`；
    - 超出单价或总价上限时拒绝并取消报价，余额不足时返回 `REJECTED:insufficient_funds`。
    - 校验通过后生成短期 `quote_token`（TTL 5s，绑定 `item_id / qty / unitPrice / totalPrice / order_id`），保持 `ahBusy` 锁并返回 `Finish({ quote_token, unit_price, total_price })`。重复的相同报价保留令牌和期限，发生变价时令牌失效。
- **Step 2 — `HandleCall("buy.commodity.confirm")`**（纯键盘回车硬件事件）：
  - 入参 `{ quote_token, order_id }`。
  - 核对令牌、订单、当前余额和可读取的 native 报价剩余时间后，按 Forever 原生购买窗口的方式直接确认已锁定报价。通用限流检查适用于启动报价。成功提交时返回 `{ submitted = true, order_id, unit_price, total_price }`。 [暴雪原生购买窗口](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_AuctionHouseUI/Shared/Blizzard_AuctionHouseBuyDialog.lua#L243)
  - `COMMODITY_PURCHASED` 的物品 ID 和数量都匹配时立即确认成功。Forever 原生购买窗口还使用无参数的 `COMMODITY_PURCHASE_SUCCEEDED`。插件只为当前已提交的大宗订单接收这条成功信号，短暂等待带明细的事件。若观察到原生购买窗口或物品、数量不匹配的事件，则仍需收到匹配的明细才确认成功。缺少订单关联信息的失败事件按 `TIMEOUT_UNCERTAIN` 报告。 [暴雪原生购买窗口](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_AuctionHouseUI/Shared/Blizzard_AuctionHouseBuyDialog.lua#L145)

#### ② 买单件物品：`buy_item`（`HandleCall("buy.item")`）
- **Python 顶层签名**：`buy_item(auction_id, expected_item_id, max_buyout, bid_amount=None, order_id=None, wait_settled=True)`
- **前置校验**：校验 `auction_id`、`expected_item_id` 与最新搜索缓存一致（防错买）、`amount <= max_buyout`、`amount <= GetMoney()`；
- **同步执行**：`C_AuctionHouse.PlaceBid(auction_id, amount)`（1 次键盘回车）；
- **异步终态** 匹配对应拍卖 ID 的购买或竞价通知，也可以由竞价缓存确认本人出价。缺少订单标识的拍卖行错误回报为 `TIMEOUT_UNCERTAIN`。 [暴雪生成的拍卖行事件定义](https://github.com/Gethe/wow-ui-source/blob/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseDocumentation.lua)

#### ③ 上架大宗商品：`post_commodity`（`HandleCall("post.commodity")` + 可选 `post.commodity.confirm`）
- **Python 顶层签名**：`post_commodity(bag, slot, expected_item_id, qty, unit_price, duration=2, min_unit_price=1, order_id=None, wait_settled=True)`
- **前置校验**：
  - `bag`、`slot` 可以一起传 `None`。插件在随身背包和材料包内选择第一个符合条件且单格数量足够的同 ID 堆叠。Overlay 默认走这条路径，勾选「指定背包格」后可手填两项。
  - `C_Container.GetContainerItemInfo(bag, slot)` 核验：`itemID == expected_item_id`、`stackCount >= qty`、`not isLocked`、`not isBound`；
  - `C_AuctionHouse.IsSellItemValid(itemLoc, false)` 为真；
  - `unit_price >= min_unit_price`（底价硬锁，防手滑少打零）；
  - `C_AuctionHouse.CalculateCommodityDeposit(item_id, duration, qty) <= GetMoney()`；
- **同步执行**：`local needsConfirm = C_AuctionHouse.PostCommodity(itemLoc, duration, qty, unit_price)`；
  - 若 `needsConfirm == true`：生成 `confirm_token`（TTL 5s），返回 `{ submitted = false, needs_confirm = true, confirm_token = ... }` → Python SDK 自动补发 `call("post.commodity.confirm", { confirm_token, order_id })` 调 `C_AuctionHouse.ConfirmPostCommodity(...)`；
  - 否则直接返回 `{ submitted = true, order_id }`；
- **异步终态** 插件在调用游戏上架接口前记录已有的自有挂单 ID。收到新的创建 ID 后，按物品与价格核对。大宗挂单已部分成交时可以用同 ID 的剩余挂单确认。收到完整的自有挂单列表但缺少创建 ID 时，需要找到唯一新增且物品、价格、数量均匹配的在挂记录，并确认原背包格正好扣除了本次提交数量。需要时在超时前查询一次自有挂单。无法确认时返回 `TIMEOUT_UNCERTAIN`。

#### ④ 上架单件物品：`post_item`（`HandleCall("post.item")`）
- **Python 顶层签名**：`post_item(bag, slot, expected_item_id, qty, buyout, bid=None, duration=2, min_buyout=1, order_id=None, wait_settled=True)`
- **前置校验**：同 `post_commodity`（核验 `bag/slot/expected_item_id`、`IsSellItemValid`、押金、`buyout >= min_buyout`）；
- **按物品 ID** 若随身背包内有多个符合条件的同 ID 物品，返回 `item_ambiguous`，由用户指定原背包格。
- **同步执行**：`C_AuctionHouse.PostItem(itemLoc, duration, qty, bid, buyout)`（若触发 `needsConfirm` 同样支持 `ConfirmPostItem`）；
- **异步终态** 与 `post.commodity` 一致。确认前复核原袋位物品，客户端提供 GUID 或物品链接时一并核对。

#### ⑤ 撤销挂单：`cancel`（`HandleCall("cancel")`）
- **Python 顶层签名**：`cancel(auction_id, expected_item_id=None, order_id=None, wait_settled=True)`
- **前置校验**：`C_AuctionHouse.CanCancelAuction(auction_id)` 为真；若传了 `expected_item_id` 则核对自有挂单缓存一致；
- **同步执行**：`C_AuctionHouse.CancelAuction(auction_id)`（1 次键盘回车）；
- **异步终态** 通过拍卖 ID 匹配 `AUCTION_CANCELED` 或 `AUCTION_HOUSE_SHOW_FORMATTED_NOTIFICATION` 的 `AuctionRemoved` 通知。撤单通知缺少拍卖 ID 时，插件在提交前须已读到同 ID 的有效自有挂单，并在通知后刷新列表。只有完整且可读的列表中已无该拍卖 ID，且没有观察到成交、过期或另一笔撤单的冲突信号，才发出成功回执。 [暴雪拍卖行事件](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseDocumentation.lua#L1202) · [通知类型](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseEnumsDocumentation.lua#L105)

### 5.4 批量写操作与 `TIMEOUT_UNCERTAIN` 对账规范
- **批量操作（如连撤 20 单、连挂 10 组）**：绝不在 Lua 单次 `HandleCall` 内循环；由 Python 侧按序逐条调用原子接口，每次等 `trade.settled` 且观察 `read.status.throttled == False` 后再发下一条。
- **`TIMEOUT_UNCERTAIN` 处理**：SDK 抛出强类型 `TradeUncertainError(order_id, op)`，调用方**严禁盲目重试**，必须通过 `read.owned_list()` + `inventory.items` / 金币变动 + 延迟到达的 `Event("trade.settled")` 核对真实结果后再决定是否补单。

### 5.5 Overlay 交易验证

在 WoW 中运行 `/wd start demo.auction.trade`，打开拍卖行，再切到 Overlay 的 **Auction → 交易**。表单覆盖大宗买入、单件买入或竞价、两类上架和撤单。金额以铜币填写。点击提交后，Overlay 通过 SDK 完成报价、需要的确认以及服务器回执等待。

同时只执行一个读取或交易请求。回执保留订单 ID 和服务器状态，切回 **查询与盯盘** 检查挂单或竞价时可再回到交易页查看。

---

## 6. 端到端闭环时序图

```mermaid
sequenceDiagram
    participant Py as Python 策略端
    participant D as wow-bridge-daemon
    participant Lua as domain.auction (Lua)
    participant AH as Blizzard C_AuctionHouse

    Note over Py,AH: 1. 15 分钟全量市场 Dump（按需）
    Py->>D: call_stream("dump.market", {mode="aggregate"})
    D->>Lua: /wb9 c ... dump.market
    Lua->>AH: ReplicateItems()
    AH-->>Lua: REPLICATE_ITEM_LIST_UPDATE (分帧 <=4ms 聚合)
    Lua-->>Py: Yield(batch 1..K) -> Finish(summary)

    Note over Py,AH: 2. 启动 1.05s 加权打散高频盯盘（之后切 ReadOnly 后台跑）
    Py->>D: call("watch.start", {items:[A:5, B:3, C:2, D:1], interval_ms:1050})
    Lua-->>Py: OK (cycle_len=11)
    Py->>D: SET_READONLY

    loop 每 1.05s 按 SWRR 打散序列纯下行推送
        Lua->>AH: SendSearchQuery(schedule[cursor])
        AH-->>Lua: COMMODITY_SEARCH_RESULTS_UPDATED
        Lua-->>Py: Stream("book.depth", top20)
    end

    Note over Py,AH: 3. 提交购买请求 -> 准备报价 -> 核对限价后确认 -> 恢复盯盘
    Py->>D: SET_INTERACTIVE -> buy_commodity(A, qty=50, max_price=12500)
    D->>Lua: buy.commodity.quote {prepare_hardware=true}
    Lua->>Lua: ahBusy=4 (自动暂停 watch，保留游标)
    Lua-->>Py: Finish({ready_for_click=true})
    D->>Lua: buy.commodity.start {order_id}
    Lua->>AH: StartCommoditiesPurchase(A, 50, max_unit_price)
    Lua-->>Py: CallResponse(OK, {started=true})
    D->>Lua: buy.commodity.quote {order_id, item_id, qty, limits}
    AH-->>Lua: COMMODITY_PRICE_UPDATED(12400, 620000)
    Lua-->>Py: Finish({quote_token, unit_price=12400})
    D->>Lua: /wb9 c ... buy.commodity.confirm {quote_token}
    Note right of Lua: 在 Enter 硬件事件中校验令牌并执行
    Lua->>AH: ConfirmCommoditiesPurchase(A, 50)
    Lua-->>Py: CallResponse(OK, {submitted=true, order_id})
    Py->>D: SET_READONLY
    AH-->>Lua: COMMODITY_PURCHASED(itemID, quantity) 或 COMMODITY_PURCHASE_SUCCEEDED
    Lua-->>Py: Event("trade.settled", {order_id, ok=true})
    Lua->>Lua: 释放 ahBusy -> 自动从原游标恢复 watch
```

---

## 7. Python SDK 顶层接口概览

```python
# --- auction.read ---
class AuctionRead(CapabilityBase):
    @property
    def status(self) -> AuctionStatusState | None: ...

    # 1. 15 分钟全量市场快照
    def dump_market(
        self,
        *,
        mode: Literal["aggregate", "raw"] = "aggregate",
        top_levels: int = 5,
        item_ids: list[int] | None = None,
        min_qty: int = 1,
        exclude_zero_buyout: bool = True,
        exclude_pets: bool = False,
        include_details: bool = True,
        batch_size: int | None = None,
        idle_timeout: float = 120.0,
    ) -> MarketDumpResult: ...

    # 2. 1.05s 加权打散高频盯盘（控制面 + 数据面）
    def watch_start(
        self,
        items: list[WatchItemSpec],   # item_id, weight(1..5), kind, top_n
        *,
        interval_ms: int = 1050,
        diff_only: bool = False,
        heartbeat_ms: int = 10000,
        include_details: bool = True,
    ) -> WatchStartResult: ...
    def watch_stop(self) -> None: ...
    def watch_status(self) -> WatchStatus: ...
    def on_book_depth(self, fn: Callable[[BookDepth], None]) -> Callable: ...

    # 3. 按需单次扫描与自有清单
    def scan_commodity(self, item_id: int, *, max_tiers: int = 50, include_details: bool = True) -> CommodityQuote: ...
    def scan_item(self, item_id: int, *, item_level: int = 0, item_suffix: int = 0, max_results: int = 100) -> list[ItemListing]: ...
    def scan_browse(self, search_text: str = "", *, max_pages: int | None = 5) -> list[BrowseEntry]: ...
    def owned_list(self, *, refresh: bool = True) -> list[OwnedAuction]: ...
    def bids_list(self, *, refresh: bool = True) -> list[BidAuction]: ...

    # 4. 事件订阅
    def on_lifecycle(self, fn: Callable[[AuctionLifecycleEvent], None]) -> Callable: ...
    def on_sold(self, fn: Callable[[AuctionSoldEvent], None]) -> Callable: ...
    def on_outbid(self, fn: Callable[[AuctionOutbidEvent], None]) -> Callable: ...


# --- auction.trade ---
class AuctionTrade(CapabilityBase):
    def buy_commodity(
        self,
        item_id: int,
        qty: int,
        max_unit_price: int,
        *,
        max_total_price: int | None = None,
        order_id: str | None = None,
        wait_settled: bool = True,
    ) -> TradeReceipt: ...

    def buy_item(
        self,
        auction_id: int,
        expected_item_id: int,
        max_buyout: int,
        *,
        bid_amount: int | None = None,
        order_id: str | None = None,
        wait_settled: bool = True,
    ) -> TradeReceipt: ...

    def post_commodity(
        self,
        bag: int | None,
        slot: int | None,
        expected_item_id: int,
        qty: int,
        unit_price: int,
        *,
        duration: Literal[1, 2, 3] = 2,
        min_unit_price: int = 1,
        order_id: str | None = None,
        wait_settled: bool = True,
    ) -> TradeReceipt: ...

    def post_item(
        self,
        bag: int | None,
        slot: int | None,
        expected_item_id: int,
        qty: int,
        buyout: int,
        *,
        bid: int | None = None,
        duration: Literal[1, 2, 3] = 2,
        min_buyout: int = 1,
        order_id: str | None = None,
        wait_settled: bool = True,
    ) -> TradeReceipt: ...

    def cancel(
        self,
        auction_id: int,
        *,
        expected_item_id: int | None = None,
        order_id: str | None = None,
        wait_settled: bool = True,
    ) -> TradeReceipt: ...

    def on_trade_settled(self, fn: Callable[[TradeSettledEvent], None]) -> Callable: ...
```

---

## 8. Phase 2 实机验收清单

以下项目需要连接实际拍卖行验证。

1. **硬件事件** 在 `_forever_` 用低价值物品逐项验证 `/wb9` 回车触发、原生警告、二次确认和结算事件。记录需要启用 `WithHardwareClick` 的命令。
2. **`dump.market` 全服实测**：核对处理期间的帧率、光学读取成功率、接收行数和冷却返回值。模拟遗漏批次，确认 SDK 报告数据不完整。
3. **`watch.start` 加权打散实测**：下发 `[A:5, B:3, C:2, D:1]`，实测 `ReadOnly` + 后台挂机 3 轮，验证节拍约 `1.05s`、每轮精确出现 `5/3/2/1` 次、轮内与跨轮零连续重复。
4. **并发互斥实测**：`watch` 运行期间穿插执行 `owned_list()` 与 `post.commodity` + `cancel`，验证 `watch` 自动挂起、事务零冲突、结束后从原游标自动续扫。
5. **异常护栏实测**：AH 关闭调用返回 `UNREADABLE`、`max_unit_price` 低于实价返回 `REJECTED:price_slippage`、`expected_item_id` 不匹配返回 `REJECTED:item_mismatch`、重复 `order_id` 幂等拦截。

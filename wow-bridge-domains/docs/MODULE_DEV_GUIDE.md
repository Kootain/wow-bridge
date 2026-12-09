# `wow-bridge-domains` 模块开发规范与冷启指南

> [!IMPORTANT]
> **这是一份持续演进的活文档（Living Document）—— 所有开发会话必须遵守两条纪律**：
> 1. **冷启必读**：开始开发任何新 Domain 或 Capability 前，先通读本文档与 [DESIGN.md](./DESIGN.md)，严格遵循结构规范与避坑清单。
> 2. **强制迭代回写**：每个模块在开发与实机联调过程中踩到的新坑、WoW 12.x API 怪癖、性能或协议经验，**在该模块交付前必须补充进本文档「第 5 节：实机避坑清单与经验库」**（注明日期、模块名、现象与解法），持续沉淀避坑资产，严禁只在聊天记录里一闪而过。

---

## 1. 架构红线与仓库对称规范

### 1.1 不可突破的 4 条红线
1. **严格单向依赖**。`wow-bridge-domains`（Layer 2）依赖 `wow-bridge`（Layer 1）。`wow-domains-daemon` 组合通用 `wb-daemon` 与 `wd-core`，游戏域语义全部留在 Layer 2。
2. **只做事实（Read）与原子操作（Write），严禁业务策略**：提供 `auction.trade.buy_commodity(item_id, qty, max_unit_price)` 等带护栏的原子能力，绝不在 Lua 中写价格策略、自动循环扫货或职业输出循环。
3. **零空闲开销**：未激活的 Capability 必须做到 **0 事件监听、0 定时器、0 `State` 槽、0 `GlyphModule` 像素、0 `dataTier` 占用**。
4. **全程支持无 `/reload` 热启停**：每个 Capability 的 `Mount(app)` 必须返回彻底的 `cleanupFn`，保证 `Unregister()` 后无残留帧、无泄漏事件、无活跃定时器。

### 1.2 Lua 与 Python 1:1 镜像目录规范

每个 Domain 独立成目录；每个 Capability 独立成文件：

```text
wow-bridge-domains/
├── addon/
│   ├── WowBridgeDomains_Core/                # [必需] 总控核心
│   ├── WowBridgeDomains_<Domain>/            # [独立可开关子插件] 必须以 WowBridgeDomains_ 开头
│   │   ├── WowBridgeDomains_<Domain>.toc     # 仅已实现/已开放发现的域才放 .toc！
│   │   ├── Domain.lua                        # 调用 WowDomains.RegisterDomain("<domain>", {...})
│   │   └── <Capability>.lua                  # 每个 Capability 独立一个文件
│   └── WowBridgeDomains_<Unbuilt>/README.md  # 未开发域仅保留目录与 README，严禁放 .toc
├── daemon/crates/
│   ├── wd-types/                            # 域状态与 IPC 类型
│   ├── wd-core/                             # 域解码、状态、查询缓存、写入仲裁
│   └── wd-daemon/                           # wow-domains-daemon 可执行入口
├── sdk/python/src/wow_domains/
│   ├── client.py                            # 单连接代理与域状态镜像
│   ├── base.py                               # CapabilityBase / DomainBase / 运行期依赖自检
│   ├── <domain>/
│   │   ├── __init__.py                       # <Domain>Domain 聚合门面（懒初始化各 Capability）
│   │   └── <capability>.py                   # 单个 Capability 强类型封装与 dataclass
│   └── tools/overlay.py                      # 置顶鼠标穿透实机验证 Overlay
├── examples/WowBridgeDomains_DemoApp/        # 0 业务 Lua 声明式实机联调插件
└── scripts/
    ├── install_addons.ps1                    # 自动只安装含 .toc 的子插件到 _forever_
    ├── verify_live.py                        # 命令行实机验证脚本
    └── run_overlay.py                        # 启动置顶实机验证 Overlay
```

---

## 2. 新增一个 Domain / Capability 的标准冷启清单

按以下 **6 步** 推进，每步可对照已有标杆模块（`WowBridgeDomains_Combat` / `WowBridgeDomains_Inventory` / `WowBridgeDomains_World`）：

### Step 1：切分 Capability 与确定原语
- 读写必须拆分（如 `auction.read` 与 `auction.trade`、`mail.read` 与 `mail.actions`），让只读应用绝不依赖写能力。
- 按最小够用原则为每个 Capability 声明 `tier`（`none` / `S` / `M` / `L` / `XL`）与 `combatProtected`（凡涉及 `GlyphModule` 或受保护框体必设为 `true`）。
- 若需大流量批量扫描（如拍卖行全盘扫描），平时声明 `tier = "S"`，扫描期间用 `WowDomains.BoostDomainTier(name, "XL")` 临时升档，结束调用 `WowDomains.ReleaseDomainBoost(name)` 回落。

### Step 2：编写 WoW Lua 子插件
1. **`.toc` 标准头**（必须照抄，保证归入游戏内 `WowBridge` 二级目录且不显示过期）：
   ```ini
   ## Interface: 16001, 16000, 120105, 120100, 120001, 120000, 110200, 110105, 11508, 11507, 40402, 30405, 38000, 50500
   ## Title: WowBridge Domains: <Domain>
   ## Notes: <一句话说明> (domain.<domain>).
   ## Version: 0.1.0
   ## Dependencies: WowBridge, WowBridgeDomains_Core
   ## Group: WowBridge
   ## X-Part-Of: WowBridge

   <Cap1>.lua
   <Cap2>.lua
   Domain.lua
   ```
2. **单个 Capability 文件标准模板（`<Capability>.lua`）**：
   ```lua
   local _, NS = ...
   NS = NS or {}

   local function getUtil()
       return _G.WowDomains and _G.WowDomains.Util
   end

   local MyCap = {}
   NS.MyCap = MyCap

   function MyCap.Mount(app)
       local Util = getUtil()
       local evFrame = CreateFrame("Frame")
       -- 1. 注册本能力所需的 WoW 事件 & 初始化缓存
       -- 2. 绑定 State / Event / Query / Call / CallStream / GlyphModule

       -- 3. 必须返回彻底清理函数（无 /reload 热卸载核心）
       return function()
           evFrame:UnregisterAllEvents()
           evFrame:SetScript("OnEvent", nil)
           -- 取消所有 C_Timer、解绑 DurationTextBinding、Unregister GlyphModule
       end
   end
   ```
3. **`Domain.lua` 标准注册**：
   ```lua
   local addonName, NS = ...
   if not _G.WowDomains then return end

   WowDomains.RegisterDomain("<domain>", {
       version = 1,
       addonName = addonName or "WowBridgeDomains_<Domain>",
       capabilities = {
           <cap1> = { tier = "S", combatProtected = false, mount = NS.MyCap.Mount },
       },
   })
   ```

### Step 3：接入 Rust 域守护进程与 Python SDK
1. 在 `wd-types` 定义域状态和事件字段。在 `wd-core` 的 `decoder/` 解码 Lua 线协议及 Glyph，并在状态仓库和订阅匹配中登记能力。跨进程载荷使用带字段名的 MessagePack Map。
2. 在 `sdk/python/src/wow_domains/<domain>/` 继承 `CapabilityBase`，声明域和能力 ID。`REQUIRED_CHANNELS` 保留给旧 `WowBridgeClient` 构造的通道检查。
   ```python
   class MyCap(CapabilityBase):
       DOMAIN = "<domain>"
       CAPABILITY = "<cap>"
       REQUIRED_CHANNELS = ("state",)
   ```
3. 使用 `_state()` 读取服务端镜像、`_on_domain_event()` 订阅域事件、`_query()` 转发共享查询、`_action()` 返回 `ActionResult`。保留 `@dataclass(frozen=True, slots=True)` 的公开字段，写入出现 `TIMEOUT_UNCERTAIN` 时先核对游戏状态。
4. `<domain>/__init__.py` 继承 `DomainBase`，以 `@property` 懒初始化各 Capability（避免用户只用某个轻量能力时误触发重型通道检查），并在顶层 `wow_domains/__init__.py` 导出。

### Step 4：补齐离线单测与可视化验证接入
1. 在 `wd-core` 补充 Lua 线协议与空表 `{}` 的解码回归。在 `sdk/python/tests/` 从命名状态和域事件验证类型映射、依赖异常及写操作错误码。
2. 将新能力加入 `examples/WowBridgeDomains_DemoApp/WowBridgeDomains_DemoApp.lua`（或对应示例 App）。
3. 在 `sdk/python/src/wow_domains/tools/overlay.py` 对应域 Tab 中接入实时展示，便于在游戏内肉眼核对。

### Step 5：部署与实机验收
```powershell
# 1. 跑全量离线单元测试
cargo test --manifest-path .\wow-bridge-domains\daemon\Cargo.toml --workspace
pytest .\wow-bridge-domains\sdk\python\tests -v

# 2. 部署插件组到 WoW _forever_
.\wow-bridge-domains\scripts\install_addons.ps1 -Flavor _forever_ -IncludeDemo

# 3. 启动正在验收的 wow-domains-daemon 后打开 Overlay
C:\Users\admin\anaconda3\envs\py313\python.exe .\wow-bridge-domains\scripts\run_overlay.py --tab <domain>
```
实机验收必检 4 项：
- 游戏插件列表正确归入 `WowBridge` 二级目录且非过期；
- Overlay 实时数值与游戏内画面一致；
- `/wd` 控制面热停用后 `/wb9 apps` 与 `/wb9 glyph` 彻底归零（无 `/reload`），Python 端立即触发 `CapabilityNotActiveError`；
- 热启用后无需 `/reload` 秒恢复。

### Step 6：回写经验库（不可跳过！）
在交付前，将本次开发/联调中遇到的任何新问题、API 特性或调试心得追加至本文件 **第 5 节**。

---

## 3. 原语选型与写操作安全契约

### 3.1 原语选型速查
| 数据/交互形态 | 选用原语 | 关键红线 |
|---|---|---|
| 高频最新快照（坐标、UI 状态、读条） | `State` | **一律用“位置数组 + Bitmask 位掩码”编码（严禁发长英文 Key dict）**；单槽必须 `< 200B`（硬上限 255B）；读缓存表、严禁每帧扫大表或放毫秒时间戳 |
| 低频变更但需新连客户端无上行拿到的元数据（如注册表、活跃能力清单） | `Stream(latest)` + 周期保活 | 使用 `DATA` 通道，变更即推并每 `2s` 重发。`wd-core` 消费 `Stream("registry")` 并将聚合结果同步到 Python 域镜像 |
| 不可丢失的离散事件（拾取、成交、施法） | `Event` | 高频事件（如 `BAG_UPDATE_DELAYED`）必须用 `Util.Debounce` 防抖；消费端检查 `ev.lost` |
| 本地立即可读的同步查询 | `HandleQuery` | 只能查客户端内存立即可得的数据；不可读时显式返回 `nil, "UNREADABLE"` |
| 需等暴雪服务器异步回包或分页扫盘 | `HandleStreamCall` (`CallStream`) | **凡发包等服务器事件的查询一律用 `CallStream`**（单批也可直接 `ctx:Finish(res)`），绝不阻塞游戏帧 |
| 有副作用的原子操作（交易/邮寄/使用/移动） | `HandleCall` | 资金/高危操作必用 `ctx:WithHardwareClick`；所有写操作入口检查 `InCombatLockdown()` |
| WoW 12.x Secret 定长单值（血量/冷却） | `GlyphModule(kind="rows")` | 必留 `maxRows >= 实际最大行数 + 1`；必实现 `onRebuild` 重填 Secret / 重绑 `DurationTextBinding` |
| WoW 12.x Secret 动态光环（Buff/Debuff） | `GlyphModule(kind="aura")` | 托管原生 `AuraContainer`；目标容器必须做切目标/死亡同步；消费端遵守 `True/False/None` 三态 |

### 3.2 写操作 5 条安全护栏
1. **强制护栏参数**：凡涉及花钱、移动、上架、寄信、使用的 `Call`，必须传 `expected_item_id`、`max_unit_price`、`max_total_price`、`expected_money` 等校验值，在 `validateFn` 里二次复验，不匹配直接返回 `REJECTED`。
2. **战斗锁定前置拦截**：非战斗限定操作统一检查 `Util.SafeBool(InCombatLockdown)`，战斗中直接返回 `{ error = "IN_COMBAT" }, "REJECTED"`。
3. **高危操作两阶段硬件点击**：使用 `ctx:WithHardwareClick(validateFn, execFn, { ttlSec = 8 })`。
4. **读写权限解耦**：写操作独立放在 `.trade` / `.actions` / `.craft` 切片中。
5. **禁止自动重试 `TIMEOUT_UNCERTAIN`**：SDK 暴露 `res.is_timeout_uncertain`，由 Layer 3 业务先通过只读查询对账后再决定是否重试。

---

## 4. 常用联调命令速查

- **游戏内总控**：`/wd`（打开控制面板）、`/wd status`、`/wd domains`、`/wd start <id>`、`/wd stop <id>`、`/wd stopall`、`/wd cap on|off <domain.cap>`
- **基座通道排查**：`/wb9 apps`（查注册命名空间与带宽档位）、`/wb9 glyph`（查画布尺寸）、`/wb9 glyph human | machine`（切人类可读字体肉眼核对画布内容）、`/wb9 diag`（查队列与丢包）
- **Overlay 快捷键**：`Alt + 1~5` 切域 Tab、`Alt + F9` 切穿透模式（智能穿透 / 完全穿透 / 交互模式）
- **Daemon 日志**：`%LOCALAPPDATA%\wow-bridge\logs\wow-bridge-daemon.log`

---

## 5. 实机避坑清单与经验库（持续迭代）

> **维护说明**：每次新增或修改模块完成实机验证后，按 `[YYYY-MM-DD] [模块] 标题` 格式追加新条目到对应分类下。

### 5.1 传输层与协议编解码（`wow-bridge` 契约）

- **[2026-12-03] [`Core.lua` / `AppManager.lua`] 通道收缩瞬间单分片 RPC 响应丢包与 Manifest 保活被周期流饿死**
  - **现象**：执行 `app.stop("demo.phase1")` 一次性卸载多个域插件时，`DATA` 通道从 `SUM(1139B)` 收缩至仅剩 `domain.core` 的 `S(131B)` 且 `AUX_ROI` 关闭；单分片 `CallResult`（`repeatCount=1` 且不进 SACK 缓存）在布局切换过渡帧丢失后直接触发 `TIMEOUT_UNCERTAIN`；同时 `CoreDomain.lua` 每 `2.0s` 推送 `Stream("registry")` 会反复清零 `Core.lua` 的 `2.5s` `elapsedManifestKeepalive`，导致过渡帧丢失的 Manifest 长时间无法靠保活恢复。
  - **解法**：
    1. Layer 1 `Queue:PackBlock` 通过 `repeatKey` 将重复副本分散到不同 `DATA` 块发送（真正跨帧时间分集）；
    2. Layer 1 `sendResponsePacket` 对单分片 `KIND_RESPONSE` 开启 `singleChunkRepeatCount=2`（`wb-proto` 重组器与 `UplinkArbiter` 自动去重），且 `elapsedManifestKeepalive` 仅在发出 Manifest 或 DATA 通道关闭时重置；
    3. Layer 2 `DomainRegistry:AcquireCaps / ReleaseCaps` 按域批量合并 `RebuildDomain`，避免启停多依赖 App 时连续多次卸载重装同一域。

- **[2026-12-03] [双层 IPC] 握手回放与运行时推送分别验收**
  - **现象** `Hello.defer_initial_replay` 关掉握手时的基座快照回放。当前基座在 `Manifest` 更新时仍向已连接客户端广播。Overlay 默认只开状态遥测和域推送，首次进入 Auction 页才订阅原始深度流。
  - **解法** 验收时同时检查握手后的帧和后续一次 Manifest 更新。纯域会话预期省掉原始 `StateFrame`、`Event`、`Stream`、`Glyph` 和 `AuxRoi` 推送，记录运行时 `Manifest` 及 Auction 页主动开启的 `book.depth`。低层往返可在同一 `dom.bridge` 上用 `ping()` 验证，`status()` 读取客户端已缓存的状态。

- **[2026-12-03] [Python SDK] 域镜像按连接、epoch 和版本对齐**
  - **现象** `domain.subscribe` 的应答后紧跟 `domain.snapshot`。重连后的连接身份会变，daemon 重启也会重新计数。限制推送频率或订阅部分域时，客户端可能跳过全局 `rev`。
  - **解法** 收到完整快照后整体替换镜像，后续按能力键合并 `domain.delta` 并应用 `removed`。断线后重新注册角色、绑定与订阅，使用新连接的首个快照恢复读取。比较两客户端数据时对齐 `epoch_id`、`rev` 和订阅范围。Overlay 的 50 ms 合并窗口允许画面短时滞后一帧。

- **[2026-12-03] [写锁与流式拍卖行] 短写入与长租约分别跟踪**
  - **现象** 普通 `domain.action` 由 daemon 排队并临时取得 Interactive 引用，拍卖行扫盘和商品报价需要底层 `CallStream`。短写入若在合并窗口内结束，Overlay 可能只显示初始和最终状态。
  - **解法** 使用 `domain.action` 执行非流式写入，含商品报价确认。流式阶段在同一连接内使用 `interactive_session()` 借用服务端租约。空闲时从 `ReadOnly` 发起单次写入，用零限流订阅采集 `core.write_lock` 增量，验证常规结束后 `interactive_refs` 归零且恢复 `ReadOnly`。断线由 daemon 清理未释放的租约。

- **[2026-12-02] [`auction.read`] 大批量 `CallStream` 需要控制队列并校验完整性**
  - **现象** 当前 Layer 1 为普通 RPC 响应缓存 SACK 分片，流式响应批次直接进入 DATA 队列。全量拍卖行快照一次入队会挤满这个队列。
  - **解法** `dump.market` 按帧读取并发送小批次，队列积压时暂缓生产。Python 校验批次序号和总行数，流中断时抛出异常。

- **[2026-12-02] [全领域 `FAST` 通道优化] 固定结构 `State` 改位置数组 + Bitmask、低频变长元数据改 `Stream(latest)` 保活**
  - **现象**：实机抓包发现 8 个 `State` 槽共占 `968 B`（`48×29` 格 / `192×116 px`），其中 **585 B（60%）全浪费在重复传输英文 Key 字段名**（如 `vitals_meta` Key 占 82%、`inventory.summary` Key 占 79%），另外低频的 `domain.core.caps`/`apps` 白占 221B `FAST` 面积。
  - **解法（方案 A + B 组合拳）**：
    1. **位置数组 + Bitmask**。固定 Schema 的 `State`（`hub` / `vitals_meta` / `casting` / `zone` / `nav` / `summary` / `auction.status`）用紧凑位置数组和位掩码编码。`wd-core` 负责线协议解码，Python 从 daemon 命名映射构建数据类。
    2. **低频变长元数据移出 `FAST`**。`domain.core` 的 `loaded_domains` / `active_caps` / `apps`（状态用整型枚举 `0..5`）走 `DATA` 通道 `Stream("registry", ..., mode="latest")`，变更即推并每 `2s` 重发，由 `wd-core` 合并到 `core.hub`。
    3. **收益**：全量 11 能力开启时 `FAST` 通道从 `968 B` 暴降至 `~130 B`（面积缩减 ~85%），彻底告别大色块。

- **[2026-12-02] [`domain.core`, `combat.casting`] `FAST` 通道单个 `State` 槽有 255 字节硬上限**
  - **现象**：基座 `Protocol.lua:177` 仅当 `#data <= 255` 时才写入该 `State` TLV，超限会被**静默丢弃且无报错**。当 `hub` 里同时塞入 11 个长字符串 `active_caps` 时总长度超 400B，外部永远收不到更新。
  - **解法** 每个 `State` 槽控制在 `< 200B`。固定结构使用位置数组与位掩码，高频文本字段控制长度。不定长列表使用 `Query`、`Stream` 或 `CallStream`，在 `wd-core` 中保留旧命名 Map 的解码兼容。

- **[2026-12-02] [MiniPack] Lua 空表 `{}` 可能解码成空 Map**
  - **现象** Lua 的 `active_caps = {}` 在 MiniPack 中可能表现为空 Map 或空数组。只匹配数组会漏掉空能力清单。
  - **解法** 在 `wd-core` 解码时将两种空集合归一为 `active_caps: []`，并为层间的 MessagePack 命名 DTO 验证该字段仍是空列表。

- **[2026-12-02] [`combat.vitals`] `GlyphModule` 的 `maxRows` 顶满会被标为 `complete = False`（`INCOMPLETE`）**
  - **现象**：`dom_v` 设 `maxRows = 3` 时，一旦同时存在 `player` + `target` + `focus` 共 3 行，虽然数据全读出来了，但 `wb-glyph` 因命中行数上限无法确认是否截断，直接标为 `INCOMPLETE`。
  - **解法**：任何 `GlyphModule(kind="rows")` 的 `maxRows` 必须设为 **`最大可能行数 + 1`**（如 `dom_v` 设 `maxRows = 4`）。

### 5.2 WoW 12.x（含 `_forever_`）API 与 Secret 怪癖

- **[2026-12-08] [`_forever_` / 全域单位名] `UnitName` / `UnitFullName` 仅返回首名，完整「姓 名」必须走 `GetUnitName(unit, false)`**
  - **现象**：`_forever_` 角色名为 `First Last`（如 `Kootain Sundowner`），实机验证 `UnitName("player")`、`UnitFullName("player")`、`UnitPVPName("player")` 均仅返回 `Kootain`，唯有 `GetUnitName("player", false)` 返回完整 `Kootain Sundowner`。
  - **解法**：所有域统一通过 `WowDomains.Util.SafeUnitName(unit)` 读取单位展示名（优先 `GetUnitName(unit, false)` 并剥离跨服 ` (*)` 后缀，Secret 透传路径同样优先 `GetUnitName`）。

- **[2026-12-08] [`wb-glyph` / `combat.log`] 暴雪灰字动词 `RGB(138)` 贴边与生僻字/繁体字空洞丢行**
  - **现象**：即使在原生「战斗记录 → 颜色」中关闭所有彩色标记和高亮，中文动词（`获得/消失/堆叠`）仍被硬编码渲染为 `RGB(138, 138, 138)`，紧贴 `wb-glyph` 原 `THRESHOLD = 128` 边缘；同时 `_forever_` 角色名带空格及 GB2312 字库外字符（如 `乚/噽/爾`）会画出非 `adv` 整数倍宽度的纯黑空洞，触发 `code == 0` 提前终止导致整行 `dom_clog` 丢弃。
  - **解法**：`wb-glyph/src/reader.rs` 将 `THRESHOLD` 降至 `80`，并实现像素级 `resync_after_gap`（遇 `code == 0` 或不可解字形后向前扫描至下一个经双重确认的精确 CRC 字形或 `§`，填入 `?` 占位符继续解码）；原生过滤器建议全开「显示括号」（`unit_braces`/`spell_braces`/`item_braces`）以隔离带空格角色名，并由 `social.group.match_wildcard_name` 还原带 `?` 的角色名。

- **[2026-12-07] [`combat.log`] `COMBAT_LOG_MESSAGE` `|K` 穿透、后台保活与 `ApplyFilterSettings` 保护弹窗**
  - **现象**：`_forever_` 实机验证中，注册 `COMBAT_LOG_EVENT_UNFILTERED` 会弹保护窗；`C_CombatLog.ApplyFilterSettings(...)` 即便脱战期也会弹保护窗；切回「综合」页签时 `Blizzard_CombatLog` 的 `OnHide` 会关闭过滤事件流；此外爆发期若直接覆写字形槽位会漏行，且 `RefilterEntries()` 会补发 `order == Enum.CombatLogMessageOrder.Oldest` 历史行。
  - **解法**：
    1. 改听无限制事件 `COMBAT_LOG_MESSAGE` 并透传其 `|K` 保护文本至 `GlyphModule("dom_clog")`（`WkGlyph.ttf` 实机已验证可清晰渲染且自动剥离 `|H` 超链接，同时忽略 `order == Oldest`）；
    2. Lua 侧维护 2048 容量内存 FIFO + 24 个屏幕字形槽位（`maxRows = 25`）+ `90ms` 单槽最小驻留时间，平时 1 帧直出、爆发平稳排空不覆写，配合单调递增 `seq` 由 `wd-core` 幂等去重并精确计算 `lost`；
    3. 严禁插件调用 `C_CombatLog.ApplyFilterSettings`，改由玩家在原生「战斗记录 → 设置」中配置过滤器并只读同步 `Blizzard_CombatLog_Filters` 元数据到 `State("log_filter")`；通过 1s 轮询 `C_CombatLog.SetFilteredEventsEnabled(true)` 在非「战斗记录」页签后台保活且不 hook 暴雪框体（零污染）。

- **[2026-12-07] [`combat.meter`] `C_DamageMeter` 战中 `session_id` 可读但聚合数值为 `SecretWhenInCombat`**
  - **现象**：`_forever_` 上 `C_DamageMeter.IsDamageMeterAvailable()` 返回 `true`；`GetAvailableCombatSessions()` 与 `DAMAGE_METER_COMBAT_SESSION_UPDATED(_, sessionID)` 战中可明文读取，而 `GetCombatSessionFromID/Type` 与 `GetCombatSessionSourceFromID/Type` 标注了 `SecretWhenInCombat = true`。
  - **解法**：在 `State("meter")`（`FAST` 通道）常驻上报 `current_session_id`、`last_completed_session_id` 与 `session_count` 供全时段无上行读取（且战中轮询防 `current_session_id` 回退）；聚合明细查询（`meter.session` / `meter.source` / `meter.summary`）在入口拦截战斗状态并返回 `UNREADABLE ("IN_COMBAT_SECRET")`，脱战后一次返回明文技能与目标拆分，`wd-core` 在战斗态切换、会话变更或重置时自动失效 `combat:meter.*` 查询缓存。

- **[2026-12-02] [`auction.trade`] 大宗购买的报价请求与已锁定报价确认使用不同流程**
  - **现象** 正常报价后的确认可能与拍卖行通用限流窗口重叠。对两步复用同一个限流检查会提前拒绝确认。相同的报价事件也可能重复送达。
  - **解法** 启动报价前等待通用限流恢复。确认时检查已有令牌和可读取的游戏报价倒计时，再按 Forever 原生界面调用 `ConfirmCommoditiesPurchase`。重复报价数据保持原确认期限，价格变化会使令牌失效。 [暴雪原生购买窗口](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_AuctionHouseUI/Shared/Blizzard_AuctionHouseBuyDialog.lua#L243)

- **[2026-12-02] [`auction.trade`] 大宗购买成功通知可能无参数**
  - **现象** Forever 原生购买窗口使用 `COMMODITY_PURCHASE_SUCCEEDED` 确认完成。只监听携带物品 ID 和数量的 `COMMODITY_PURCHASED` 会漏掉仅有无参数通知的成交。
  - **解法** 优先按物品 ID 和数量匹配成交。无参数成功事件仅用于当前已提交且未观察到冲突的大宗订单。 [暴雪原生购买窗口](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_AuctionHouseUI/Shared/Blizzard_AuctionHouseBuyDialog.lua#L145) · [事件定义](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseDocumentation.lua#L1320)

- **[2026-12-02] [`auction.trade`] 撤单有独立的 `AuctionRemoved` 通知**
  - **现象** `AUCTION_CANCELED` 携带拍卖 ID。原生通知的格式化变体可额外携带拍卖 ID，普通变体只携带通知类型。自有挂单的状态枚举只有 `Active` 和 `Sold`。
  - **解法** 先匹配携带拍卖 ID 的撤单信号。无 ID 的移除通知需要结合提交前的活动挂单，以及通知后完整列表中的消失来核对。 [暴雪事件定义](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseDocumentation.lua#L1202) · [通知类型](https://raw.githubusercontent.com/Gethe/wow-ui-source/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseEnumsDocumentation.lua#L105)

- **[2026-12-02] [`auction.read`] 同价商品需要保留原生结果才能核对卖家和到期**
  - **现象** 同一单价可有多条原生结果。合并成价格档后，卖家列表、拍卖编号和剩余秒数无法对应回原始行。
  - **解法** 保留价格档汇总，并单独返回原生明细，分页时继续读完最后选中的单价。卖家名单和数量使用原生字段，缺少精确秒数时保留未知状态。

- **[2026-12-02] [`domain.auction`] 全量复制、搜索索引与大宗商品确认签名**
  - **现象** 核对暴雪 API 定义与本地 `_forever_` 插件发现，复制结果从 0 开始，`GetReplicateItemInfo` 的第 17 项是物品 ID，剩余时段由 `GetReplicateItemTimeLeft` 读取。普通搜索明细从 1 开始。大宗商品购买确认接收物品 ID 和数量。
  - **解法** 两类扫描分别按各自的索引遍历。报价回包先校验单位价和总价，再按原生签名确认。[_暴雪生成的拍卖行 API 定义_](https://github.com/Gethe/wow-ui-source/blob/forever/Interface/AddOns/Blizzard_APIDocumentationGenerated/AuctionHouseDocumentation.lua)

- **[2026-12-02] [`combat.auras`] `CustomAuraContainerTemplate` 目标切换、取消目标与目标死亡不自动刷新**
  - **现象**：① 目标死亡或按 ESC 取消选中时，暴雪 `AuraContainer` 不清空死前/旧目标的按钮；② 从活目标 A 直接点选活目标 B 时，若同帧连续调 `SetUnit(nil)` + `SetUnit("target")`，C++ 层可能拒绝 `nil` 或将同帧变更合并跳过，导致一直残留目标 A 的光环。
  - **解法**：在 `PLAYER_TARGET_CHANGED` / `UNIT_HEALTH` / `UNIT_FLAGS` + `0.5s` 轮询中实现两帧强刷：当前帧先 `SetVisible(false)` + 合法空单位 `SetUnit("none")`，若目标存活则在下一帧（`C_Timer.After(0)`）再 `SetUnit("target")` + `SetVisible(true)`；目标消失或死亡时保持 `SetUnit("none")` + `SetVisible(false)`。

- **[2026-12-02] [`combat.cooldowns`] 12.x Secret 冷却渲染、GCD 探测与魔杖公共锁定**
  - **现象**：
    1. 战斗中 `C_Spell.GetSpellCooldown(id)` 的 `startTime`/`duration` 为 Secret，无法比较 `duration > 1.5`；
    2. 必须通过 `C_DurationUtil.CreateDurationTextBinding()` 绑定 `FontString`，且**必须配 `C_StringUtil.CreateSecondsFormatter()`**（不设 Formatter 实测不显示任何文字）；
    3. `_forever_` 客户端上 `61304` 永不报 `isActive == true`，且法术书里同一技能存在多个等级行；
    4. `isOnGCD` 仅在 `SPELL_UPDATE_COOLDOWN` 回调内可靠；使用魔杖「射击」时游戏会把大批无关技能报成 `isActive == 1, isOnGCD ~= 1`。
  - **解法**：脱战扫描法术书并按同名取最高等级去重；仅在 `SPELL_UPDATE_COOLDOWN` 内采信 `isOnGCD`；用 `LOCK_MIN = 5`（同帧新进冷却 `>= 5` 个）与 `ownDuration(id) == nil`（`GetSpellCooldownDuration(id, true)`）过滤魔杖公共锁定，并借其时长或 `isOnGCD` 技能时长驱动 `gcd` 行；平时每 `0.5s` 仅清理 `isActive == 0` 已结束项。

- **[2026-12-02] [`domain.core`] `PLAYER_LOGIN` 时 `GetRealmName()` 可能返回空字符串**
  - **现象**：角色登录瞬间刷新 `hubCache` 时 `GetRealmName()` 尚未就绪。
  - **解法**：增加 `GetNormalizedRealmName()` 兜底，并同时监听 `PLAYER_ENTERING_WORLD` 重新刷新静态角色缓存。

- **[2026-12-02] [`inventory.items`] Lua `pcall` 多返回值整体右移 1 位**
  - **现象**：`local _, count = pcall(GetGuildBankItemInfo, tab, slot)` 漏掉了第一个返回值 `ok`，导致 `count` 错拿成 `texture`。
  - **解法**：所有 `pcall(wowApi, ...)` 接多返回值时，第 1 位必须显式写 `ok`（如 `local okG, _, count = pcall(...)`）。

### 5.3 插件打包、游戏内 UI 与联调环境

- **[2026-12-03] [共享查询缓存] 用跨进程只读命中和事件失效验收**
  - **现象** 同一进程重复查询无法单独证明跨进程缓存命中。`verify_live.py --shared-cache` 显示 daemon 记录的 RTT，而端到端耗时包含 Python 和 IPC 开销。
  - **解法** 用 `verify_live.py --shared-cache` 从首个进程刷新 `bags.snapshot`，由子进程用 `cache_only` 验证 `from_cache` 和结果一致。测 IPC 总耗时时用第二个已连接进程计时。验证失效时保持 `inventory.items` 激活，在背包内挪动物品并等待 `inventory.changed`，然后在缓存 TTL 内验证 `cache_only` 返回 `CACHE_MISS`，随后刷新并核对新槽位。

- **[2026-12-02] [全插件 `.toc`] 归类到 `WowBridge` 二级目录与防过期**
  - **现象**：目录命名为 `WowDomains_*` 时在插件列表里平铺显示，不归入 `WowBridge` 折叠组；只写单一 `120001` 版本号在 `_forever_` 上可能提示过期。
  - **解法**：统一命名 `WowBridgeDomains_*` + `## Title: WowBridge Domains: ...` + `## Dependencies: WowBridge` + `## Group: WowBridge` + `## X-Part-Of: WowBridge` + 对齐 `WowBridge.toc` 的多版本 `## Interface` 列表。

- **[2026-12-02] [`WowBridgeDomains_Core/ControlPanel.lua`] 游戏内控制面动态高度布局**
  - **现象**：多行文本列表若写死下方偏移 `startY` 或将多行子文本锚定到卡片 `BOTTOMLEFT`，换行后会向上溢出压盖标题与其他区块。
  - **解法**：全部采用自上而下流式锚定，每次 `Refresh()` 用 `FontString:GetStringHeight()` 动态累加 `cursorY` 计算每个卡片高度和窗口总高度，且对长能力列表按域分组紧凑展示。

- **[2026-12-02] [实机联调环境] 拖动缩放 WoW 窗口后 `daemon` 可能停在 `Searching`**
  - **现象**：运行中拖动改变 WoW 窗口尺寸后，WGC 捕获尺寸变化可能导致信标失锁并持续 `Searching`。
  - **解法** 优先使用窗口化全屏（Borderless Windowed）。改变窗口大小后若持续失锁，重启当前使用的 `wow-domains-daemon.exe` 并在游戏内执行 `/reload`，观察信标重新进入 `Locked`。

- **[2026-12-08] [`_forever_` 实机] 副本内 `GetRaidTargetIndex(unit)` 返回 Secret Value、`/countdown` 触发 `START_PLAYER_COUNTDOWN`、行首团队标记图标不可在 UI 关闭**
  - **现象**：
    1. 副本内 `GetRaidTargetIndex(unit)` 返回 Secret Value，`Util.SafeNumOrNil` 会返回 `nil`；
    2. 玩家执行 `/countdown N` 触发的是 `START_PLAYER_COUNTDOWN` / `CANCEL_PLAYER_COUNTDOWN`，而非仅 `START_TIMER`；
    3. `_forever_` 战斗记录 UI 未提供关闭 `unitIcons` 的复选框，带标记单位作为行首来源时会在 `dom_clog` 渲染 14×14 图标贴图。
  - **解法**：
    1. `WowBridgeDomains_Social/Group.lua` 通过紧凑 `GlyphModule("dom_rt")`（每行 7 单位，覆盖 `player`/`party1..4`/`raid1..40`/`target`/`focus`）将 `GetRaidTargetIndex(unit)` 原始值直接 `SetText` 渲染，`wd-core` 解码回填 `members[].raid_target_icon` / `raid_targets` 并合成 `social.raid_target_changed`；`Boss.lua` 在 `dom_boss` 第 8 列同步导出 `boss1..5` 标记号。
    2. `WowBridgeDomains_Combat/Events.lua` 同时监听 `START_TIMER`、`START_PLAYER_COUNTDOWN`、`CANCEL_PLAYER_COUNTDOWN`（300ms 去重）。
    3. Layer 1 `wb-glyph/src/reader.rs` 对字段首字符要求精确后继/`§` 确认并在行首支持 `resync_after_gap` 跨过图标贴图，同时 `GlyphPanel.lua` 单列宽度上限提至 96 字符以防长战斗日志被裁切。

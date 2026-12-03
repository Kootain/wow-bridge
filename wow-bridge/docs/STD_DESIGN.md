# `wow-bridge` 官方标准事实层（`std`）设计思路

> **状态**：设计草案（Planned — 建议在新会话中基于已封版的 `wow-bridge` 基座独立实现）  
> **定位**：位于 `wow-bridge` 纯传输微内核正上方的**可选标准事实层（Standard Facts Layer）**，解决业务开发中的重复造轮子、Schema 碎片化与多插件重复采集问题，同时保持核心基座永远 0% 游戏语义。

---

## 1. 背景与要解决的问题

`wow-bridge` 核心基座刻意保持“完全不懂游戏本身”（纯光学总线 + 通用字形画布 + 安全上行）。这让基座非常稳定、解耦，但在上层业务开发时会带来三个实际痛点：

1. **大量重复样板代码**：每个业务插件都要重复写 `issecretvalue` 保护、`UnitHealth` / `AuraContainer` / `DurationTextBinding` 绑定、背包遍历；每个外部应用都要重复写 `GlyphModuleState.rows` 解析、时间后缀换算（`"12s"` / `"2.5m"`）和三态完整性判断。
2. **同一事实出现多种方言**：不同插件对“玩家速度”“Buff 层数”“剩余时间”的定义和单位各自为政，难以沉淀通用生态。
3. **多插件共存时的屏幕与带宽浪费**：若两个插件同时需要血量与 Buff，各自注册一份 `State` 和 `GlyphModule`，会导致 `FAST` 字节翻倍、`AUX_ROI` 屏幕面积翻倍、Lua 帧开销翻倍。

---

## 2. 总体架构：三层分离模型

借鉴 **微内核 + 标准库（Linux Kernel + glibc）** 思路，将系统明确分为三层：

```mermaid
flowchart TB
    L3["Layer 3: 业务插件 & 外部应用<br/>(AH监控 / 战斗辅助 / 钓鱼 / 自定义工具)<br/>只写专属业务逻辑，直接消费标准事实 + 收发业务专属原语"]
    L2["Layer 2: 官方标准事实层 (std: WowBridgeStd + StdView)<br/>一处采集、多方共享、唯一权威 Schema（按模块按需激活）"]
    L1["Layer 1: wow-bridge 基座微内核 (永远 0% 游戏语义)<br/>Color-Block 总线 + Glyph Canvas + 安全上行 + Localhost IPC"]

    L3 -->|"声明依赖标准模块 / 读取强类型事实"| L2
    L3 -->|"专属业务数据直接走原语"| L1
    L2 -->|"100% 仅调用公开原语，禁止任何私有后门"| L1
```

### 硬性架构红线

1. **严格单向依赖**：`std` 依赖 `wow-bridge`，**`wow-bridge` 核心（`addon/WowBridge/`、`daemon/`、`sdk/python` 核心客户端）永远不得反向依赖 `std`**。
2. **Rust Daemon 零改动**：`std` 100% 运行在 `wow-bridge` 现有公开原语（`State`、`Event`、`Query`、`GlyphModule`）之上，不向 Rust Daemon 注入任何游戏领域语义。暴雪 12.x / 13.0 调整游戏 API 时，仅更新 `std` 层即可，无需重编发布 Daemon。
3. **只输出客观事实（Facts），绝不包含策略（Policy）**：例如提供 `vitals.hp = 372, complete = True`、`auras.has_player_buff("奥术智慧") -> True | False | None`，绝不包含 `should_heal()` 或职业输出逻辑。

---

## 3. 工程实现形态（三件套）

### 3.1 仓库组织建议（同仓物理隔离）

建议初期放在 `wow-bridge` 仓库内独立目录，既保持版本同步与文档一体，又保持严格物理隔离：

```text
wow-bridge/
├── addon/WowBridge/               # Layer 1: 纯传输基座（零游戏语义）
├── daemon/                        # Layer 1: Rust Daemon（零游戏语义）
├── sdk/python/                    # Layer 1: 通用 Python SDK
└── std/                           # Layer 2: 官方标准事实层（可选安装）
    ├── addon/WowBridgeStd/        # 标准 Lua 导出插件（## Dependencies: WowBridge）
    │   ├── WowBridgeStd.toc
    │   ├── Core.lua               # 模块注册表、引用计数开关、/wbstd、SafeNum/SafeStr 工具
    │   └── Modules/
    │       ├── Player.lua         # 非 Secret 基础角色状态 -> State("player")
    │       ├── Vitals.lua         # 12.x Secret 血量/能量 -> GlyphModule("std_v", rows)
    │       ├── Auras.lua          # player/target Buff & Debuff -> GlyphModule("std_a", aura)
    │       ├── Bags.lua           # 背包空位/金币 -> Query + Event
    │       └── Cooldowns.lua      # (二期) GCD + 技能冷却 -> GlyphModule("std_cd", rows)
    ├── python/                    # 或作为 sdk/python 的可选子模块 wow_bridge.std
    │   └── ...                    # StdView 薄解析包装层（复用已有 Client，不新建 IPC 连接）
    └── tests/                     # Lua 导出 <-> Python 解析跨语言 Schema 一致性测试
```

### 3.2 插件侧（`WowBridgeStd`）核心机制：按需启用，不用即 0 开销

为避免未使用的模块白白占用屏幕像素和通道带宽，`WowBridgeStd` 采用**启动期声明式按需激活**：

1. **命名空间**：固定注册为 `"wb.std"`（仅在至少有 1 个模块启用时注册，0 模块时自动 `Unregister()` 做到零占位）。
2. **两种启用入口（统一引用计数去重）**：
   - **业务插件依赖声明（推荐）**：
     ```lua
     -- 多个业务插件同时声明同一模块时，内部引用计数去重，屏幕上永远只画一份！
     local token = WowBridgeStd.Enable("player", "vitals", "auras")
     -- 业务插件停用时归还引用，计数归零自动注销对应模块并收缩画布：
     WowBridgeStd.Release(token)
     ```
   - **纯外部应用聊天框开关（0 行 Lua 开发体验）**：
     ```text
     /wbstd status
     /wbstd enable player vitals auras
     /wbstd disable auras
     ```
     持久化保存在 `WowBridgeStdDB`，适合完全不想写 Lua 的外部 Python 脚本直接开箱消费。
3. **公共 Lua 防御工具导出**：`_G.WowBridgeStd.Util` 统一提供 `IsSecret`、`SafeNum`、`SafeStr`、脱战延迟队列等基础工具，消除上层插件重复样板。

### 3.3 应用侧（Python `StdView`）：复用连接的薄解析层

`StdView` **不是**一个新的通信客户端，而是挂载在现有 `WowBridgeClient` / `AsyncWowBridgeClient` 之上的强类型视图层：

```python
from wow_bridge import WowBridgeClient
from wow_bridge.std import StdView

with WowBridgeClient(client_name="my-app") as client:
    std = StdView(client)          # 复用同一条 IPC 连接，自动订阅 "wb.std" 与对应 Glyph mod_id
    biz = client.app("my.biz")     # 业务专属命名空间照常并行工作

    # 1. 零阻塞强类型读取
    p = std.player                 # PlayerState(combat=False, moving=False, mounted=False, speed=0.0, zone="奥格瑞玛", ...)
    v = std.vitals                 # VitalsState(hp=372, hp_max=372, mp=240, available=True, complete=True)
    a = std.auras                  # AuraState(player_buffs=(...), target_debuffs=(...), available=True, complete=True)

    # 2. 内置三态语义辅助方法（True=确定有 / False=确定没有 / None=当前不可用或遮挡未知）
    has_int = std.auras.has_player_buff("奥术智慧")

    # 3. 标准化只读查询
    bag = std.bags.summary()       # BagSummary(free=13, total=20, copper=123456)
```

`StdView` 核心职责：
- 将原始 `dict` 和 `GlyphModuleState.rows` 解析为统一单位、带类型标注的 `dataclass`（例如把 `"12s"` / `"2.5m"` / `"1h"` 统一转成 `remaining_sec: float | None`）；
- 把 `glyph_available` 与 `mod.complete` 统一封装为安全的三态语义，防止业务层误把遮挡/截断当作“Buff 已消失”；
- 若未来有 TypeScript / Go / Rust 消费端，只需照同一份 `"wb.std"` Schema 写一份薄解析层，Lua 导出端 `WowBridgeStd` 完全复用。

---

## 4. 模块规划与分期路线

### 第一期（MVP — 高频最通用核心）

| 模块名 | 底层原语 | 导出内容 |
|---|---|---|
| `player` | `State("player")` (`FAST`) | `combat`, `moving`, `mounted`, `speed`（码/秒）, `zone`, `map_id`, `pos_x`, `pos_y`, `facing`, `target_exists`, `casting` |
| `vitals` | `GlyphModule("std_v", kind="rows")` | 穿透 12.x Secret 的 `player` / `target` 血量与主资源值（附带 `onRebuild` 自愈与 `FAST` 可读上限合并） |
| `auras` | `GlyphModule("std_a", kind="aura")` | `player`（`std_pb` / `std_pd`）与 `target`（`std_tb` / `std_td`）的名称、层数、剩余时间 |
| `bags` | `HandleQuery` + `Emit` | `bags.summary`（空位/总格数/金币）、`bags.item_count`（按 itemID 查询）及 `bags.changed` 变更事件 |

### 第二期（进阶战斗模块）

| 模块名 | 底层原语 | 导出内容 |
|---|---|---|
| `cooldowns` | `GlyphModule("std_cd", kind="rows")` | 公共冷却（GCD）+ 冷却中主动技能列表（复用 12.x `DurationTextBinding` + 魔杖公共锁定识别 + 战斗外法术书扫描） |

---

## 5. 与成品发布形态的协同

为兼顾“多应用共享同一份 `wow-bridge` + `WowBridgeStd` 通道”与“最终用户双击即用”的发布体验，推荐配套采用 **Sidecar 自动拉起模式**：

- 业务应用（Python 或其他语言）打包发布时内置 ~5MB `wow-bridge-daemon.exe`；
- SDK 初始化时支持 `auto_start=True`：检测到已有运行中的 `daemon.json` 直接复用，否则后台静默拉起内置 Daemon；
- Daemon 支持可选 `--idle-exit <sec>` 参数，所有应用退出后自动回收；
- 远期若整合为统一桌面产品套装，现有 `wb-daemon` Rust crate 可直接嵌入 Tauri 主进程，现有 `std` 与业务代码零重构浪费。

---

## 6. 实施前置清单（供新会话直接开工）

1. 在新会话中先阅读 `docs/DEVELOPER_GUIDE.md` 与 `addon/WowBridge/Core.lua` / `GlyphPanel.lua` 公开接口。
2. 敲定第一期 4 个模块（`player` / `vitals` / `auras` / `bags`）的精确字段名、单位、`mod_id` 与版本字段。
3. 实现 `std/addon/WowBridgeStd/` + `StdView`（同步 + 异步）+ 跨语言离线测试 + 真实 WoW 12.x 实机验证（含两插件并发 `Enable`/`Release` 引用计数测试）。

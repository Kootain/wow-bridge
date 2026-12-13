# 团本助手数据底座协议与能力规格书（`RAID_DATA_PROTOCOL` v1.0）

> **状态**：契约冻结（Contract Frozen — 供 Layer 3 业务团队与底座团队并行开发）  
> **适用底座**：`wow-bridge`（Layer 1） + `wow-bridge-domains`（Layer 2）  
> **目标游戏环境**：WoW 12.x / `_forever_`（Secret Value 体系，全程 **ReadOnly 零上行** 消费）  
> **面向团队**：战中提醒引擎组、战术板组、赛后复盘分析组、桌面 Overlay / UI 组

---

## 1. 总体数据架构与分工边界

团本助手底层采用 **「实时双源 + 赛后文件真值」** 的最小占屏架构，明确弃用全屏 40 人 `AuraContainer`：

```mermaid
flowchart TB
    subgraph WoW["WoW 12.x / _forever_ 客户端"]
        Addon["WowBridge + WowBridgeDomains 插件组<br/>(纯只读采集，零上行操作)"]
        LogFile["本地日志文件<br/>Logs/WoWCombatLog-*.txt<br/>(由独立纯 Lua 插件自动 /combatlog)"]
    end

    subgraph Daemon["wow-domains-daemon.exe (127.0.0.1:19730)"]
        L1["wb-daemon<br/>光学捕获 + wb-glyph 解码"]
        L2["wd-core<br/>域状态镜像 / 事件分发 / 查询缓存"]
        L1 --> L2
    end

    subgraph L3["Layer 3 团本助手各子系统（并行开发）"]
        Alert["战斗中提醒引擎<br/>(Boss 监控 + 实时日志状态机 + 语音/弹窗)"]
        Board["战术板模块<br/>(编队排表 + 减伤/打断时间轴 + 实时勾划)"]
        Post["赛后分析引擎<br/>(机制逆向 + 灭团多米诺归因 + 计划对账)"]
    end

    Addon -->|"Color-Block + 小面积 Glyph"| L1
    L2 -->|"domain.snapshot / delta / event / get"| Alert
    L2 -->|"domain.snapshot / delta / event"| Board
    L2 -->|"combat.meter + boss_alert + group"| Post
    LogFile -->|"脱战后本地解析（0 屏幕占用）"| Post
```

### 1.1 数据能力现状与交付状态总览

| Domain / 能力 | 通道形态 | 屏幕像素占用 | 底座状态 | 主要服务模块 |
|---|---|---|---|---|
| `core.registry` (`core.hub`) | `State` + `Stream` | 极小（常驻） | **✅ 已就绪** | 全局（角色名、战斗态、能力激活态） |
| `world.zone` | `State` | 0（FAST） | **✅ 已就绪** | 战术板/复盘（副本、难度识别） |
| `combat.vitals` | `State` + 3 行 Glyph | 极小 | **✅ 已就绪** | 提醒（自身/目标/焦点血蓝、次级资源） |
| `combat.auras` | 5 组 `AuraContainer` | 极小（仅本人+目标） | **✅ 已就绪** | 提醒（自身点名剩余秒数、目标精准层数） |
| `combat.casting` | `State` + `Event` | 0（FAST） | **✅ 已就绪** | 提醒（自身/目标读条与打断） |
| `combat.cooldowns` | 21 行 Glyph | 小 | **✅ 已就绪** | 提醒（自身 GCD、技能、饰品与动作条药水 CD） |
| `combat.meter` | `State` + `Event` + `Query` | 0 | **✅ 已就绪** | 赛后（脱战 11 类统计 + `is_avoidable`/`is_deadly`） |
| `character.profile` | `Query` + `Event` | 0 | **✅ 已就绪** | 全局（自身职业、专精、天赋、装备、急速） |
| `inventory.items` | `Query` + `Event` | 0 | **✅ 已就绪** | 全局（自身背包消耗品余量） |
| `combat.log` | `State` + `Event` + 滚动 Glyph | 小（固定 29 行） | **✅ 已实现（待实机验收）** | 提醒/战术板（全团光环/大招/死亡/Boss 平 A 与小怪读条） |
| `combat.events` | `Event` | 0 | **✅ 已实现（待实机验收）** | 提醒/战术板/赛后（遇敌、Boss 黄字/喊话、`/countdown`） |
| `combat.boss` | `State` + 5 行 Glyph + Boss `AuraContainer` | 小（**非 Boss 战 0 像素隐藏**） | **✅ 已实现（待实机验收）** | 提醒/战术板（`boss1..5` 血量、能量、一仇、读条、光环） |
| `social.group` | `State` + `Event` + `Stream(latest)` + `Query` | **0（纯只读）** | **✅ 已实现（待实机验收）** | 战术板/提醒/赛后（40 人编队、小队、职责、标记、就位） |
| 本地 `WoWCombatLog-*.txt` | 磁盘文件 | **0** | **外部直读** | 赛后分析主真值（全量 `spellID`、`GUID`、毫秒时间、高级字段） |

---

## 2. 统一接入方式与核心契约

### 2.1 连接发现与订阅

- **守护进程发现文件**：`%LOCALAPPDATA%\wow-bridge\daemon.json`（默认 TCP `127.0.0.1:19730` + Bearer token）。
- **Python 客户端推荐入口**：
  ```python
  from wow_domains import WowDomainsClient

  with WowDomainsClient(
      client_name="raid-assistant",
      domains=["core", "world", "combat", "social"],
      include_events=True,
      low_level=False,  # 仅订阅高层域协议，关闭冗余低层通道
  ) as dom:
      ...
  ```
- **跨语言直连协议（Rust / Go / TS / C# 等）**：复用 Layer 1 TCP 帧协议的 `Ext` 通道：
  - 订阅请求：`ExtRequest("domain.subscribe", { "domains": ["core", "world", "combat", "social"], "include_events": true, "push_min_interval_ms": 0 })`
  - 状态推送：`ExtEvent("domain.snapshot", DomainStatePayload)`（首次与重连全量）及 `ExtEvent("domain.delta", DomainStatePayload)`（增量 + `removed`）
  - 事件推送：`ExtEvent("domain.event", DomainEventEnvelope)`
  - 按需查询：`ExtRequest("domain.get", { "domain": "...", "capability": "...", "method": "...", "params": {}, "cache_policy": "default" })`

### 2.2 统一信封格式

**状态快照 / 增量（`domain.snapshot` / `domain.delta`）**：
```json
{
  "epoch_id": 3,
  "rev": 142,
  "updated_at_ns": 1733642000123456789,
  "core": { "hub": { ... } },
  "world": { "zone": { ... } },
  "combat": { "vitals": { ... }, "auras": { ... }, "boss": { ... }, "log": { ... }, "meter": { ... } },
  "social": { "group": { ... } },
  "removed": ["combat.boss"]
}
```
> **断线 / `/reload` 对齐规则**：收到 `domain.snapshot` 时整体替换本地镜像并记录 `epoch_id` 与 `rev`；忽略 `rev < local_rev` 或 `epoch_id != local_epoch` 的旧增量。

**离散事件信封（`domain.event`）**：
```json
{
  "event": "combat.boss_alert",
  "domain": "combat",
  "capability": "events",
  "seq": 18,
  "lost": 0,
  "received_at_ns": 1733642001234567890,
  "data": { ... }
}
```

### 2.3 三态完整性契约（所有基于 Glyph 光学穿透的模块必须遵守）

凡包含 `available` 与 `complete` 的状态（`combat.vitals`、`combat.auras`、`combat.cooldowns`、`combat.boss`、`combat.log`）：
- `available == false`：画布不可读（切屏/遮挡/未校准）→ **未知（`None`）**，不得误判“技能已就绪”或“Debuff 已消失”。
- `available == true && complete == false`：部分行被遮挡或触及 `maxRows` 上限 → **已读出的条目可信，未出现的条目视为未知（`None`）**。
- `available == true && complete == true`：全量可信 → 未出现即确定不存在（`False`）。

### 2.4 时间基准与对轴契约

底座存在两类时间戳，**切勿混用**：
1. **`received_at_ns`（u64）**：Rust 守护进程收到/解出帧时的本机单调时间（纳秒），包含渲染与排队延迟。
2. **`wow_ms`（i64，单位毫秒）**：事件**在 WoW 游戏客户端真正触发那一帧**通过 `GetTime()` 采集的相对毫秒时间（消除 `combat.log` 爆发排队抖动）。
   - **战斗对轴规则**：收到 `combat.encounter(phase="start")` 时记下 `wow_ms_0`；此后所有事件的战斗相对秒数为 `(event.wow_ms - wow_ms_0) / 1000.0`，可直接与 `WoWCombatLog.txt` 中 `ENCOUNTER_START` 锚点精确对轴（误差 ≤ 1 帧 ~16ms）。

---

## 3. 实时状态协议（`domain.snapshot` / `domain.delta`）

### 3.1 `core.hub`（✅ 已就绪）

```json
{
  "schema_ver": 1,
  "character": "角色名",
  "realm": "服务器名",
  "combat": false,
  "ui": { "ah": false, "mail": false, "bank": false, "warband_bank": false, "guild_bank": false, "merchant": false, "profession": false, "trade": false },
  "loaded_domains": ["core", "combat", "world", "social"],
  "apps": { "raid-helper": { "state": "RUNNING", "deps_ok": true } },
  "active_caps": ["combat.vitals", "combat.auras", "combat.boss", "combat.log", "combat.events", "combat.meter", "social.group", "world.zone"]
}
```
- **用途**：把 `combat.log` 简短模式里的 `[你]` / `[你的]` 映射为 `hub.character`；判断所需能力是否就绪。

---

### 3.2 `world.zone`（✅ 已就绪）

```json
{
  "map_id": 230,
  "zone": "熔火之心",
  "subzone": "拉格纳罗斯之巢",
  "instance_name": "熔火之心",
  "instance_type": "raid",
  "difficulty_id": 9,
  "resting": false,
  "indoors": true
}
```
- `instance_type` 枚举：`"none" | "party" | "raid" | "pvp" | "arena" | "scenario" | "neighborhood"`。
- **用途**：自动切换当前副本战术板与 Boss 规则集。

---

### 3.3 `combat.vitals`（✅ 已就绪）

```json
{
  "combat": true,
  "player_dead": false,
  "target_exists": true,
  "target_dead": false,
  "target_hostile": true,
  "target_name": "拉格纳罗斯",
  "focus_exists": false,
  "power_type": 0,
  "shapeshift_form": 0,
  "secondary_power_type": -1,
  "secondary_power": null,
  "secondary_power_max": null,
  "pet_exists": false,
  "pet_dead": false,
  "player": { "hp": 12450, "hp_max": 14000, "power": 8200, "power_max": 10000 },
  "target": { "hp": 845000, "hp_max": 1000000, "power": 65, "power_max": 100 },
  "focus": null,
  "available": true,
  "complete": true
}
```

---

### 3.4 `combat.auras`（✅ 已就绪，仅 `player` + `target`）

```json
{
  "player_buffs": {
    "available": true,
    "complete": true,
    "entries": [
      { "name": "奥术智慧", "stacks": null, "remaining_sec": 1740.0, "remaining_text": "29m" }
    ]
  },
  "player_debuffs": {
    "available": true,
    "complete": true,
    "entries": [
      { "name": "活化炸弹", "stacks": 2, "remaining_sec": 6.4, "remaining_text": "6.4s" }
    ]
  },
  "target_buffs": { "available": true, "complete": true, "entries": [] },
  "target_debuffs": { "available": true, "complete": true, "entries": [] },
  "target_own_debuffs": { "available": true, "complete": true, "entries": [] },
  "available": true,
  "complete": true
}
```
- **用途**：精准监控**本人**点名倒计时/层数与当前目标精确光环（不扩展至 `raid1..40`）。

---

### 3.5 `combat.casting` & `combat.cooldowns`（✅ 已就绪）

- **`combat.casting`**：`casting`, `channeling`, `empowered`, `spell_id`, `spell_name`, `start_ms`, `end_ms`, `elapsed_ms`, `remaining_ms`, `total_cast_ms`, `not_interruptible`, `is_trade_skill`, `target_casting`, `target_channeling`, `target_spell_id`, `target_spell_name`, `target_not_interruptible`。
- **`combat.cooldowns`**：
  ```json
  {
    "gcd_remaining_sec": 0.8,
    "gcd_remaining_text": "0.8s",
    "spells": [
      { "kind": "spell", "tag": "45438", "spell_id": 45438, "item_id": null, "name": "寒冰屏障", "remaining_sec": 182.0, "remaining_text": "3.0m", "charges": null },
      { "kind": "item", "tag": "i:13446", "spell_id": null, "item_id": 13446, "name": "特效治疗药水", "remaining_sec": 45.0, "remaining_text": "45s", "charges": null }
    ],
    "available": true,
    "complete": true
  }
  ```

---

### 3.6 `combat.log` 状态（🔧 增强冻结）

对应 `domain.combat` 下的 `log` 键（监控原生过滤器体检与健康度）：

```json
{
  "enabled": true,
  "restricted": true,
  "filter_index": 3,
  "filter_name": "Raid",
  "source_flags": 32840,
  "dest_flags": 1297,
  "enabled_events_count": 11,
  "unit_icons": false,
  "timestamp": false,
  "full_text": false,
  "is_temp_filter": false,
  "unit_braces": true,
  "spell_braces": true,
  "item_braces": true,
  "dropped_in_addon": 0,
  "queue_depth": 0,
  "queue_peak": 42,
  "queue_lag_ms": 0,
  "e2e_lag_ms": 18,
  "e2e_lag_p95_ms": 45,
  "lines_per_sec": 34,
  "lost_total": 0,
  "congestion": "ok",
  "last_seq": 1024,
  "available": true,
  "complete": true
}
```
> **新增体检字段**：`unit_braces`、`spell_braces`、`item_braces`（对应游戏内「格式 → 显示括号」三项）。桌面端建议在启动时体检：
> - 必须满足 `enabled == true`、`timestamp == false`、`full_text == false`、`unit_braces && spell_braces && item_braces == true`；
> - 若 `dropped_in_addon` 增长或事件 `lost > 0`，外部状态机应标记 `degraded = true`（提示可能漏事件）。
> - **实时排队与延迟观测**：`queue_depth` / `queue_peak` / `queue_lag_ms` 来自插件同源 `GetTime()` 时钟（精确到 1ms）；`e2e_lag_ms` / `e2e_lag_p95_ms` / `lines_per_sec` / `lost_total` 由 `wd-core` 实时聚合；`congestion` 分为 `"ok"`、`"elevated"`（`queue_depth>=28` 或 `queue_lag>=250ms` 或 `e2e>=350ms`）与 `"congested"`（`queue_depth>=200` 或 `queue_lag>=800ms` 或 `e2e>=1000ms` 或近期发生丢行/溢出），状态跃迁时守护进程自动打 `WARN`/`INFO` 日志。

---

### 3.7 `combat.meter` 状态（✅ 已就绪）

```json
{
  "available": true,
  "in_combat": true,
  "cvar_enabled": true,
  "current_session_id": 12,
  "last_completed_session_id": 11,
  "session_count": 12,
  "current_session_name": "拉格纳罗斯"
}
```

---

### 3.8 `combat.boss` 状态（🆕 新增，契约冻结）

覆盖 `boss1`..`boss5` 的血量、能量、当前一仇目标、读条与独立光环容器；**非 Boss 战时所有 Glyph 行与容器自动隐藏（0 像素占用），`bosses` 返回空数组 `[]`**。

```json
{
  "bosses": [
    {
      "unit": "boss1",
      "index": 1,
      "exists": true,
      "dead": false,
      "name": "拉格纳罗斯",
      "target_name": "铁壁坦克",
      "raid_target_icon": 8,
      "hp": 712000,
      "hp_max": 1000000,
      "power": 85,
      "power_max": 100,
      "power_type": 3,
      "alt_power": null,
      "alt_power_max": null,
      "casting": {
        "kind": "cast",
        "spell_name": "拉格纳罗斯之怒",
        "remaining_sec": 1.6,
        "remaining_text": "1.6s",
        "not_interruptible": true
      },
      "buffs": {
        "available": true,
        "complete": true,
        "entries": [
          { "name": "熔火护盾", "stacks": 3, "remaining_sec": 14.0, "remaining_text": "14s" }
        ]
      },
      "debuffs": {
        "available": true,
        "complete": true,
        "entries": [
          { "name": "破甲攻击", "stacks": 5, "remaining_sec": 24.0, "remaining_text": "24s" }
        ]
      }
    }
  ],
  "available": true,
  "complete": true,
  "wow_ms": 452180
}
```

**字段与底层约束说明**：
- `bosses` 仅包含当前 `UnitExists("boss"..i) == true` 的单位，按 `index`（1..5）升序排列；Python SDK 的 `BossUnitState` 提供 `hp_pct: float | None` 与 `power_pct: float | None` 便捷属性。
- `casting`：未读条/引导时为 `null`；`kind` 取值 `"cast" | "channel"`；若 12.x 战斗中 `notInterruptible` 返回 Secret，则 `not_interruptible` 为 `null`（三态语义）。
- `buffs` / `debuffs`：为每只 Boss 独立托管 `CustomAuraContainerTemplate`（单只建议 `HELPFUL` `maxRows = 6`、`HARMFUL` `maxRows = 8`，且采用两帧 `none -> bossN` 强刷逻辑防残留；`UnitExists` 为 `false` 或死亡时立即隐藏）。
- `target_name`：来自 `UnitName("boss"..i.."target")`，若战斗中为 Secret 则走 Glyph 列穿透，可直接用于换坦确认、OT 警报与 Boss 转头预警。

---

### 3.9 `social.group` 状态（🆕 新增，契约冻结，严格纯只读）

对应 `domain.social` 下的 `group` 键。底层采用 **Plan A `State("group")`（FAST）+ `Stream("roster", mode="latest")`（变更防抖即推 + 队内每 8s 保活全量重推）**，由 `wd-core` 合并维护规范状态镜像，**纯 ReadOnly 客户端零上行即可在重连/后启动 daemon 时自动拿到完整 40 人花名册**。

```json
{
  "in_group": true,
  "in_raid": true,
  "size": 25,
  "is_leader": false,
  "is_assistant": true,
  "roster_rev": 14,
  "roster_synced": true,
  "updated_wow_ms": 440120,
  "raid_targets": {
    "raid1": 6,
    "nameplate3": 8,
    "focus": 5
  },
  "marked_units": [
    {
      "icon": 8,
      "unit": "nameplate3",
      "name": "瑞文戴尔男爵",
      "hostile": true,
      "dead": false,
      "hp": 120000,
      "hp_max": 200000
    },
    {
      "icon": 6,
      "unit": "raid1",
      "name": "铁壁坦克",
      "hostile": false,
      "dead": false,
      "hp": null,
      "hp_max": null
    }
  ],
  "members": [
    {
      "unit": "raid1",
      "name": "铁壁坦克",
      "short_name": "铁壁坦克",
      "subgroup": 1,
      "class_file": "WARRIOR",
      "role": "TANK",
      "raid_role": "MAINTANK",
      "rank": 2,
      "online": true,
      "dead": false,
      "raid_target_icon": 6,
      "guid": "Player-1234-0001A2B3"
    },
    {
      "unit": "raid2",
      "name": "温文爾雅 内斯塔",
      "short_name": "温文爾雅 内斯塔",
      "subgroup": 1,
      "class_file": "SHAMAN",
      "role": "HEALER",
      "raid_role": "NONE",
      "rank": 1,
      "online": true,
      "dead": false,
      "raid_target_icon": 0,
      "guid": "Player-1234-0004C5D6"
    }
  ]
}
```

**字段说明**：
- `role`：`"TANK" | "HEALER" | "DAMAGER" | "NONE"`（`UnitGroupRolesAssigned`）。
- `raid_role`：`"MAINTANK" | "MAINASSIST" | "NONE"`（`GetRaidRosterInfo` 第 10 返回值）。
- `rank`：`2` = 团长，`1` = 助理，`0` = 普通成员。
- `raid_target_icon`：`0` = 无标记，`1` = 星星，`2` = 大饼，`3` = 菱形，`4` = 三角，`5` = 月亮，`6` = 方块，`7` = 叉叉，`8` = 骷髅。副本内 `GetRaidTargetIndex(unit)` 属于 WoW 12.x Secret Value，底层通过轻量 `GlyphModule("dom_rt")`（每行打包 7 个单位，5 人本仅 1~2 行、40 人团仅 6~7 行）穿透并由 `wd-core` 自动回填到 `members[].raid_target_icon` 与 `raid_targets` 映射中，且同步合成 `social.raid_target_changed` 事件。
- `raid_targets`：当前全部带标记单位的映射（`unit -> 1..8`），同时覆盖团队成员（`player`/`party1..4`/`raid1..40`）、`target`/`focus` 以及视野内带标小怪/旧世 Boss（`nameplate1..40` / 队友目标）。
- `marked_units`：按图标号降序（`8` 骷髅 → `1` 星星）去重后的全局带标单位列表（通过紧凑 `GlyphModule("dom_rtm")` 扫描 `boss1..5`、`target`、`focus`、视野内 `nameplate1..40` 及队友目标，穿透 12.x Secret 直接提供 `icon`、`unit`、`name`、`hostile`、`dead`、`hp`、`hp_max`；无带标怪时 0 行隐藏）。
- `dead` / `guid`：脱战 100% 准确；若 12.x 战斗中受限则保留最近一次已知值（战中团员存活态建议同时结合 `combat.log` 的 `死亡`/`复活` 事件实时更新）。
- **生僻字反查用法**：`social.group.members` 走的是非 Secret 原生 UTF-8 字符串，不受 `WkGlyph` GB2312 字库限制！当 `combat.log` 解出带生僻字占位符的名字（如 `温文?雅 内斯塔`）时，直接用长度与非 `?` 字符去匹配 `members[].name` 即可 100% 还原精确角色。

---

## 4. 离散事件流协议（`domain.event`）

### 4.1 实时战斗日志流：`combat.log`（🔧 增强冻结）

- **Event 名**：`"combat.log"`（`domain = "combat"`, `capability = "log"`）
- **Payload**：
  ```json
  {
    "seq": 1025,
    "wow_ms": 452310,
    "lost": 0,
    "text": "[拉格纳罗斯] [拉格纳罗斯之怒] 影响 [铁壁坦克] 3.",
    "received_at_ns": 1733642001500000000
  }
  ```
- **字段变更**：相比现网新增 **`wow_ms`**（事件入 Lua 队列瞬间由 `GetTime()` 记录的相对毫秒，消除 24~32 槽排水排队延迟）。

#### 官方标准原生过滤器配置（供 Parser 组编写正则的契约前提）

> 玩家在原生「战斗记录设置」中新建独立预设（如 `Raid`），一次配置永久生效：
> - **信息来源**：`来源为` 勾 **`敌方单位` / `敌方玩家` / `未知`**；`目标为` 勾 **`我` / `友方`**（利用 OR 规则彻底屏蔽 30 个 DPS 对 Boss 的输出/平 A 噪音，同时保留 Boss 平 A 与全团事件）。
> - **信息类型**：勾 **`近战(伤害/未命中)`、`光环(增益/敌对/驱散)`、`法术(打断/复活/召唤)`、`法术施放(开始/成功)`、`其它(死亡)`**；全关周期与治疗。
> - **格式**：关 `显示时间戳`、关 `使用详细模式`、**全勾 `显示括号`（单位/法术/物品）**。
> - **颜色**：关 `高亮显示`（全 4 项）、关 `彩色标记`（全部含 `整条信息`）。

#### 实机中文简短带括号格式样本（Parser 组可直接写词法/正则）

| 语义事件 | 实机输出样本 | 提取字段 |
|---|---|---|
| Buff 获得 | `[萨尔的使者] [酋长的祝福] 获得 [铁壁坦克].` | `source`, `spell`, `dest`, `kind="BUFF_APPLIED"`, `stacks=1` |
| Buff 叠层 | `[你旺我旺 大家旺] [原野疾驰] 堆叠 [你旺我旺 大家旺] 21.` | `source`, `spell`, `dest`, `kind="BUFF_DOSE"`, `stacks=21` |
| Buff 消失 | `[你旺我旺 大家旺] [极速再生] 消失 [你旺我旺 大家旺].` | `source`, `spell`, `dest`, `kind="BUFF_REMOVED"` |
| Debuff 施加 | `[你的] [奥术冲击] 影响 [你].` | `source`, `spell`, `dest`, `kind="DEBUFF_APPLIED"`, `stacks=1` |
| Debuff 叠层 | `[你的] [奥术冲击] 影响 [你] 2.` | `source`, `spell`, `dest`, `kind="DEBUFF_DOSE"`, `stacks=2` |
| Debuff 消失 | `[你的] [奥术冲击] 消散 [你].` | `source`, `spell`, `dest`, `kind="DEBUFF_REMOVED"` |
| Boss 平 A | `[Boss名] 命中 [坦克名] 1200 物理.` / `[Boss名] 未命中 [坦克名] (招架).` | `source`, `dest`, `kind="SWING_HIT"|"SWING_MISS"` |
| 施法开始/成功 | `[Boss名] [技能名] 开始施放.` / `[Boss名] [技能名] 施放 [目标].` | `source`, `spell`, `dest?`, `kind="CAST_START"|"CAST_SUCCESS"` |
| 驱散 / 打断 / 复活 / 死亡 | 按 `[...]` 实体块 + 动词关键字（`驱散`、`打断`、`复活`、`死亡`）切分 | `source?`, `spell?`, `dest`, `kind` |

> **Parser 强制约定**：
> 1. 所有实体严格以 **`[...]`** 提取（严禁按空格拆行，因为 `_forever_` 角色名允许含空格！）；
> 2. 遇到 `[你]` / `[你的]` 时自动替换为 `core.hub.character`；
> 3. 遇到包含 `?` 的实体名（`wb-glyph` 生僻字空洞容错输出）时，结合 `social.group.members` 做单字通配匹配还原。

---

### 4.2 战斗与 Boss 机制事件：`combat.events`（🔧 增强冻结，全量携带 `wow_ms`）

| Event 名 | 状态 | Payload Schema | 触发 WoW 事件 |
|---|---|---|---|
| `combat.state` | ✅ 增强 | `{ "entered": true, "wow_ms": 450000 }` | `PLAYER_REGEN_DISABLED` / `ENABLED` |
| `combat.encounter` | ✅ 增强 | `{ "phase": "start"\|"end", "encounter_id": 672, "name": "拉格纳罗斯", "difficulty_id": 9, "group_size": 40, "success": true\|false\|null, "wow_ms": 450100 }` | `ENCOUNTER_START` / `ENCOUNTER_END` |
| `combat.player_dead` | ✅ 增强 | `{ "alive": false, "wow_ms": 512000 }` | `PLAYER_DEAD` / `ALIVE` / `UNGHOST` |
| **`combat.boss_alert`** | **🆕 新增** | `{ "kind": "raid_boss_emote"\|"raid_boss_whisper"\|"monster_yell"\|"monster_emote", "sender": "拉格纳罗斯", "text": "太早了！你们唤醒我太早了！", "wow_ms": 450120 }` | `CHAT_MSG_RAID_BOSS_EMOTE/WHISPER`, `CHAT_MSG_MONSTER_YELL/EMOTE` |
| **`combat.countdown`** | **🆕 新增** | `{ "timer_type": 3, "duration_sec": 10, "total_sec": 10, "wow_ms": 440100 }` | `START_TIMER`（`/countdown` 倒计时） |
| **`combat.boss_engage`** | **🆕 新增** | `{ "active_units": ["boss1", "boss2"], "wow_ms": 450150 }` | `INSTANCE_ENCOUNTER_ENGAGE_UNIT` |

---

### 4.3 其他离散事件

| Event 名 | Domain / Cap | 状态 | Payload Schema |
|---|---|---|---|
| `combat.cast` | `combat` / `casting` | ✅ 已就绪 | `{ "unit": "player"\|"target", "kind": "start"\|"stop"\|"succeeded"\|"interrupted"\|"failed"\|"channel_start"\|"channel_stop"\|"empower_start"\|"empower_stop", "spell_id": 116, "spell_name": "寒冰箭", "received_at_ns": ... }` |
| `combat.meter_updated` | `combat` / `meter` | ✅ 已就绪 | `{ "current_session_id": 12, "last_completed_session_id": 12, "session_count": 12, "in_combat": false, "reason": "combat_end" }` |
| `combat.meter_reset` | `combat` / `meter` | ✅ 已就绪 | `{ "reset": true }` |
| **`social.group_changed`** | `social` / `group` | **🆕 新增** | `{ "in_group": true, "in_raid": true, "size": 25, "roster_rev": 14, "reason": "roster_update", "wow_ms": 440120 }` |
| **`social.raid_target_changed`** | `social` / `group` | **🆕 新增** | `{ "targets": { "raid1": 6, "raid5": 8 }, "wow_ms": 441000 }` |
| **`social.ready_check`** | `social` / `group` | **🆕 新增** | `{ "phase": "start"\|"confirm"\|"finished", "initiator": "团长名", "duration_sec": 30, "unit": "raid2", "name": "队员名", "ready": true, "wow_ms": 442000 }` |

---

## 5. 按需查询协议（`domain.get`）

> 以下查询主要用于**脱战后**拉取汇总或静态快照（注意 `domain.get` 默认带守护进程级 TTL 缓存，事件触发自动失效）。

### 5.1 `combat.meter`（✅ 已就绪 — 脱战即刻报表与官方可规避标记）

支持 11 种 `meter_type`：`damage_done`、`dps`、`healing_done`、`hps`、`absorbs`、`interrupts`、`dispels`、`damage_taken`、`avoidable_damage_taken`、`deaths`、`enemy_damage_taken`。

| Method | 战中可用 | 入参 | 返回结构摘要 |
|---|---|---|---|
| `meter.sessions` | ✅ | `{}` | `{ available, in_combat, current_session_id, last_completed_session_id, sessions: [{ session_id, name, duration_sec }] }` |
| `meter.session` | ❌ 仅脱战 | `{ session_id?, session_type?, meter_type, include_spells?, player_only?, limit? }` | `{ session_id, meter_type, total_amount, duration_sec, sources: [{ source_guid, name, class_file, total_amount, amount_per_second, is_local_player, death_time_sec, spells?: [{ spell_id, spell_name, total_amount, overkill_amount, is_avoidable, is_deadly, details? }] }] }` |
| `meter.source` | ❌ 仅脱战 | `{ session_id?, meter_type, source_guid?, local_player? }` | 单人分技能与分目标明细 `spells: [...]` |
| `meter.summary` | ❌ 仅脱战 | `{ session_id?, types?: [...], include_spells?, player_only? }` | 单次 RPC 批量拉取多指标汇总 `metrics: { [meter_type]: MeterSessionResult }` |

### 5.2 `social.group`（🆕 新增）

| Method | 战中可用 | 入参 | 返回结构摘要 |
|---|---|---|---|
| `group.members` | ✅（部分字段战中受限时回退缓存） | `{}` | 与 `social.group` 状态结构一致的完整 `GroupState` 快照 |

### 5.3 `character.profile` & `inventory.items`（✅ 已就绪）

- `character.profile` → `profile.snapshot`：自身职业/专精/天赋树/装备 1..19/法术急速/基础 GCD。
- `inventory.items` → `bags.snapshot` / `bags.item_count({ item_ids: [...] })`：自身背包消耗品数量。

---

## 6. 本地日志文件数据源规范（`WoWCombatLog-*.txt`）

> 赛后分析的**唯一战斗事件主真值**，由外部应用直接读取磁盘文件，不走屏幕桥接通道（`/combatlog` 开关由独立的纯 WoW Lua 插件在进团本时自动保障）。

### 6.1 文件发现与读取约定
- **目录**：`<WoW安装目录>\_forever_\Logs\`（或用户配置的 WoW 目录），按最新修改时间匹配 `WoWCombatLog-*.txt`。
- **前置要求**：游戏设置启用 **「高级战斗日志（Advanced Combat Logging）」**。
- **读取时机**：收到 `combat.encounter(phase="end")` 或 `combat.meter_updated(reason="combat_end")` 后，延迟 `1.0s ~ 2.0s`（等待客户端落盘 flush）增量读取新增字节区间，按 `ENCOUNTER_START` → `ENCOUNTER_END` 切片归档。

### 6.2 赛后多源融合模型（`EncounterArchive`）

```json
{
  "archive_id": "20261208_211500_enc672_pull03",
  "instance": { "name": "熔火之心", "difficulty_id": 9 },
  "encounter": {
    "encounter_id": 672,
    "name": "拉格纳罗斯",
    "success": false,
    "duration_sec": 148.4,
    "start_wow_ms": 450100,
    "end_wow_ms": 598500
  },
  "roster_snapshot": [ "... 来自 social.group.members ..." ],
  "combat_log_file": { "path": ".../WoWCombatLog-120826_210000.txt", "byte_offset": 1048576, "byte_length": 452100 },
  "meter_summary": { "... 来自 combat.meter.summary(include_spells=true) ..." },
  "overlay_timeline": [
    { "t_rel_sec": 0.02, "source": "boss_alert", "kind": "monster_yell", "sender": "拉格纳罗斯", "text": "..." },
    { "t_rel_sec": 42.00, "source": "tactical_plan", "note": "1组减伤：宁静(A) + 灵魂链接(B)" },
    { "t_rel_sec": 42.50, "source": "alert_fired", "rule_id": "aoe_nova", "text": "虚空新星预警" }
  ]
}
```
- **职责清晰**：
  - `combat_log_file` 提供全量事件、`spellID`、`GUID`、精确毫秒、Boss 平 A、高级日志血量/能量/坐标，用于**机制逆向**、**死前 5 秒回溯**、**减伤计划对账**；
  - `meter_summary` 提供暴雪官方 `is_avoidable` / `is_deadly` 标签与脱战即刻榜单；
  - `overlay_timeline` 以 `t_rel_sec = (wow_ms - start_wow_ms) / 1000.0` 挂接文件里没有的 Boss 喊话/黄字、战术板计划与实际提醒记录。

---

## 7. 下游业务团队并行开发指南

各组在底座 Batch 1–3 开发完成前，**无需等待实机环境**，直接按本协议开展并行开发：

1. **战斗中提醒引擎组**：
   - 基于 `combat.boss`（第 3.8 节）编写血量/能量阈值、一仇变化、Boss 读条、Boss 光环规则引擎；
   - 基于 `combat.log`（第 4.1 节中文带括号样本）编写词法解析器与全团 Buff/Debuff/层数/大招 CD/Boss 平 A 状态机；
   - 基于 `combat.events`（第 4.2 节）接入 `encounter` / `boss_alert` / `countdown` 触发器；
   - 基于 `combat.auras`（第 3.4 节）编写个人中点名高优告警。
2. **战术板组**：
   - 基于 `social.group`（第 3.9 节）与 `world.zone`（第 3.2 节）开发团员列表、1~8 队拖拽编排、标记映射、减伤/打断时间轴编辑器；
   - 接入 `combat.countdown` / `combat.encounter` 驱动时间轴自动起跑，接入 `combat.log` 自动勾划大招实际释放状态。
3. **赛后分析组**：
   - 基于 `WoWCombatLog-*.txt` 编写增量切片器 + Boss 机制逆向器（时间轴聚类 / 血量能量触发 / 平 A 计数 / 空间半径）+ 灭团多米诺归因器；
   - 接入 `combat.meter`（现网已可用！）拉取 `is_avoidable` / `is_deadly` 与汇总指标；
   - 复用第 6.2 节 `EncounterArchive` 格式，支持一键把复盘发现的新机制导出为提醒引擎规则与战术板时间轴节点。

---

## 8. 底座近期改造排期（供联调对齐）

| 批次 | 改动范围 | 交付内容 |
|---|---|---|
| **Batch 1** | Layer 1 `wow-bridge` (`wb-glyph`) | 判墨阈值 `128 → 80`（适配灰字动词 `RGB 138`）；生僻字/繁体字纯黑空洞 `?` 容错不丢行 |
| **Batch 2** | Layer 2 `combat.log` & `combat.events` | `dom_clog` 增加 `wow_ms` 列与吞吐优化；`log_filter` 补 `*_braces` 体检位；`combat.events` 补 `boss_alert`、`countdown`、`boss_engage` 与 `wow_ms` |
| **Batch 3** | Layer 2 `combat.boss` & `domain.social` | 新增 `combat.boss`（`boss1..5` 数值/一仇/读条 + 独立 `AuraContainer`）与纯只读 `social.group`（`State` + `Event` + `Stream(latest)` + `Query`），打通 Rust `wd-core` 与 Python SDK |

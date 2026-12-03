# `wow-bridge` 开发者手册

> **一句话定位**：`wow-bridge` 为你的 **WoW 插件（Lua）** 与 **外部程序（Python 等）** 提供一套开箱即用的双向通信基座。你只需专注自己的业务逻辑，不用关心屏幕取色、编解码、分包重组或键鼠注入细节。

---

## 1. 先懂 4 条设计思路（用对基座的关键）

上手写代码前，只需要记住 4 个原则，就能自然设计出高可靠、低延迟的插件架构：

1. **下行极宽、上行极贵 —— 能推就别拉**
   - **插件 → 应用（下行）**：游戏在后台被遮挡也能高速无感读取，延迟低、吞吐大、对操作零干扰。
   - **应用 → 插件（上行）**：需要切到游戏前台通过聊天框下发指令，耗时约 300–400ms 且具侵入性。
   - **结论**：一切能由插件主动送出的数据，都用 `State` / `Event` / `Stream` / `GlyphModule` 推送；尽量少发上行请求，必须查询时优先用 `query_many` 合并或用 `call_stream` 一次触发多批回传。

2. **插件做“薄”，应用做“厚”**
   - **WoW 插件侧**：只做两件事——采集游戏内事实往外送、收到指令后做校验并执行原子动作。不要在 Lua 里写复杂状态机、策略计算或大存储。
   - **外部应用侧**：放你的业务状态聚合、策略决策、数据库、网络请求、AI 与 UI。

3. **普通数据走色块原语，WoW 12.x Secret 数据走字形画布**
   - Lua 能直接读到明文的数据（坐标、背包、拍卖行、拾取事件）→ 用 `State` / `Event` / `Stream` / `Query` / `Call`。
   - WoW 12.x 战斗敏感的 **Secret Value**（血量、Buff/Debuff、冷却剩余时间等 Lua 读不出明文的对象）→ 直接交给 `GlyphModule`，外部应用就能直接拿到结构化文本结果。

4. **启动时声明资源，退出时主动注销**
   - 注册插件时一次性声明预计需要的带宽档位（`dataTier`）和字形模块槽位，多插件会自动公平共享通道、不互相拖慢；插件停用时调用 `app:Unregister()` 归还资源。

---

## 2. 5 分钟跑通第一个插件与应用

### 2.1 准备环境

```powershell
# 1. 安装基座插件到 WoW 目录（可加 -IncludeDemo 安装官方演示插件）
.\scripts\install_addon.ps1 -WowDir "E:\World of Warcraft\_forever_"

# 2. 启动后台守护进程（默认 ReadOnly 安全模式，不注入任何键鼠）
.\daemon\target\release\wow-bridge-daemon.exe

# 3. 安装 Python SDK
pip install -e .\sdk\python
```

> [!TIP]
> **没有开游戏也能先开发应用侧**：运行 `wow-bridge-daemon.exe --capture synthetic --no-tray`，即可连接内置仿真模式联调你的 Python 代码。

### 2.2 最小插件侧模板（Lua）

**`MyAddon.toc`**：
```ini
## Interface: 120001
## Title: MyAddon
## Dependencies: WowBridge
MyAddon.lua
```

**`MyAddon.lua`**：
```lua
local isSecret = issecretvalue or function() return false end

local function safeNum(fn, ...)
    local ok, v = pcall(fn, ...)
    return (ok and type(v) == "number" and not isSecret(v)) and v or -1
end

local function safeStr(fn, ...)
    local ok, v = pcall(fn, ...)
    return (ok and type(v) == "string" and not isSecret(v)) and v or ""
end

local app

local function Start()
    if app or not _G.WowBridge then return end

    -- 注册命名空间与静态带宽预算
    app = WowBridge.App("my.addon", {
        version = 1,
        dataTier = "M", -- 按需选: "none" | "S" | "M" | "L" | "XL"
    })

    -- 1. 实时状态（约 10ms 级延迟）
    app:State("player", function()
        return {
            combat = InCombatLockdown() and true or false,
            zone = safeStr(GetZoneText),
            speed = math.floor((safeNum(GetUnitSpeed, "player") or 0) * 10),
        }
    end)

    -- 2. 只读查询接口
    app:HandleQuery("bag.free", function()
        local free, total = 0, 0
        for bag = 0, 4 do
            total = total + (C_Container and C_Container.GetContainerNumSlots(bag) or 0)
            free = free + (C_Container and C_Container.GetContainerNumFreeSlots(bag) or 0)
        end
        return { free = free, total = total }
    end)
end

local f = CreateFrame("Frame")
f:RegisterEvent("PLAYER_LOGIN")
f:RegisterEvent("CHAT_MSG_LOOT")
f:SetScript("OnEvent", function(_, ev, msg)
    if ev == "PLAYER_LOGIN" then
        Start()
    elseif ev == "CHAT_MSG_LOOT" and app then
        -- 3. 可靠离散事件
        app:Emit("loot", { text = safeStr(function() return msg end) })
    end
end)
```

### 2.3 最小应用侧模板（Python）

```python
from wow_bridge import ControlAction, WowBridgeClient

with WowBridgeClient(client_name="my-app", namespaces=["my.addon"]) as client:
    app = client.app("my.addon")

    # 零阻塞读取最新 State
    st = app.state("player")
    print("当前状态:", st.data if st else None)

    # 订阅 Event
    @app.on_event("loot")
    def on_loot(ev):
        print(f"拾取事件 seq={ev.seq} lost={ev.lost}: {ev.data}")

    # 需要上行查询时临时切到 Interactive，用完立刻恢复 ReadOnly
    try:
        client.control(ControlAction.SET_INTERACTIVE)
        res = app.query("bag.free")
        print("背包空位:", res.data if res.ok else res.status)
    finally:
        client.control(ControlAction.SET_READONLY)
```

---

## 3. 核心：插件侧 ↔ 应用侧的 5 种交互方式

构建插件时，把业务里的每一类信息映射到下面 5 种原语即可：

### 3.1 选型速查表

| 你想传输什么 | 用哪种原语 | 方向 | 语义特点 |
|---|---|---|---|
| 持续变化、只关心**最新值**的状态（坐标、战斗态、速度） | **`State`** | 插件 → 应用 | 变化即发、只留最新、**中途接入也能立刻读到最近一次快照** |
| 不能漏掉的**离散事件**（拾取、成交、进出副本、报错） | **`Event`** | 插件 → 应用 | 跨 `/reload` 递增序号、自动重发防丢、**丢失时会精确报告 `lost` 条数** |
| **大体积或高频批量数据**（拍卖行分页、全量背包、日志） | **`Stream`** | 插件 → 应用 | 支持保序全量（`ordered`）或防堆积覆盖（`latest`），自动压缩与分包 |
| 外部**主动查询**或**触发游戏内操作** | **`Query` / `Call` / `CallStream`** | 双向 | `Query` 只读可合并；`Call` 支持两阶段硬件点击；`CallStream` 一次触发多批回传 |
| **WoW 12.x Secret 数据**（战斗血量、Buff/Debuff、CD 计时） | **`GlyphModule`** | 插件 → 应用 | 支持自定义行（`rows`）与原生光环容器（`aura`），带完整性标志 `complete` |
| 向 WoW 窗口发送**安全物理按键 / 组合键**（技能热键、动作条、交互键） | **`press_key`** | 应用 → WoW 窗口 | 纯物理按键注入（零 Lua 依赖），与 `/wb9` 和硬件点击全局互斥，内置 8 重安全防护 |

---

### 3.2 原语 1：`State`（高频最新状态）

**适用场景**：位置、移动速度、战斗标志、目标是否存在、当前 UI 页面等“只关心现在是什么”的轻量数据。

- **插件侧**：注册一个无副作用的返回函数 `app:State(name, producerFn)`。值没变不会发送；值一变立即送出。
- **应用侧**：
  - 随时直接读最新值：`st = app.state("player")`（不阻塞、不发上行）。
  - 等待某条件成立：`app.wait_state("player", predicate=lambda s: not s.data["combat"], timeout=10.0)`。
  - 变化回调：`@app.on_state("player")`。
- **中途接入说明**：即使某个状态很久没有变化，基座也会保留最新快照——新接入的应用连上后即可直接拿到当前值，不必等下一次变化。
- **体积与性能边界（务必了解）**：
  - **单槽上限**：线协议长度字段为 **`u16`**，Lua 侧硬上限 **`2048 B`/槽**（超限会跳过该槽并限频报红字警告 + 记入 `/wb9 diag` 的 `over=` 计数，**不会静默丢失**）。**强烈建议单槽控制在 `≤ 512 B`（理想 `< 200 B`）**，超过 `512 B` 会打印一次性性能提示。
  - **总 `State`（整帧 `FAST`）上限**：所有插件的所有 `State` 槽拼在同一帧里（帧头 `13 B` + 每槽 `5 B` TLV 头 + 数据），协议 `payload_len` 上限 `65535 B`，当前 Lua 网格分配器硬上限为 **`12,227 B`（约 `12 KB`，`64×255` 格 = `256×1020 px`）**；实际工程受窗口高度与 60Hz 序列化开销约束，**所有插件总和建议控制在 `≤ 1.7 KB`**（`48×48` 格 = `192×192 px`；`< 755 B` 时仅 `128×128 px`；`< 227 B` 时仅 `80×64 px`）。
  - **超额会怎样**：若总 `State` 撑破 `12,227 B` 网格上限，基座不会静默截断，而是跳过并限频打印红字警告 + 累加 `/wb9 diag` 的 `over=` 计数；若网格高度过高，在 `1080p` 小窗口下可能把下方的 `GlyphPanel` 顶出窗口底边。
  - **选型红线**：`FAST` 在 WoW 主线程 **60Hz 每帧全量编码且不做 LZ 压缩**，不定长列表 / 大快照（全量背包、拍卖行盘口、几十个 App 详情）不要塞进 `State`，应改走 `Stream` / `Query` / `CallStream`。

---

### 3.3 原语 2：`Event`（可靠离散事件）

**适用场景**：物品拾取、交易完成、任务更新、技能施放记录等“每一条都算数”的事件。

- **插件侧**：在 WoW 事件回调里调用 `app:Emit("loot", { item = 12345, count = 2 })`（可选 `priority = "high"`、`repeatCount = 3`）。
- **应用侧**：
  - 同步回调：`@app.on_event("loot")` 或队列 `q = app.subscribe_event_queue("loot")`。
  - 异步迭代：`async for ev in app.events("loot"): ...`。
- **关键交互约定**：应用侧务必检查 **`ev.lost`**。如果 `ev.lost > 0`，说明这期间因窗口遮挡等原因丢了事件，应用侧应按需触发一次对账（例如调用 `Query` 重新拉取全量状态）。

---

### 3.4 原语 3：`Stream`（大流量数据流）

**适用场景**：几 KB 到几十 KB 的扫描页、全量列表快照、持续日志。

- **插件侧**：
  ```lua
  -- 模式 A：ordered（每条按序送达，适合分页扫描/增量数据）
  app:Stream("ah.page", { page = 1, rows = rows }, { mode = "ordered", priority = "normal" })

  -- 模式 B：latest（旧快照还在排队未发完时直接合并丢弃，防堆积，适合周期性全量表）
  app:Stream("bag.snapshot", fullBagTable, { mode = "latest", priority = "low" })
  ```
- **应用侧**：
  - 同步：`@app.on_stream("ah.page")` 或 `q = app.subscribe_stream_queue("ah.page")`。
  - 异步：`async for msg in app.streams("ah.page"): ...`。

---

### 3.5 原语 4：`Query` / `Call` / `CallStream`（双向 RPC）

所有上行交互都需要 Daemon 处于 **`Interactive`** 模式且 WoW 在前台。

#### ① 只读批量查询：`HandleQuery` ↔ `query` / `query_many`

**尽量把多个只读查询合并成一次 `query_many`**，一次上行就能全部拿回：

```python
# 1 次上行同时查多个接口
batch = app.query_many([
    ("bag.free", None),
    ("gold.get", None),
    ("ah.status", {"realm": "default"}),
])
bag = batch.results["bag.free"].data
```

插件侧若当前条件不满足，可显式返回错误码：
```lua
app:HandleQuery("ah.status", function(params)
    if not AuctionHouseFrame or not AuctionHouseFrame:IsShown() then
        return nil, "UNREADABLE" -- 可选: BAD_PARAMS / UNREADABLE / BUSY / REJECTED / FAILED
    end
    return { ready = true }
end)
```

#### ② 有副作用操作与两阶段硬件点击：`HandleCall` ↔ `call`

涉及购买、下单、确认等受保护或有副作用的操作，必须使用 `HandleCall`；需要真实点击时，使用基座提供的 **`ctx:WithHardwareClick(validateFn, execFn, opts)`**，把“前置条件校验”和“点击确认执行”解耦：

```mermaid
sequenceDiagram
    participant App as 应用侧 (Python)
    participant Plugin as 插件侧 (Lua)

    App->>Plugin: app.call("buy", {id=101}, allow_hardware_click=True)
    Note over Plugin: 1. 执行 validateFn() 校验目标与条件<br/>2. 校验通过 -> 返回待点击坐标与有效期
    Plugin-->>App: (Daemon 自动校验前台与急停 -> 执行真实硬件点击)
    Note over Plugin: 3. 点击命中 -> 执行 execFn() 并返回最终结果
    Plugin->>App: CallResponse(status=OK, data={confirmed=True})
```

- **插件侧**：
  ```lua
  app:HandleCall("buy", function(params, ctx)
      return ctx:WithHardwareClick(
          function()
              -- 阶段 1：检查 UI、战斗态、目标价格未变化
              if InCombatLockdown() then return false, "in_combat" end
              return true
          end,
          function()
              -- 阶段 2：点击生效后确认结果
              return { bought = true, id = params.id }
          end,
          { ttlMs = 8000 }
      )
  end)
  ```
- **应用侧**：
  ```python
  res = app.call("buy", {"id": 101}, allow_hardware_click=True)
  if res.status == ResponseStatus.TIMEOUT_UNCERTAIN:
      # 重要：有副作用操作超时不可盲目重试！先通过 Query 确认游戏内是否已成交
      ...
  ```

#### ③ 一次上行触发、多批异步回传：`HandleStreamCall` ↔ `call_stream`

当外部想拉取多页数据或耗时任务结果时，**不要在循环里反复调 `query()`**，而是用 `call_stream`：

- **插件侧**：用 `C_Timer` 或游戏事件分批 `ctx:Yield(batch)`，全部完成后 `ctx:Finish(summary)`，出错调 `ctx:Fail(reason)`（绝不在单帧死循环卡死游戏）。
  ```lua
  app:HandleStreamCall("scan", function(params, ctx)
      local page, total = 0, tonumber(params and params.pages) or 5
      local function step()
          page = page + 1
          if page < total then
              ctx:Yield({ page = page, items = collectPage(page) })
              C_Timer.After(0.05, step)
          else
              ctx:Finish({ page = page, done = true })
          end
      end
      step()
  end)
  ```
- **应用侧**：
  ```python
  # 同步客户端
  for batch in app.call_stream("scan", {"pages": 5}):
      save_page(batch.batch_seq, batch.data)

  # 异步客户端
  async for batch in app.call_stream("scan", {"pages": 5}):
      await save_page_async(batch.batch_seq, batch.data)
  ```

---

### 3.6 原语 5：`GlyphModule`（WoW 12.x Secret 穿透）

**适用场景**：战斗中 Lua 无法读明文的血量、法力、Buff/Debuff 名称/层数/剩余时间、技能冷却倒计时。

#### 插件侧提供两种通用模块

1. **`kind = "rows"`（通用表格行，适合血量、能量、技能 CD 等）**：
   ```lua
   local vitals = app:GlyphModule("my_vitals", {
       kind = "rows",
       fields = { 4, 8 }, -- 每列最大字符数
       maxRows = 2,
       onRebuild = function(mod)
           -- 窗口缩放自动重建后，重新把 Secret 绑定填回去
           mod:SetRowCount(2)
           mod:SetFieldText(1, 1, "hp")
           local ok, hp = pcall(UnitHealth, "player")
           mod:SetFieldText(1, 2, ok and hp or "")
       end,
   })
   vitals:SetRowCount(2)
   vitals:SetFieldText(1, 1, "hp")
   local ok, hp = pcall(UnitHealth, "player")
   vitals:SetFieldText(1, 2, ok and hp or "")
   -- 如果需要绑定 DurationTextBinding，可直接取出底层 FontString：
   -- local timerFs = vitals:GetField(2, 2)
   ```

2. **`kind = "aura"`（托管原生 `AuraContainer`，适合 Buff / Debuff 列表）**：
   ```lua
   local auras = app:GlyphModule("my_auras", {
       kind = "aura",
       unit = "player",
       fields = { 10, 2, 5 }, -- { 名称, 层数, 剩余时间 }
       groups = {
           { modId = "pb", filter = "HELPFUL", maxRows = 12 },
           { modId = "pd", filter = "HARMFUL", maxRows = 6 },
       },
   })
   ```

#### 应用侧读取：必须遵守“三态完整性判断”

```python
# 方式 1：随时 O(1) 读取当前镜像
if client.glyph_available:
    pb = client.glyph_module("pb")
    if pb and pb.complete:
        # 完整可信：列表里没有的 Buff，就是真的没有
        buffs = [(r[0], r[1], r[2]) for r in pb.rows if len(r) >= 3]
    elif pb:
        # complete == False：可能有弹窗遮挡或行数满额截断
        # 已读出的行可参考，但“没读到”绝不能当作“Buff 已消失”！
        ...

# 方式 2：变化推送（仅在内容变化时触发）
@client.on_glyph("my_vitals")
def on_vitals(upd):
    if upd.available:
        mod = upd.modules.get("my_vitals")
        if mod and mod.complete:
            print(mod.rows)
```

---

### 3.7 原语 6：`press_key`（安全物理按键输入）

**适用场景**：外部决策引擎或辅助脚本需要向 WoW 窗口发送纯物理按键 / 修饰键组合（例如 `1`、`Shift+Q`、`Alt+F1`、`Space`、`Numpad1`），触发动作条热键、跳转或交互。

> **架构边界**：`wow-bridge` 只负责**物理按键的安全注入与互斥排程**，完全不感知技能、动作条、冷却或轮换逻辑（零 Lua 改动、零业务语义）。技能与键位的映射属于上层应用。

#### Python SDK 用法（同步 & 异步）

```python
from wow_bridge import ControlAction, ResponseStatus, WowBridgeClient

with WowBridgeClient(client_name="my-controller") as client:
    # 1. 默认处于 ReadOnly（物理拒绝一切输入）；需要注入时显式切换 Interactive
    client.control(ControlAction.SET_INTERACTIVE)
    try:
        # 2. 发送单个按键（默认 hold_ms=35, ttl_ms=250）
        res = client.press_key("1")

        # 3. 发送组合键（支持 shift / ctrl / alt，不区分大小写）
        res = client.press_key("q", modifiers=["shift"], hold_ms=40, ttl_ms=250)

        if res.ok:
            print(f"pressed ok in {res.rtt_ms:.1f}ms")
        elif res.status == ResponseStatus.BUSY:
            # 玩家正在聊天框打字（CHAT_OPEN=true），基座已自动拦截，不会把技能键打进聊天框
            pass
        elif res.status == ResponseStatus.EXPIRED:
            # 排队等待 /wb9 或前序按键期间超过 ttl_ms，已主动丢弃，避免延迟补按错技能
            pass
        elif res.status == ResponseStatus.UPLINK_DISABLED:
            # 仍处于 ReadOnly 或用户按了 F10 急停
            pass
    finally:
        # 4. 用完切回 ReadOnly 兜底
        client.control(ControlAction.SET_READONLY)
```

异步客户端（`AsyncWowBridgeClient`）签名完全一致：
```python
res = await client.press_key("e", modifiers=["alt"], hold_ms=35, ttl_ms=250)
```

#### 8 重安全输入防护（基座强制执行，不可绕过）

1. **`ReadOnly` 硬门控**：Daemon 启动默认 `ReadOnly`，所有 `press_key` 直接返回 `UPLINK_DISABLED`。
2. **`F10` 硬件级急停开关**：任意时刻按下 `F10` 立即中断按键、强制释放所有已按下键位并回退 `ReadOnly`；同时 **`F10` 本身严禁被 `press_key` 注入**（防止自我触发或误操作）。
3. **WoW 前台窗口 & 光学信标双校验**：执行前及按住（`hold_ms`）期间持续检查 WoW 是否位于前台且 `beacon_locked == true`；一旦玩家 `Alt+Tab` 切窗或窗口失锁，立即放弃或提前松开，绝不向其他程序乱按键。
4. **聊天框防误触（`CHAT_OPEN` 闭环拦截）**：若光学通道检测到游戏内聊天框已打开（`chat_open == true`），`press_key` 立即返回 `BUSY`，**绝不会把技能热键误输入进聊天窗口**。
5. **与 `/wb9` 和硬件点击全局物理互斥**：所有 `press_key`、`/wb9` 命令和两阶段硬件点击均串行运行在 Daemon 唯一的 `UplinkWorker` 线程中，杜绝多客户端并发互踩或按键打断 `/wb9` 命令行。
6. **严格物理白名单 + 危险 OS 组合键黑名单**：
   - **允许的修饰键**：仅 `shift`、`ctrl`、`alt`（严禁 `Win` / `Meta` / `Cmd`）。
   - **允许的主键（大小写不敏感）**：
     - 数字与字母：`0`–`9`、`a`–`z`
     - 功能键：`f1`–`f9`、`f11`–`f12`（**显式排除 `f10`**）
     - 常用符号：`` ` ``（`grave`/`tilde`）、`-`（`minus`）、`=`（`equal`）、`[`、`]`、`\`、`;`、`'`、`,`、`.`、`/`
     - 动作与导航键：`space`、`tab`、`escape`（`esc`）、`enter`（`return`）、`backspace`、`delete`（`del`）、`insert`、`home`、`end`、`pageup`（`pgup`）、`pagedown`（`pgdn`）、`up`、`down`、`left`、`right`
     - 小键盘：`numpad0`–`numpad9`、`numpad_add`、`numpad_sub`、`numpad_mul`、`numpad_div`、`numpad_dec`
   - **强制封禁的系统危险组合**：`Alt+F4`、`Alt+Tab`、`Alt+Esc`、`Ctrl+Esc`、`Ctrl+Alt+Del`（全部返回 `BAD_PARAMS`）。
7. **有界按住时长 + 队列过期丢弃（`ttl_ms`）**：
   - `hold_ms` 强制限制在 **`1..=500 ms`**（默认 `35 ms`），避免超长按住锁死键盘。
   - `ttl_ms` 强制限制在 **`1..=5000 ms`**（默认 `250 ms`）：当按键排在较慢的 `/wb9` RPC 后方时，一旦轮到执行时已超时，基座直接返回 `EXPIRED` 丢弃，防止过时技能指令延迟补按。
8. **RAII 逆序自动松键 & 修饰键改键免疫**：
   - 按下顺序为 `modifiers down → key down → hold → key up → modifiers up (逆序)`，无论正常结束、中途切窗还是异常退出，Rust RAII Guard 保证所有按键与修饰键 100% 释放，不留卡键。
   - Windows 下 `ctrl` / `alt` 使用 **Right Ctrl / Right Alt 扩展扫描码（`KEYEVENTF_EXTENDEDKEY`）**，免疫常见 `PowerToys LCtrl ↔ LAlt` 改键工具，确保 WoW 准确收到预期修饰键。

#### 返回状态速查

| `ResponseStatus` | 含义 | 上层建议处理 |
|---|---|---|
| `OK` | 物理按下并释放完成 | 正常继续 |
| `UPLINK_DISABLED` | Daemon 处于 `ReadOnly` 或已触发 `F10` 急停 | 停止发送，提示用户或按需切 `Interactive` |
| `BUSY` | 玩家打开了聊天框（`CHAT_OPEN=true`） | 本拍静默跳过，等玩家打字结束 |
| `EXPIRED` | 在 `UplinkWorker` 队列等待超时（`> ttl_ms`） | 放弃该过期动作，下一拍重新决策 |
| `REJECTED` | WoW 不在前台、信标未锁定或按住中途切窗 | 暂停注入，等待回到前台 |
| `BAD_PARAMS` | 不在白名单的键/修饰键、触发禁用 OS 组合或 `hold_ms`/`ttl_ms` 越界 | 修正调用参数 |

---

## 4. 如何按基座思路设计完整插件（两个场景蓝图）

| 场景 | 插件侧（Lua）负责 | 应用侧（Python）负责 | 推荐配置 |
|---|---|---|---|
| **数据采集类**<br/>（如拍卖行 / 市场监控） | ① `HandleStreamCall` 接收 1 次扫描命令，用 `C_Timer`/游戏事件分批 `Yield` 或 `Stream(ordered)` 推页<br/>② `State` 推送当前扫描进度/UI 是否打开 | ① `AsyncWowBridgeClient` 异步消费流并入库<br/>② 仅发起扫描时切 `Interactive`，扫描开始后可立即切回 `ReadOnly` | `dataTier = "L"` 或 `"XL"`；扫描完毕若闲置可 `Unregister()` |
| **实时状态辅助类**<br/>（如战斗监控 / 提醒面板） | ① `State` 推战斗态/位置/速度等明文状态<br/>② `GlyphModule(rows + aura)` 绑定 Secret 血量/Buff/CD<br/>③ `Event` 推离散触发 | ① `WowBridgeClient` 聚合 `state()` + `glyph_module()` 构建业务对象<br/>② 严格按 `complete` 三态做安全决策 | **全程 `ReadOnly` 零上行**；无大流时 `dataTier = "S"` 或 `"none"` |

---

## 5. 工程最佳实践、硬限制与避坑清单

### 基座硬限制与推荐阈值速查

| 通道 / 原语 | 硬上限 | 推荐阈值 | 超限行为 |
|---|---|---|---|
| **`State`（单槽）** | **`2048 B`**（线协议 `u16`） | **`≤ 512 B`**（理想 `< 200 B`） | `> 512 B` 一次性性能提示；`> 2048 B` 跳过该槽并限频报红字警告 + `/wb9 diag` `over=` 计数 |
| **`State`（整帧 `FAST` 总和）** | **`12,227 B`（~12 KB）**<br/>Lua 网格上限 `64×255`（协议 `u16` 为 `65535 B`） | **总和 `≤ 1.7 KB`**<br/>（`≤ 227B` 占 `80×64px`；`≤ 755B` 占 `128×128px`；`≤ 1715B` 占 `192×192px`） | 自动扩格并下移 `GlyphPanel`（零重叠）；超 `12,227 B` 限频报红字警告 + `over=` 计数；需防小窗口被顶出屏底 |
| **`DATA` 多插件合池** | 合计静态预算封顶 `1440 B/块` | 单插件按需选 `S(131B)` / `M(287B)` / `L(563B)` | 自动 LZ 压缩 + 均匀分片 + 多插件 DRR 公平调度；独立命名空间队列配额防互相挤爆 |
| **上行 `/wb9` 单行** | **`250 B`**（WoW 聊天框 255B 限制） | 尽量精简参数 | 超长 `Call` 自动走 `/wb9 m` 多分片上行；非法字符（控制符 / `\|`）直接被白名单拒绝 |
| **`press_key`（物理按键）** | `hold_ms`: `1..=500 ms`<br/>`ttl_ms`: `1..=5000 ms`<br/>修饰键仅 `shift`/`ctrl`/`alt` | `hold_ms=35`<br/>`ttl_ms=250` | 非白名单键/`F10`/`Alt+F4` 等返 `BAD_PARAMS`；聊天框打开返 `BUSY`；排队超时返 `EXPIRED`；`ReadOnly` 返 `UPLINK_DISABLED` |
| **`GlyphModule`** | `key ≤ 24` 字符，`fields` 1..8 列，`maxRows ≤ 64` | `maxRows` 略大于真实最大行数 | 触顶 `maxRows` 或被弹窗遮挡时标记 `complete = false` |

### 插件侧（Lua）
1. **按需声明 `dataTier`，不要无脑选 `XL`**
   - 只用 `State` 或 `GlyphModule` → `dataTier = "none"`
   - 日常事件/查询 → `"S"` 或 `"M"`
   - 大流量扫描 → `"L"` 或 `"XL"`
2. **`State` 回调必须极快且不放无意义抖动字段**
   - `State` 每帧执行，不要在里面扫全背包或拼大字符串；不要放每帧都变的毫秒时间戳（会导致无谓满帧刷新）。
   - 所有可能为 Secret 的 API 必须先用 `pcall` + `issecretvalue` 过滤。
3. **初始化时一次性注册好 Topic，停用时调用 `app:Unregister()`**
   - 避免运行期频繁动态新增 Topic；停用功能时调用 `app:Unregister()` 自动清理队列、状态槽与字形模块。
4. **`GlyphModule` 留合理上限并实现 `onRebuild`**
   - `fields` 按实际最长字符数留 1–2 字余量即可；`maxRows` 要大于实际可能出现的最大行数（否则顶满会被标为 `complete=False`）。
   - `rows` 模块里有动态 Secret 绑定时，务必提供 `onRebuild` 以便窗口缩放后自动恢复绑定。
5. **所有 `HandleQuery` / `HandleCall` 做好参数校验与前置保护**
   - 参数非法返回 `nil, "BAD_PARAMS"`；UI 未就绪返回 `nil, "UNREADABLE"`；切勿假设游戏 UI 一定处于预期状态。

### 应用侧（Python）
1. **默认 `ReadOnly`，最小化 `Interactive` 窗口**
   - 只读场景绝不切 `Interactive`；需要上行时用 `try ... finally: client.control(ControlAction.SET_READONLY)` 兜底。
   - **任何紧急情况按 `F10`**，Daemon 会立刻中止输入并强制回退 `ReadOnly`。
2. **回调线程严禁做耗时/阻塞操作**
   - `WowBridgeClient` 的 `@on_state` / `@on_event` / `@on_stream` / `@on_glyph` 运行在后台读线程。**不要在回调里做网络请求、写慢盘或再调 `app.query()`**，请转交 `queue`、工作线程或改用 `AsyncWowBridgeClient`。
3. **SACK 与自动重试保持默认关闭，按需开启**
   - 默认 `max_retries=0`、`max_sack_rounds=0` 是为了保护稀缺上行通道。
   - 仅在传输大体积且不允许重头再来的响应时，显式传 `max_sack_rounds=2`；幂等短查询确有必要时才传 `max_retries=1`。
4. **正确处理 `TIMEOUT_UNCERTAIN`**
   - 有副作用的 `call()` 返回 `TIMEOUT_UNCERTAIN` 时**绝不可盲目重试**，必须先用 `query()` / `state()` 核对游戏内真实状态。
5. **按需订阅命名空间，保持 `include_aux_roi=False`**
   - 初始化客户端时传入 `namespaces=["my.addon"]`，且非视觉调试场景不要开启 `include_aux_roi=True`，避免拉取无用的原始图像流量。

---

## 6. 常用联调命令速查

### 游戏内聊天框（`/wb9`）

| 命令 | 用途 |
|---|---|
| `/wb9 diag` | 查看发包统计、队列深度与丢包 |
| `/wb9 apps` | 查看当前已注册插件及各自预算占用 |
| `/wb9 glyph` | 查看字形画布状态与尺寸 |
| `/wb9 glyph human \| machine` | 切人类可读字体排查内容 / 切回机读模式 |
| `/wb9 glyph hide \| show` | 临时隐藏 / 恢复字形画布 |
| `/wb9 pos <x> <y>` | 调整屏幕左上角信标位置（避开遮挡物） |

### 命令行 CLI（`wow-bridge`）

```bash
wow-bridge status                           # 查看链路连接与模式
wow-bridge stats --watch                    # 实时健康仪表盘（看 CRC、延迟、队列、拥塞）
wow-bridge glyph --watch                    # 实时查看字形画布各模块解码结果
wow-bridge watch --ns my.addon --glyph      # 实时打印指定插件的 State / Event / Stream / Glyph
wow-bridge control interactive              # 切换交互模式（用完切回 readonly）
wow-bridge query my.addon bag.free          # 手工测试只读 Query
wow-bridge call my.addon buy '{"id":101}' --hardware-click
wow-bridge key 1 --mod shift --hold-ms 35   # 手工测试安全物理按键输入（需 Interactive 且 WoW 在前台）
```

> **快速判断链路是否健康**：在 `wow-bridge stats --watch` 中看到 `Link: locked`、`Congestion: NONE`、`crc=100.00%`、`lost_est=0`、`evicted=0` 即表示通道处于最佳状态。排障日志位于 `%LOCALAPPDATA%\wow-bridge\logs\wow-bridge-daemon.log`。

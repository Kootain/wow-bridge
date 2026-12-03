# `wow-bridge-domains` Rust 单例守护进程重构方案与任务规范

> **状态**：✅ **WP-1 / WP-2 / WP-3 / WP-4 全部完成并实机验收通过**（详见验收与进度文档：[RUST_DAEMON_REFACTOR_PROGRESS.md](./RUST_DAEMON_REFACTOR_PROGRESS.md)）
> **适用仓库**：
> - Layer 1 基座仓库：`e:\Code\wow\wow-bridge`（严格 0% 游戏语义）
> - Layer 2 域仓库：`e:\Code\wow\wow-bridge-domains`（主交付仓）
> **最终交付产物**：单一可执行单例进程 `wow-domains-daemon.exe` + 瘦身后的跨进程双层 SDK（Python）+ 升级版 Domain Inspector Overlay。

---

## 1. 背景与重构目标

### 1.1 当前架构痛点
当前 Layer 2（`wow-bridge-domains`）的实现驻留在 Python SDK 进程内。当多个外部应用（如 Overlay、战斗助手、拍卖行采集器、背包整理脚本）同时接入 `wow-bridge-daemon` 时，存在四个结构性问题：
1. **状态分叉（State Fork）**：每个外部进程各维护一份 `State` / `Glyph` / `Stream("registry")` 解码副本，状态互相不可见，且重复反序列化相同光学帧。
2. **重复查询与光学上行浪费**：多个进程各自发起 `bags.snapshot` / `apps.list` 等慢查询，彼此无法共享缓存。
3. **写操作冲突与 `Interactive` 模式竞态**：多个进程同时发起 `Call` / `interactive_session()`，极易在 `SetInteractive` / `SetReadonly` 切换及 `/wb9` 注入时互相踩踏。
4. **跨语言重复建设**：未来若引入 TypeScript / Go / Rust 外部应用，必须把所有位掩码解码、Glyph 表格解析、依赖校验逻辑再写一遍。

### 1.2 重构目标
1. **单一单例进程（Single-Binary Singleton）**：
   - 将当前 Python 侧的 `wow_domains` 域解码、状态聚合、共享查询缓存、写锁与 `Interactive` 仲裁、外部客户端生命周期追踪全部用 **Rust** 重写。
   - 在 `wow-bridge-domains/daemon` 中通过 Cargo 依赖组合 `wow-bridge` 的 `wb-*` crates，编译为单个可执行文件 `wow-domains-daemon.exe`。
   - 复用 `wb-daemon` 的 `SingleInstanceLock` 与 `%LOCALAPPDATA%\wow-bridge\daemon.json`（默认 `127.0.0.1:19730`），在操作系统层面保证本机最多只运行一个守护进程实例（与原生 `wow-bridge-daemon.exe` 互斥，零配置无缝替换）。
2. **双仓严格物理隔离（Strict Repo Isolation）**：
   - `wow-bridge` 仓库 **0% 游戏语义**、**0% 反向依赖** `wow-bridge-domains`。
   - `wow-bridge` 只新增极简、业务无关的通用扩展插槽（`Ext` 协议帧 + `DaemonExtension` Trait）。
   - `wow-bridge-daemon.exe` 仍可脱离 `wow-bridge-domains` 独立编译运行。
3. **单连接、双层能力暴露（Dual-Layer IPC over Single Connection）**：
   - 对最上层应用（Python / TS / Rust / CLI），通过同一条 TCP IPC 连接同时暴露：
     - **Low-Level 基座能力**：现有全部 `wow-bridge` 协议（`StateFrame` / `Event` / `Stream` / `Glyph` / `AuxRoi` / `Query` / `Call` / `PressKey` / `Control` / `Status` / `Manifest`），100% 向后兼容现有 `wow-bridge` CLI 及旧客户端。
     - **High-Level Domain 能力**：通过 `Ext` 通道提供的统一域协议（`domain.subscribe` / `domain.get` / `domain.query` / `domain.action` / `domain.session` + 服务端推送 `domain.snapshot` / `domain.delta` / `domain.event`）。
   - 纯 High-Level 客户端在握手后可将 Low-Level 推送开关设为 `false`（`include_state=false, include_events=false, include_streams=false, include_glyph=false`），只接收 `domain.*` 增量，实现**零冗余流量**；混合客户端可按需同时开启两者。

---

## 2. 架构红线（不可违背）

以下红线在所有 Work Package（WP）评审中均为 **一票否决项**：

1. **`wow-bridge` 洁净度红线**：`e:\Code\wow\wow-bridge` 下任何代码、注释、错误码中 **禁止出现** WoW 游戏概念（禁止出现 `combat` / `vitals` / `inventory` / `auction` / `domain.core` / `dom_v` 等字符串或结构体）。
2. **依赖方向红线**：只允许 `wow-bridge-domains -> wow-bridge` 单向依赖；禁止反向依赖或循环依赖。
3. **热路径零阻塞红线**：`wb-daemon` 主循环的 `OpticalEngine::tick()` 与 `IpcHub` 广播路径严禁被 `DaemonExtension` 阻塞（扩展回调必须非阻塞/纯内存计算，耗时 I/O 或异步逻辑须由内部状态机或非阻塞通道驱动）。
4. **Layer 2 职责边界红线**：`wd-core` 只提供 **Facts（事实状态）+ Atomic Capabilities（原子动作）+ 基础设施仲裁（缓存/写锁/存活追踪）**，严禁写入任何策略/AI/自动化业务循环（如自动打怪、自动压价逻辑）。
5. **向后兼容红线**：
   - WoW 端 Lua 插件组（`addon/WowBridgeDomains_*`）**无需改动**即可与新 `wow-domains-daemon.exe` 对接（严格兼容当前已部署的 Plan A+B 线协议）。
   - 现有 `wow-bridge` CLI（`status` / `watch` / `query` / `call` / `control`）与未修改的 `WowBridgeClient` 必须无需改动即可直连 `wow-domains-daemon.exe`。
6. **文档活体维护红线**：每个 WP 交付前，若遇到新坑或架构细则调整，必须同步回写至 `docs/MODULE_DEV_GUIDE.md` 第 5 节。

---

## 3. 总体架构与仓库目录布局

### 3.1 进程内与跨进程数据流

```mermaid
flowchart TB
    subgraph WOW["WoW Client (Lua AddOns — 无需改动)"]
        L1A["WowBridge (Optical + Glyph + /wb9)"]
        L2A["WowBridgeDomains_* (Core/Combat/World/Inventory/Auction)"]
    end

    subgraph PROC["单可执行单例进程: wow-domains-daemon.exe"]
        subgraph WB["wow-bridge crates (Layer 1 — 0% 游戏语义)"]
            OPT["OpticalEngine (Capture + PHY + Glyph)"]
            ARB["UplinkArbiter + UplinkWorker"]
            HUB["IpcHub (TCP :19730 + Local Sink client_id=0)"]
            TRAY["NativeTray + SingleInstanceLock"]
        end

        subgraph WD["wow-bridge-domains crates (Layer 2 — 游戏域真源)"]
            EXT["WowDomainsExtension (impl DaemonExtension)"]
            STORE["DomainStore (全量状态真源 + 增量 Diff)"]
            CACHE["SharedQueryCache (TTL + Event 驱动失效)"]
            WLOCK["WriteArbiter (全局写锁 + Interactive 引用计数)"]
            CLI_TRK["ClientTracker (客户端存活 + 绑定 App 追踪)"]
        end

        OPT -- "进程内直连 Tap (零序列化)" --> EXT
        EXT -- "client_id=0 Local RPC (无 TCP)" --> ARB
        ARB -- "hub.send_to_client(0, msg)" --> HUB
        HUB -- "local_sink -> on_local_rpc_msg()" --> EXT
        HUB -- "ClientMsg::Ext + ClientLifecycle" --> EXT
        EXT -- "hub.send_to_client(cid, ExtResp/ExtEvent)" --> HUB
    end

    subgraph APPS["外部多进程应用 (均连同一端口 19730)"]
        A1["Overlay (High-Level Only)"]
        A2["Combat Bot (High-Level + Low-Level PressKey)"]
        A3["AH Collector (High-Level Query/Action)"]
        A4["wow-bridge CLI (Pure Low-Level 兼容)"]
    end

    WOW <== "Optical Downlink / Uplink" ==> OPT
    ARB ==> WOW
    HUB <== "Single TCP MsgPack Framing" ==> A1
    HUB <== "Single TCP MsgPack Framing" ==> A2
    HUB <== "Single TCP MsgPack Framing" ==> A3
    HUB <== "Single TCP MsgPack Framing" ==> A4
```

### 3.2 物理目录与 Cargo Workspace 布局

#### A. `e:\Code\wow\wow-bridge`（仅最小业务无关增量）
```text
wow-bridge/
├── daemon/
│   └── crates/
│       ├── wb-types/src/ipc.rs          # [改] 新增 Ext/ExtResp/ExtEvent + ClientLifecycleEvent + LOCAL_EXTENSION_CLIENT_ID
│       ├── wb-ipc/src/hub.rs            # [改] 转发 Ext、客户端上下线事件通知、client_id=0 本地响应回流通道
│       ├── wb-daemon/src/
│       │   ├── extension.rs             # [新] DaemonExtension trait + ExtensionContext + LocalRpcAction
│       │   ├── runtime.rs               # [改] 新增 run_daemon_with_extension(...)；原 run_daemon 保持签名转发 None
│       │   └── lib.rs                   # [改] 导出 extension 模块与 run_daemon_with_extension
└── sdk/python/src/wow_bridge/
    ├── types.py                         # [改] 新增 ExtResponse / ExtEvent
    ├── client.py                        # [改] 新增 ext_request() / on_ext_event() / on_reconnect()
    └── async_client.py                  # [改] 同步新增异步版 ext_request() / on_ext_event() / ext_events()
```
> **不改动**：`wb-capture`、`wb-glyph`、`wb-input`、`wb-proto`、`wb-tray`、`wb-daemon/src/optical.rs`、`wb-daemon/src/uplink.rs`、`wb-daemon/src/uplink_worker.rs`、`addon/WowBridge/*`。

#### B. `e:\Code\wow\wow-bridge-domains`（新建 Rust Daemon + 瘦身 Python SDK）
```text
wow-bridge-domains/
├── docs/
│   ├── DESIGN.md                        # [WP-4 更新]
│   ├── MODULE_DEV_GUIDE.md              # [WP-4 回写避坑]
│   └── RUST_DAEMON_REFACTOR_SPEC.md     # [本文件]
├── addon/                               # [无需改动]
├── daemon/                              # [WP-2 新建 Rust Workspace]
│   ├── Cargo.toml                       # workspace members = ["crates/wd-types", "crates/wd-core", "crates/wd-daemon"]
│   └── crates/
│       ├── wd-types/                    # 域状态结构体、Ext 请求/响应 DTO、错误码枚举（纯数据，可被未来 Rust App 复用）
│       │   ├── Cargo.toml
│       │   └── src/
│       │       ├── lib.rs
│       │       ├── protocol.rs          # Ext 通道请求/响应/推送消息体 (MessagePack)
│       │       ├── error.rs             # 统一错误码 (DOMAIN_NOT_LOADED, CAPABILITY_NOT_ACTIVE, WRITE_LOCK_TIMEOUT...)
│       │       ├── core.rs              # HubState, UiPanelsState, AppSummary, AppInfo, DomainCatalogEntry, ExternalClientInfo
│       │       ├── combat.rs            # VitalsState, UnitVitals, AurasState, AuraEntry, CastingState, CastEvent, CooldownsState, CooldownEntry
│       │       ├── world.rs             # ZoneState, NavState
│       │       ├── inventory.rs         # SummaryState, BagItem, BagSnapshot, BankSnapshot, EquipmentSnapshot, CurrencyEntry, LootEvent
│       │       └── auction.rs           # AuctionStatusState (Phase 1 shell)
│       ├── wd-core/                     # 核心引擎：实现 wb_daemon::DaemonExtension
│       │   ├── Cargo.toml
│       │   └── src/
│       │       ├── lib.rs
│       │       ├── extension.rs         # WowDomainsExtension (impl DaemonExtension) 路由与生命周期
│       │       ├── store.rs             # DomainStore (全量真源 + 版本号 rev + 字段级/域级 Diff 生成器)
│       │       ├── decoder/             # 各域 Lua 线协议 & Glyph 表格解码器（复用 wb_proto::minipack::MpValue）
│       │       │   ├── mod.rs           # 通用解析器：parse_duration_text / parse_int / expand_grouped_caps / as_str_list
│       │       │   ├── core.rs
│       │       │   ├── combat.rs
│       │       │   ├── world.rs
│       │       │   ├── inventory.rs
│       │       │   └── auction.rs
│       │       ├── cache.rs             # SharedQueryCache (按 key 缓存 + TTL + 并发请求合并 Singleflight + Event 驱动失效)
│       │       ├── write_arbiter.rs     # 全局写操作 FIFO 互斥队列 + Interactive 引用计数与安全回退 ReadOnly
│       │       ├── subscriptions.rs     # 按 client_id 维护 High-Level 订阅表与增量分发
│       │       └── clients.rs           # 外部客户端存活与 App 绑定注册表
│       └── wd-daemon/                   # 可执行入口：生成 wow-domains-daemon.exe
│           ├── Cargo.toml               # [[bin]] name = "wow-domains-daemon"
│           └── src/
│               └── main.rs              # 复用 wb_daemon::parse_args / tray / logging，注入 WowDomainsExtension
└── sdk/python/                          # [WP-3 瘦身改造]
    └── src/wow_domains/
        ├── client.py                    # [新] WowDomainsClient（单连接双层封装，管理 domain.subscribe 缓存与低层透传）
        ├── base.py                      # [改] 瘦身为薄封装基类，移除本地 Lua/位掩码/Glyph 解码与本地 Stream("registry") 缓存
        ├── core/ ... auction/           # [改] 从 WowDomainsClient 读取服务端同步的强类型状态，转发 domain.get / domain.action
        └── tools/overlay.py             # [改] 接入 High-Level 推送，新增“已连接客户端 & 写锁状态”面板
```

#### C. Cargo 跨仓依赖写法（`wow-bridge-domains/daemon/Cargo.toml`）
```toml
[workspace]
resolver = "2"
members = [
    "crates/wd-types",
    "crates/wd-core",
    "crates/wd-daemon",
]

[workspace.dependencies]
# 指向同级隔离仓库 wow-bridge（与当前环境 e:\Code\wow\{wow-bridge, wow-bridge-domains} 一致）
wb-types  = { path = "../../wow-bridge/daemon/crates/wb-types" }
wb-proto  = { path = "../../wow-bridge/daemon/crates/wb-proto" }
wb-ipc    = { path = "../../wow-bridge/daemon/crates/wb-ipc" }
wb-tray   = { path = "../../wow-bridge/daemon/crates/wb-tray" }
wb-daemon = { path = "../../wow-bridge/daemon/crates/wb-daemon" }

serde = { version = "1", features = ["derive"] }
serde_bytes = "0.11"
rmp-serde = "1"
tokio = { version = "1", features = ["full"] }
tracing = "0.1"
```

---

## 4. 进程内通信契约（`wb-daemon` ↔ `wd-core`）

### 4.1 `wb-types/src/ipc.rs` 增量规范

1. **保留本地扩展虚拟客户端 ID**：
   ```rust
   /// Reserved `client_id` for an in-process `DaemonExtension` issuing local RPCs
   /// (`Query` / `Call` / `PressKey` / `Control`). External TCP clients start at `1`.
   pub const LOCAL_EXTENSION_CLIENT_ID: u64 = 0;
   ```
2. **`ClientMsg` 新增一个通用变体**（`#[serde(tag = "type", rename_all = "snake_case")]`）：
   ```rust
   /// Generic business-agnostic extension request routed to `DaemonExtension`.
   Ext {
       client_req_id: u64,
       channel: String,
       #[serde(with = "serde_bytes")]
       payload: Vec<u8>,
   },
   ```
3. **`ServerMsg` 新增两个通用变体**：
   ```rust
   /// Response to a client's `ClientMsg::Ext` request.
   ExtResp {
       client_req_id: u64,
       ok: bool,
       error_code: Option<String>,
       error: Option<String>,
       #[serde(with = "serde_bytes")]
       payload: Vec<u8>,
   },
   /// Server-pushed extension event/snapshot/delta on a named channel.
   ExtEvent {
       channel: String,
       rev: u64,
       #[serde(with = "serde_bytes")]
       payload: Vec<u8>,
   },
   ```
4. **客户端连接生命周期事件**（供 `wb-ipc` 通知 `wb-daemon` 与 `DaemonExtension`）：
   ```rust
   #[derive(Debug, Clone, PartialEq, Eq)]
   pub enum ClientLifecycleEvent {
       Connected {
           client_id: u64,
           client_name: String,
           sdk_version: String,
       },
       Disconnected {
           client_id: u64,
       },
   }
   ```
   > `InboundClientRequest` 可保持不变，或新增 `pub enum InboundHubEvent { Request(InboundClientRequest), Lifecycle(ClientLifecycleEvent) }`；为避免破坏现有调用点（如集成测试），推荐在 `IpcHub::start` 保持原签名不变，并新增 `IpcHub::subscribe_lifecycle(&self) -> mpsc::UnboundedReceiver<ClientLifecycleEvent>` 或在 `HubInner` 中注册 `lifecycle_tx`。

### 4.2 `wb-ipc/src/hub.rs` 增量规范

1. **转发 `ClientMsg::Ext`**：
   - 在 `handle_client` 的 reader loop（当前第 690 行附近）将 `ClientMsg::Ext { .. }` 一并转发至 `inbound_tx`。
2. **本地扩展响应回流（零改动 `UplinkArbiter` 的关键设计）**：
   - 在 `HubInner` 中新增 `local_sink: StdMutex<Option<mpsc::UnboundedSender<ServerMsg>>>`。
   - 提供 `IpcHub::register_local_sink(&self) -> mpsc::UnboundedReceiver<ServerMsg>`。
   - 在 `IpcHub::send_to_client(&self, client_id: u64, msg: ServerMsg) -> bool` 顶部增加分支：
     ```rust
     if client_id == LOCAL_EXTENSION_CLIENT_ID {
         if let Ok(guard) = self.inner.local_sink.lock() {
             if let Some(tx) = guard.as_ref() {
                 return tx.send(msg).is_ok();
             }
         }
         return false;
     }
     ```
   - 效果：当 `wd-core` 以 `client_id = 0` 提交 `Query` / `Call` / `PressKey` 给 `UplinkArbiter` 时，所有 `QueryResult`、`CallResult`、`CallProgress`、`CallStreamChunk`、`PressKeyResult` 会原封不动回流到 `local_sink`，**完全不经 TCP，且 `UplinkArbiter` 零代码修改**。
3. **客户端上下线通知**：
   - 在 `HubInner` 新增 `lifecycle_tx: StdMutex<Option<mpsc::UnboundedSender<ClientLifecycleEvent>>>` 与 `IpcHub::register_lifecycle_sink(&self) -> mpsc::UnboundedReceiver<ClientLifecycleEvent>`。
   - 在 `handle_client` 发送 `HelloAck(ok=true)` 成功后立即发送 `ClientLifecycleEvent::Connected { client_id, client_name, sdk_version }`。
   - 在 `handle_client` 步骤 4（`inner.clients.write().unwrap().remove(&client_id)`）后**无论正常关闭、慢客户端驱逐还是 TCP 断连**，必须发送 `ClientLifecycleEvent::Disconnected { client_id }`（用 Drop guard 保证不会漏发）。
4. **注意 `Hello` 默认行为**：
   - 客户端刚连接时默认 `Subscription::default()` 的 `include_*` 为 `true`。纯 High-Level 客户端在 `Hello` 后若希望完全关闭 Low-Level 推送，可以：
     - 立即发送 `Subscribe { namespaces: [], include_state: false, include_events: false, include_streams: false, include_aux_roi: false, include_glyph: false, include_status: true }`；
     - **或者**（建议在 WP-1 一并支持，向后兼容）：在 `ClientMsg::Hello` 中新增可选字段 `#[serde(default)] defer_initial_replay: bool`（默认 `false`），若为 `true`，`wb-ipc` 跳过 `unicast_initial_snapshots`，等待客户端首条 `Subscribe` 再决定是否推送 Low-Level 数据，彻底消除握手首帧的冗余流量。

### 4.3 `wb-daemon` 扩展插槽（`extension.rs` & `runtime.rs`）

在 `wb-daemon/src/extension.rs` 中定义纯业务无关的 Trait 与上下文：

```rust
use wb_types::input::{KeyModifier, UplinkMode};
use wb_types::ipc::{
    ClientLifecycleEvent, ControlAction, DaemonStatusPayload, QueryItemReq, ServerMsg,
};
use wb_types::proto::CodecKind;

/// Commands emitted by a `DaemonExtension` back into `wb-daemon` runtime (processed synchronously in the event loop).
#[derive(Debug, Clone)]
pub enum ExtensionAction {
    /// Send `ServerMsg::ExtResp` to a specific external TCP client.
    SendExtResp {
        client_id: u64,
        client_req_id: u64,
        ok: bool,
        error_code: Option<String>,
        error: Option<String>,
        payload: Vec<u8>,
    },
    /// Send `ServerMsg::ExtEvent` to a specific external TCP client.
    SendExtEvent {
        client_id: u64,
        channel: String,
        rev: u64,
        payload: Vec<u8>,
    },
    /// Submit a local `Query` into `UplinkArbiter` as `LOCAL_EXTENSION_CLIENT_ID (0)`.
    LocalQuery {
        local_req_id: u64,
        items: Vec<QueryItemReq>,
        idle_timeout_ms: u32,
        max_retries: u8,
        retry_on_chunk_loss: bool,
        max_sack_rounds: u8,
    },
    /// Submit a local `Call` into `UplinkArbiter` as `LOCAL_EXTENSION_CLIENT_ID (0)`.
    LocalCall {
        local_req_id: u64,
        ns: String,
        method: String,
        params: Vec<u8>,
        codec: CodecKind,
        allow_hardware_click: bool,
        streaming: bool,
        idle_timeout_ms: u32,
        max_sack_rounds: u8,
    },
    /// Submit a local `ControlAction` (e.g., SetInteractive / SetReadonly).
    LocalControl {
        action: ControlAction,
    },
}

/// Read-only runtime view passed into every `DaemonExtension` hook.
pub struct ExtensionContext<'a> {
    pub uplink_mode: UplinkMode,
    pub actions: &'a mut Vec<ExtensionAction>,
}

impl<'a> ExtensionContext<'a> {
    pub fn emit(&mut self, action: ExtensionAction) {
        self.actions.push(action);
    }
}

pub trait DaemonExtension: Send + 'static {
    /// Extension display name for logs (e.g., `"wow-domains"`).
    fn name(&self) -> &'static str;

    /// Called when WoW `/reload` epoch changes (extension MUST reset epoch-scoped state & caches).
    fn on_epoch_changed(&mut self, ctx: &mut ExtensionContext<'_>);

    /// Zero-copy in-process tap of Low-Level server messages (`Manifest`, `StateFrame`,
    /// `Event`, `Stream`, `GlyphSnapshot`, `GlyphDelta`, `Status`).
    fn on_server_msg(&mut self, msg: &ServerMsg, ctx: &mut ExtensionContext<'_>);

    /// Called when an external client sends `ClientMsg::Ext`.
    fn on_ext_request(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        channel: &str,
        payload: &[u8],
        ctx: &mut ExtensionContext<'_>,
    );

    /// Called when a `LocalQuery` / `LocalCall` originated by this extension receives a response
    /// (`QueryResult` / `CallResult` / `CallProgress` / `CallStreamChunk`).
    fn on_local_rpc_msg(&mut self, msg: ServerMsg, ctx: &mut ExtensionContext<'_>);

    /// Called when an external IPC client connects or disconnects.
    fn on_client_lifecycle(&mut self, ev: ClientLifecycleEvent, ctx: &mut ExtensionContext<'_>);

    /// Called when `uplink_mode` changes (including emergency hardware Kill Switch!).
    fn on_uplink_mode_changed(&mut self, mode: UplinkMode, ctx: &mut ExtensionContext<'_>);

    /// Periodic non-blocking tick (~60Hz / capture tick, extension handles its own timers & timeouts).
    fn on_tick(&mut self, ctx: &mut ExtensionContext<'_>);
}
```

**`runtime.rs` 集成要点**：
- 保留原 `pub async fn run_daemon(...)` 签名，内部直接调用 `run_daemon_with_extension(..., None).await`。
- 新增 `pub async fn run_daemon_with_extension(..., mut ext: Option<Box<dyn DaemonExtension>>)`。
- 事件循环 `tokio::select!` 增加两个分支（仅当 `ext.is_some()` 时激活）：
  1. `Some(local_msg) = local_rx.recv()` → 调用 `ext.on_local_rpc_msg(local_msg, &mut ctx)` 并排干 `actions`。
  2. `Some(life_ev) = lifecycle_rx.recv()` → 调用 `ext.on_client_lifecycle(life_ev, &mut ctx)` 并排干 `actions`。
- 在 `OpticalEngine::tick()` 产出 `epoch_changed`、`state_frame`、`glyph_delta`、`manifest`、`completed(Event/Stream)`、`status` 时，**在发送给 `hub` 之前或紧随其后**，以 `&ServerMsg` 引用同步喂给 `ext.on_server_msg(&msg, &mut ctx)`（无序列化开销！），然后排干 `actions`。
- **Kill Switch 联动**：当硬件 Kill Switch 或托盘/外部 `Control` 将 `uplink_mode` 切回 `ReadOnly` 时，立即触发 `ext.on_uplink_mode_changed(UplinkMode::ReadOnly, &mut ctx)`，确保 `wd-core` 的 `WriteArbiter` 立刻感知并中止等待中的写锁请求、重置引用计数。

---

## 5. 对外双层 IPC 协议规范（High-Level `Ext` 通道）

所有 `Ext` 消息的 `payload` 统一使用 **MessagePack named map**（`rmp_serde::to_vec_named` / Python `msgpack.packb(..., use_bin_type=True)`），与 `wow-bridge` 现有 IPC 编码完全一致，零新增序列化依赖。

### 5.1 通道一览表

| 方向 | `channel` | 语义 |
|---|---|---|
| C → S (`Ext`) | `domain.subscribe` | 订阅指定的域/能力（或 `["*"]` 全量订阅），服务端立即单播当前 `domain.snapshot` |
| C → S (`Ext`) | `domain.unsubscribe` | 取消部分或全部域订阅 |
| C → S (`Ext`) | `domain.get` | 一次性读取服务端内存中的域状态快照（或触发带共享缓存的慢查询 Query） |
| C → S (`Ext`) | `domain.action` | 执行需要写锁与可选 `Interactive` 仲裁的域写操作（`Call`） |
| C → S (`Ext`) | `domain.session` | 外部客户端声明自身角色 / 绑定 WoW App / 申请或释放长生命周期 `Interactive` 租约 |
| C → S (`Ext`) | `domain.info` | 获取守护进程域层元信息（版本、已加载域、连接客户端列表、写锁状态、缓存命中率） |
| S → C (`ExtEvent`) | `domain.snapshot` | 客户端首次订阅或 `/reload` epoch 切换后推送的完整对齐快照 |
| S → C (`ExtEvent`) | `domain.delta` | 仅包含发生变化的 `domain.capability` 增量更新（避免重复传输未变字段） |
| S → C (`ExtEvent`) | `domain.event` | 已解码的强类型域事件（`core.app_changed`, `combat.cast`, `combat.state`, `combat.encounter`, `combat.player_dead`, `inventory.changed`, `inventory.loot_item`, `inventory.loot_money`） |

### 5.2 请求与响应详细 Schema

#### (1) `domain.subscribe`
- **Request payload**:
  ```json
  {
    "domains": ["core", "combat", "world", "inventory", "auction"],
    "include_events": true,
    "push_min_interval_ms": 0
  }
  ```
  - `domains` 支持域粒度（`"combat"`）、能力粒度（`"combat.vitals"`）或通配符（`"*"`）。
  - `push_min_interval_ms`：可选客户端限流（如 Overlay 可设 `50ms` 降频至 20Hz，高频战斗脚本设 `0` 实时推送）。
- **Response (`ExtResp`)**:
  ```json
  {
    "subscribed": ["core", "combat", "world", "inventory", "auction"],
    "rev": 42
  }
  ```
- **副作用**：`ExtResp` 发出后紧接着向该 `client_id` 单播一条 `ExtEvent(channel="domain.snapshot", rev=42, payload=...)`，包含其订阅范围内的所有当前状态。

#### (2) `domain.snapshot` / `domain.delta`（`ExtEvent`）
- **`domain.snapshot` payload**:
  ```json
  {
    "epoch_id": 7,
    "rev": 42,
    "updated_at_ns": 1764583200000000000,
    "core": {
      "hub": { ... },
      "external_clients": [ ... ],
      "write_lock": { "holder_client_id": null, "holder_name": null, "queue_len": 0, "interactive_refs": 0 }
    },
    "combat": {
      "vitals": { ... },
      "auras": { ... },
      "casting": { ... },
      "cooldowns": { ... }
    },
    "world": {
      "zone": { ... },
      "nav": { ... }
    },
    "inventory": {
      "summary": { ... }
    },
    "auction": {
      "status": { ... }
    }
  }
  ```
- **`domain.delta` payload**：结构与 `domain.snapshot` 完全一致，但**只包含自上次推送给该客户端以来发生变化的能力键**；若某能力被清空/卸载（例如 `/reload` 或能力停用），在 `"removed": ["combat.auras"]` 列表中显式标出。
- **反压与合并（Conflation）**：
  - 高频帧（如 `world.nav`、`combat.vitals`）在 `push_min_interval_ms` 窗口内若多次变更，只发送最新值，绝不堆积旧快照。
  - `domain.event` 为有序事件流，不合并。

#### (3) `domain.get`（内存读取 + 共享缓存慢查询）
- **Request payload**:
  ```json
  {
    "domain": "inventory",
    "capability": "items",
    "method": "bags.snapshot",
    "params": {},
    "cache_policy": "default",
    "max_age_ms": 5000,
    "timeout_ms": 10000
  }
  ```
  - `cache_policy`:
    - `"default"`：优先命中 `SharedQueryCache`（在 `max_age_ms` 内且未被事件失效则 0ms 直接返回，并附带 `from_cache: true, age_ms: ...`）。
    - `"refresh"`：强制穿透缓存向 WoW 发起一次 `LocalQuery` 并回填缓存。
    - `"cache_only"`：仅读缓存，未命中返回 `error_code = "CACHE_MISS"`（绝不触发上行）。
  - **并发请求合并（Singleflight）**：当客户端 A 和客户端 B 在 100ms 内同时请求 `inventory.items / bags.snapshot` 且缓存未命中时，`wd-core` **只向 WoW 发出 1 次 `LocalQuery`**，返回后同时应答 A 和 B 并写入缓存！
  - **事件驱动精准失效（Event-Driven Invalidation）**：
    - 收到 `domain.inventory` 的 `Event("changed")` → 立即失效 `inventory:bags.snapshot`、`inventory:bags.item_count:*`、`inventory:bank.snapshot`、`inventory:equipment.snapshot`。
    - 收到 `domain.core` 的 `Event("app.changed")` 或 `Stream("registry")` 变化 → 立即失效 `core:apps.list`、`core:domains.catalog`。
    - 收到 `on_epoch_changed`（`/reload`）→ 清空全部缓存。
  - **支持读取纯内存状态**：当 `method == "state"` 时，直接从 `DomainStore` 返回对应能力的当前状态对象（适合无长连接订阅的一次性脚本）。
- **Response (`ExtResp`)**:
  ```json
  {
    "data": { ... },
    "from_cache": true,
    "age_ms": 340,
    "rtt_ms": 0.0
  }
  ```

#### (4) `domain.action`（写操作 + 全局写锁 + `Interactive` 仲裁）
- **Request payload**:
  ```json
  {
    "domain": "inventory",
    "capability": "actions",
    "method": "bags.sort",
    "params": {},
    "auto_interactive": true,
    "allow_hardware_click": false,
    "timeout_ms": 8000,
    "lock_timeout_ms": 5000
  }
  ```
- **服务端执行契约（`WriteArbiter`）**：
  1. **前置依赖校验（服务端统一执行，不再依赖每个客户端自己检查）**：
     - 检查 `domain` 是否在 `core.hub.loaded_domains` 中 → 否则立即返回 `ok=false, error_code="DOMAIN_NOT_LOADED"`。
     - 检查 `"{domain}.{capability}"` 是否在 `core.hub.active_caps` 中 → 否则立即返回 `ok=false, error_code="CAPABILITY_NOT_ACTIVE"`。
     - 检查 `core.hub` 是否已就绪 → 否则返回 `error_code="CORE_HUB_UNAVAILABLE"`。
     - 特殊豁免：`domain == "core"` 的控制面方法（`app.start` / `app.stop` / `app.stop_all` / `apps.list` / `domains.catalog`）只要 `core.hub` 就绪即可调用。
  2. **全局写锁（FIFO 串行队列）**：
     - 同一时刻全局只允许 **1 个写操作** 在 WoW 上行执行；后续并发请求按 FIFO 排队，超过 `lock_timeout_ms` 返回 `error_code="WRITE_LOCK_TIMEOUT"`。
     - 若排队中的客户端断连，自动将其移出队列。
  3. **`Interactive` 引用计数与自动恢复**：
     - 若 `auto_interactive == true`：
       - `interactive_refs` 从 `0 -> 1` 时，记录进入前的 `base_uplink_mode`（若原本为 `ReadOnly`，发出 `ExtensionAction::LocalControl(SetInteractive)`）。
       - 当写操作结束（成功、失败、超时或发起客户端断连）且 `interactive_refs` 从 `1 -> 0` 时，若 `base_uplink_mode == ReadOnly`，**保证自动发出 `ExtensionAction::LocalControl(SetReadonly)`**。
     - 若执行期间硬件 **Kill Switch** 触发（`on_uplink_mode_changed(ReadOnly)`），立即清空 `interactive_refs = 0`，当前及排队中要求 `auto_interactive=true` 的请求返回 `error_code="KILL_SWITCH_TRIGGERED"`。
  4. **不可重试不确定态语义**：
     - 底层 `CallResult` 返回 `ResponseStatus::TimeoutUncertain` 时，原样透传 `error_code="TIMEOUT_UNCERTAIN"`，**禁止自动重试**，由调用方按状态核对。
- **Response (`ExtResp`)**:
  ```json
  {
    "ok": true,
    "status": "ok",
    "code": "OK",
    "data": { ... },
    "rtt_ms": 142.5
  }
  ```

#### (5) `domain.session`（客户端身份、App 绑定与长租约）
- **Request payload**:
  ```json
  {
    "op": "register" | "bind_app" | "unbind_app" | "acquire_interactive" | "release_interactive",
    "role": "overlay" | "agent" | "collector" | "script",
    "app_id": "demo.phase1",
    "auto_stop_on_disconnect": false
  }
  ```
- **断连自动清理（彻底消灭僵尸客户端状态）**：
  - 当 `on_client_lifecycle(Disconnected { client_id })` 触发时，`wd-core` 必须在同一事件循环 tick 内自动完成：
    1. 清除该 `client_id` 的所有 `domain.subscribe` 订阅记录。
    2. 释放该 `client_id` 持有的全部 `interactive_refs`（归零且原模式为 `ReadOnly` 时立即恢复 `ReadOnly`）。
    3. 从写锁等待队列移除该 `client_id` 的挂起请求（若正在执行中，等当前 RPC 结束即释放锁）。
    4. 更新 `core.external_clients` 列表并推送增量给订阅者（Overlay 实时可见谁上线/下线）。
    5. 若该客户端绑定了 `app_id` 且声明了 `auto_stop_on_disconnect: true`，且没有其他存活客户端仍绑定同一 `app_id`，则自动发起一次 `LocalCall("domain.core", "app.stop", { id: app_id })`。

### 5.3 统一错误码表（`wd-types/src/error.rs`）

| `error_code` | 含义 | Python 侧映射异常 |
|---|---|---|
| `CORE_HUB_UNAVAILABLE` | 尚未收到 `domain.core.hub` / `registry` | `CoreHubUnavailableError` |
| `DOMAIN_NOT_LOADED` | 目标域插件未在 WoW 加载 | `DomainNotLoadedError` |
| `CAPABILITY_NOT_ACTIVE` | 目标能力未激活（无 App 引用） | `CapabilityNotActiveError` |
| `UNKNOWN_CHANNEL` | 未知的 `Ext` 通道名 | `WowDomainsError` |
| `INVALID_PARAMS` | 请求参数缺失或类型错误 | `ValueError` / `WowDomainsError` |
| `CACHE_MISS` | `cache_policy="cache_only"` 未命中 | `DomainCallError` |
| `WRITE_LOCK_TIMEOUT` | 等待全局写锁超时 | `DomainCallError` |
| `KILL_SWITCH_TRIGGERED` | 硬件急停触发，写操作中止 | `DomainCallError` |
| `READONLY_MODE` | `auto_interactive=false` 且当前为 `ReadOnly` | `DomainCallError` |
| `TIMEOUT_UNCERTAIN` | 上行可能已执行但未收到回包，严禁盲目重试 | `DomainCallError` |
| `ADDON_ERROR` | Lua 端显式返回业务错误（如 `MISSING_DEPS` / `NOT_IMPLEMENTED`） | `DomainCallError` |

---

## 6. Rust `wd-core` 域解码移植清单（严格对齐已部署 Lua 线协议）

> **重要**：Lua 端已采用 Plan A（位置数组 + 位掩码）+ Plan B（`Stream("registry")`），Rust 解码器必须**同时兼容数组格式（现行 Plan A）与 Map 格式（旧版兼容）**，且处理 MiniPack 空表 `{}` 解码为空数组/空 Map 的边界情况（参考 `docs/MODULE_DEV_GUIDE.md` 坑 #5）。

### 6.1 `domain.core`（能力：`core.registry`）
- **输入源 1**：`State("domain.core", "hub")`
  - 数组格式：`[schema_ver: u32, character: String, realm: String, flags_mask: u32]`
  - `flags_mask` 位定义：
    - `bit 0 (1)`: `combat`
    - `bit 1 (2)`: `ui.ah`
    - `bit 2 (4)`: `ui.mail`
    - `bit 3 (8)`: `ui.bank`
    - `bit 4 (16)`: `ui.warband_bank`
    - `bit 5 (32)`: `ui.guild_bank`
    - `bit 6 (64)`: `ui.merchant`
    - `bit 7 (128)`: `ui.profession`
    - `bit 8 (256)`: `ui.trade`
- **输入源 2**：`Stream("domain.core", "registry", mode=Latest)`（变化推送 + 2s 保活）
  - 结构：`{ "d": [domain_names...], "c": { [domain]: [cap_short_names...] }, "a": { [app_id]: state_enum_or_str } }`
  - `c` 展开规则：`{ "combat": ["vitals", "auras"] }` → `["combat.vitals", "combat.auras"]`；若 `c` 为空表/空数组则返回空列表。
  - `a` 状态码映射：`0="STOPPED"`, `1="RUNNING"`, `2="PENDING_START"`, `3="PENDING_STOP"`, `4="MISSING_DEPS"`, `5="ERROR"`（同时兼容字符串直接透传）。
- **输入源 3**：`Event("domain.core", "app.changed")` → 解码为 `domain.event("core.app_changed")` 并失效 `core:apps.list` / `core:domains.catalog` 缓存。
- **Query / Call**：
  - `domain.get("core", "registry", "apps.list")`（默认缓存 TTL `3000ms`）
  - `domain.get("core", "registry", "domains.catalog")`（默认缓存 TTL `5000ms`）
  - `domain.action("core", "registry", "app.start" | "app.stop" | "app.stop_all")`（执行成功后主动失效 `core:apps.list` 与 `core:domains.catalog`）

### 6.2 `domain.combat`（5 项能力）
1. **`combat.vitals`**：
   - `State("domain.combat", "vitals_meta")`：`[flags_mask, power_type, player_hp_max, player_power_max, target_hp_max]`
     - `flags_mask`：`bit0=combat, bit1=player_dead, bit2=target_exists, bit3=target_dead, bit4=target_hostile, bit5=focus_exists`。
   - `GlyphModule("dom_v")`：每行 `[tag, hp, hp_max, power, power_max]`（`tag` 为 `"p"` / `"t"` / `"f"`，数字字符串可能含逗号或无效占位，需做容错整数解析）。
   - 合并规则：当 Glyph 中 `hp_max`/`power_max` 为 `None` 时，回退使用 `vitals_meta` 中 `> 0` 的非 secret 最大值。
   - 三态完整度：`available = glyph_available && mod.is_some()`，`complete = available && mod.complete`。
2. **`combat.auras`**：
   - 四个 Glyph 模块：`dom_pb`（player buffs）、`dom_pd`（player debuffs）、`dom_tb`（target buffs）、`dom_td`（target debuffs）。
   - 每行 `[name, stacks_str, remaining_text]`；调用 Rust 版 `parse_duration_text`（支持 `"27 m"`, `"8.5s"`, `"1 h"`, `"<1m"`, `"12"` 等格式，输出 `remaining_s: Option<f64>`）。
   - 每个列表各自携带 `complete: bool`，整体携带 `available: bool` 与 `complete: bool`。
3. **`combat.casting`**：
   - `State("domain.combat", "casting")`：`[flags_mask, spell_id, spell_name, start_ms, end_ms, target_spell_id, target_spell_name]`
     - `flags_mask`：`bit0=casting, bit1=channeling, bit2=empowered, bit3=not_interruptible, bit4=is_trade_skill, bit5=target_casting, bit6=target_channeling, bit7=target_not_interruptible`。
   - `Event("domain.combat", "cast")` → `domain.event("combat.cast")`。
4. **`combat.cooldowns`**：
   - `GlyphModule("dom_cd")`：每行 `[spell_id_or_gcd, spell_name, remaining_text, charges_str]`。
   - 识别 `"gcd"` 行写入 `gcd_remaining_s`（并单独保留在条目中或按现行 `CooldownsState` 结构保持一致）。
5. **`combat.events`**：
   - `Event("domain.combat", "combat.state" | "encounter" | "player.dead")` → 分别映射为 `domain.event("combat.state" | "combat.encounter" | "combat.player_dead")`。

### 6.3 `domain.world`（2 项能力）
1. **`world.zone`**：
   - `State("domain.world", "zone")`：`[map_id, zone, subzone, inst_name, inst_type_enum, diff_id, flags_mask]`
   - `inst_type_enum`：`0="none", 1="party", 2="raid", 3="pvp", 4="arena", 5="scenario", 6="neighborhood"`。
   - `flags_mask`：`bit0=resting, bit1=indoors`。
2. **`world.nav`**：
   - `State("domain.world", "nav")`：`[pos_x_x100, pos_y_x100, facing_x1000, speed_x10, flags_mask]`
   - 还原规则：`raw < 0` → `None`，否则分别 `/ 100.0`、`/ 100.0`、`/ 1000.0`、`speed = raw / 10.0`。
   - `flags_mask`：`bit0=moving, bit1=mounted, bit2=flying, bit3=skyriding, bit4=swimming, bit5=falling`。

### 6.4 `domain.inventory`（4 项能力）
1. **`inventory.summary`**：
   - `State("domain.inventory", "summary")`：`[copper, free_slots, total_slots, reagent_free, reagent_total, flags_mask]`
   - `flags_mask`：`bit0=bank_open, bit1=warband_bank_open, bit2=guild_bank_open`。
2. **`inventory.items`**（通过 `domain.get` + `SharedQueryCache`）：
   - `bags.snapshot`（默认 TTL `30000ms`，受 `inventory.changed` 失效）
   - `bags.item_count`（按 `item_id` 构造缓存键 `inventory:bags.item_count:{item_id}`，TTL `30000ms`，受 `inventory.changed` 失效）
   - `bank.snapshot`（TTL `30000ms`，受 `inventory.changed` 失效）
   - `equipment.snapshot`（TTL `60000ms`，受 `inventory.changed` 失效）
   - `currencies.list`（TTL `15000ms`）
3. **`inventory.loot`**：
   - `Event("domain.inventory", "changed" | "loot.item" | "loot.money")` → 触发缓存失效并转发 `domain.event`。
4. **`inventory.actions`**（通过 `domain.action` + `WriteArbiter`）：
   - `bags.sort` / `item.move` / `bank.deposit_reagents` / `bank.transfer` / `item.use`（成功后主动失效背包/银行缓存）。

### 6.5 `domain.auction`（Phase 1 壳）
- `State("domain.auction", "status")`：`[flags_mask, owned_count]`（`bit0=open, bit1=busy, bit2=throttled, bit3=implemented`）。
- 保留 `auction.read` / `auction.trade` 的路由与服务端 `NOT_IMPLEMENTED` 透传。

---

## 7. Python SDK 瘦身与 Overlay 改造要求

### 7.1 `wow-bridge` Python SDK 扩展（WP-1）
在 `WowBridgeClient` 与 `AsyncWowBridgeClient` 上新增业务无关的通用扩展 API：
- `ext_request(channel: str, payload: Any = None, *, timeout: float = 10.0) -> ExtResponse`
  - `ExtResponse(ok: bool, error_code: str | None, error: str | None, data: Any)`
  - 自动使用 MessagePack 编码 `payload`，并按 `client_req_id` 等待对应的 `ServerMsg::ExtResp`。
- `on_ext_event(channel: str | None = None)` 回调装饰器，接收 `ExtEvent(channel: str, rev: int, data: Any)`。
- `on_reconnect(fn)` 回调钩子：当底层 TCP 断线重连并重新完成 `Hello` 握手后触发，供上层薄客户端自动重新发送 `domain.subscribe` 与 `domain.session`。
- 构造参数新增 `defer_initial_replay: bool = False`（当纯 High-Level 客户端把 `include_state/events/streams/glyph` 全设 `False` 时，自动置 `True`，握手零多余流量）。

### 7.2 `wow_domains` Python SDK 瘦身规范（WP-3）
1. **新增统一入口 `WowDomainsClient`**：
   ```python
   with WowDomainsClient(
       client_name="my-app",
       domains=["core", "combat", "inventory"],
       low_level=False,  # False=纯 High-Level 零冗余流量；True=同连接开启 Low-Level
   ) as dom:
       # High-Level 能力（直接读服务端同步的共享状态，0 解码逻辑）
       print(dom.combat.vitals.state.player.hp)
       bags = dom.inventory.items.bags_snapshot()   # 自动命中 Daemon 共享缓存
       dom.inventory.actions.sort_bags()            # 自动走 Daemon 全局写锁 & Interactive 仲裁

       # Low-Level 能力（同一条 TCP 连接直接透传）
       dom.bridge.press_key("1")
       print(dom.bridge.status().fps)
   ```
2. **保留向后兼容构造方式**：
   - `CombatDomain(client)` / `CoreDomain(client)` / `WorldDomain(client)` / `InventoryDomain(client)` / `AuctionDomain(client)` 继续可用：既支持传入 `WowDomainsClient`，也支持直接传入已连接的 `WowBridgeClient`（内部自动复用/挂接一个轻量的 `_DomainExtAdapter` 完成 `domain.subscribe`）。
   - 所有公开 Dataclass（`HubState`, `VitalsState`, `AurasState`, `CastingState`, `CooldownsState`, `ZoneState`, `NavState`, `SummaryState`, `ActionResult`）与公开属性名、异常类名 **保持 100% 兼容**。
3. **强制删除的冗余代码**：
   - 删除 Python 侧全部 Lua Plan A 位掩码解码、位置数组解码、`GlyphModule` 行解析、`parse_duration_text` 主解码路径、本地 `Stream("registry")` 监听器与本地 `interactive_session` 竞态逻辑（`interactive_session` 改为调用服务端 `domain.session(acquire_interactive / release_interactive)`）。
   - `wow_domains` Python 包代码量预期缩减 **50%+**，变为纯类型映射 + 薄 RPC 转发层。

### 7.3 Domain Inspector Overlay 改造（WP-3）
- 默认以 `WowDomainsClient(client_name="domain-inspector", domains=["*"], low_level=False)` 启动（除 `include_status=True` 外不拉取任何 Low-Level `StateFrame`/`Glyph` 原文，CPU 与带宽开销进一步降低）。
- 在 `Core` Tab 新增两块实时观测区（直接来自服务端 `core.external_clients` 与 `core.write_lock`）：
  1. **已连接外部客户端列表**（`client_id` / `client_name` / `role` / 绑定 `app_id` / 订阅域）。
  2. **全局写锁与 `Interactive` 租约状态**（当前持锁客户端、等待队列长度、`interactive_refs` 计数）。

---

## 8. 可独立指派的分阶段任务包（Work Packages）

建议按 **WP-1 → WP-2 → WP-3 → WP-4** 顺序推进；其中 **WP-2 的 `wd-types` + `decoder`** 可与 **WP-1** 并行开工。

---

### WP-1：`wow-bridge` 通用扩展插槽与 Python `ext_*` 原语
- **负责仓库**：仅 `e:\Code\wow\wow-bridge`
- **允许修改的文件**：
  - `daemon/crates/wb-types/src/ipc.rs`
  - `daemon/crates/wb-ipc/src/hub.rs`（及 `lib.rs` 导出）
  - `daemon/crates/wb-daemon/src/extension.rs`（新建）
  - `daemon/crates/wb-daemon/src/runtime.rs`
  - `daemon/crates/wb-daemon/src/lib.rs`
  - `sdk/python/src/wow_bridge/{types.py, client.py, async_client.py, __init__.py}`
  - 对应 Rust / Python 单元测试文件
- **禁止触碰**：`wb-capture`、`wb-glyph`、`wb-input`、`wb-proto`、`wb-tray`、`optical.rs`、`uplink.rs`、`addon/`、任何 `wow-bridge-domains` 文件。
- **红线检查**：`git diff` 中不允许出现任何游戏域名词。
- **核心交付**：
  1. `ClientMsg::Ext`、`ServerMsg::ExtResp`、`ServerMsg::ExtEvent`、`ClientLifecycleEvent`、`LOCAL_EXTENSION_CLIENT_ID = 0`、`Hello.defer_initial_replay`。
  2. `IpcHub`：`register_local_sink()`、`register_lifecycle_sink()`、`send_to_client(0, ...)` 回流、Drop guard 保证断连必发 `Disconnected`。
  3. `wb-daemon`：`DaemonExtension` trait + `run_daemon_with_extension(...)`；原 `run_daemon(...)` 100% 兼容。
  4. Python `WowBridgeClient` & `AsyncWowBridgeClient`：`ext_request()`、`on_ext_event()`、`on_reconnect()`、`defer_initial_replay`。
- **客观验收标准**：
  - `cargo test --workspace`（在 `e:\Code\wow\wow-bridge\daemon`）全部通过，含新增测试：
    - `Ext` / `ExtResp` / `ExtEvent` MessagePack 编解码往返测试；
    - Mock `DaemonExtension` 集成测试：验证收到 `StateFrame`/`Event`/`Stream`/`GlyphDelta` tap、处理 `ClientMsg::Ext` 回复 `ExtResp`、推送 `ExtEvent`、发起 `LocalQuery`/`LocalCall` 经 `client_id=0` 收到结果、客户端强杀断连时触发 `ClientLifecycleEvent::Disconnected`。
  - `pytest`（在 `e:\Code\wow\wow-bridge\sdk\python`）全部通过，含同步与异步 `ext_request` / `on_ext_event` / `on_reconnect` 测试。
  - `cargo build --release --bin wow-bridge-daemon` 编译通过。

---

### WP-2：`wow-bridge-domains/daemon` Rust 核心引擎与单文件守护进程
- **依赖前置**：WP-1 完成（`wd-types` 与 `decoder` 模块可提前并行启动）
- **负责仓库**：仅 `e:\Code\wow\wow-bridge-domains\daemon\`
- **允许修改/新建的文件**：
  - `e:\Code\wow\wow-bridge-domains\daemon\Cargo.toml`
  - `e:\Code\wow\wow-bridge-domains\daemon\crates\wd-types\**`
  - `e:\Code\wow\wow-bridge-domains\daemon\crates\wd-core\**`
  - `e:\Code\wow\wow-bridge-domains\daemon\crates\wd-daemon\**`
- **禁止触碰**：`wow-bridge` 仓库、`addon/`、`sdk/python/`。
- **核心交付**：
  1. `wd-types`：完整 4+1 域状态结构体、Ext 协议 DTO、错误码枚举（MessagePack 字段名与本规范第 5/6 节严格一致）。
  2. `wd-core`：
     - `decoder/*`：100% 覆盖第 6 节全部 Lua Plan A+B 与旧 Map 兼容解码 + Glyph 解析 + `parse_duration_text` + 空表 `{}` 容错。
     - `DomainStore`：线程安全单一真源、全局单调 `rev`、按域/能力粒度 Diff 计算、`/reload` epoch 重置。
     - `SharedQueryCache`：TTL + Singleflight 请求合并 + 事件驱动精准失效 + 统计指标（hits/misses）。
     - `WriteArbiter`：全局 FIFO 写锁、`lock_timeout_ms`、`Interactive` 引用计数与自动恢复 `ReadOnly`、Kill Switch 联动中止、`TIMEOUT_UNCERTAIN` 不重试。
     - `SubscriptionManager` & `ClientTracker`：按 `client_id` 增量分发、限流合并、断连全资源清理、可选 `auto_stop_on_disconnect`。
     - `WowDomainsExtension`：实现 `wb_daemon::DaemonExtension`。
  3. `wd-daemon`：编译产出单一可执行文件 `wow-domains-daemon.exe`（含原生托盘 + `--no-tray` + `--synthetic` 模式，复用 `SingleInstanceLock` 与 `daemon.json`）。
- **客观验收标准**：
  - `cargo test --workspace`（在 `e:\Code\wow\wow-bridge-domains\daemon`）全部通过，且必须包含以下测试套件：
    1. **全域解码回归单测**：覆盖全部 4+1 域的 Plan A 数组、旧 Map、空表 `{}`、`dom_v`/`dom_pb`/`dom_pd`/`dom_tb`/`dom_td`/`dom_cd`、完整/不完整三态、时长解析边界。
    2. **多客户端共享状态 & 增量 Diff 集成测试**：2 个客户端分别订阅 `["combat"]` 与 `["*"]`，验证只收到各自订阅的 `domain.snapshot` / `domain.delta`。
    3. **SharedQueryCache + Singleflight + 事件失效测试**：2 客户端并发请求 `bags.snapshot` 仅产生 1 次 `LocalQuery`；命中缓存 0ms 返回；注入 `inventory.changed` 事件后缓存立即失效。
    4. **WriteArbiter + Kill Switch + 断连清理测试**：2 客户端并发 `domain.action` 严格串行；`Interactive` 引用计数归零自动切回 `ReadOnly`；客户端持锁/持租约期间断连自动释放并切回 `ReadOnly`；Kill Switch 触发立即中止。
    5. **端到端进程内集成测试**：使用 `wb-daemon` synthetic 模式拉起 `run_daemon_with_extension`，通过真实 TCP 连接验证同一连接上 Low-Level 与 High-Level 同时工作。
  - `cargo build --release --bin wow-domains-daemon` 成功产出单一 `target/release/wow-domains-daemon.exe`。

---

### WP-3：Python SDK 瘦身迁移与 Domain Inspector Overlay 升级
- **依赖前置**：WP-1、WP-2 完成
- **负责仓库**：仅 `e:\Code\wow\wow-bridge-domains\sdk\python\` 与 `scripts/`
- **允许修改的文件**：
  - `sdk/python/src/wow_domains/**`
  - `sdk/python/tests/**`
  - `scripts/verify_live.py`、`scripts/run_overlay.py`
- **禁止触碰**：`wow-bridge` 仓库、`addon/`、`daemon/`。
- **核心交付**：
  1. `WowDomainsClient`（单连接双层封装，支持 `low_level=False` 零冗余流量模式与 `dom.bridge` 低层直通，支持断线重连自动重订阅）。
  2. 所有域/能力类（`Core`/`Combat`/`World`/`Inventory`/`Auction`）瘦身为薄客户端，保持现有对外类/属性/异常签名 100% 兼容。
  3. 移除 Python 侧本地位掩码/数组/Glyph 解码与本地 `Stream("registry")` 监听缓存。
  4. 升级 `overlay.py`：默认纯 High-Level 连接，在 `Core` Tab 新增“已连接外部客户端”与“全局写锁/Interactive 状态”实时视图。
  5. 更新 `scripts/verify_live.py`：新增多进程共享缓存校验与同连接双层能力校验。
- **客观验收标准**：
  - `pytest e:\Code\wow\wow-bridge-domains\sdk\python\tests -v` 全部通过（迁移并保留原有全部语义断言 + 新增多客户端共享状态、缓存命中、错误码映射、断线重连重订阅测试）。
  - 针对真实 `wow-domains-daemon.exe --no-tray --synthetic` 跑通 Python 端到端集成测试。
  - Overlay 在 `QT_QPA_PLATFORM=offscreen` 下 5 个 Tab + 3 种点击模式烟雾测试通过。

---

### WP-4：实机 WoW `_forever_` 替换验收与文档同步
- **依赖前置**：WP-1、WP-2、WP-3 全部完成
- **负责范围**：实机验证 + 文档更新（`docs/DESIGN.md`、`docs/MODULE_DEV_GUIDE.md`、`README.md`）
- **实机验收清单（必须逐项勾选）**：
  1. 停止旧 `wow-bridge-daemon.exe`，启动新 `wow-domains-daemon.exe`，确认 `SingleInstanceLock` 生效（再启动第二个实例会被拒绝），`daemon.json` 正常写入。
  2. 运行现有未修改的 `wow-bridge` CLI（`wow-bridge status`），确认 100% Low-Level 向后兼容，`lock=locked`、`crc>=99%`、`glyph=True`。
  3. 同时启动 **Overlay**（进程 1）+ **`verify_live.py`**（进程 2）：
     - 验证两个进程看到的 `HubState` / `Vitals` / `Auras` / `Casting` / `Cooldowns` / `Zone` / `Nav` / `InventorySummary` 完全一致；
     - 验证 Overlay 的 Core Tab 实时列出 2 个外部客户端，`verify_live.py` 退出后 1 秒内从列表消失；
     - 验证进程 2 连续两次 `bags_snapshot()`（或两进程交替查询）第二次 `from_cache == True` 且延迟 `< 5ms`，游戏内移动物品触发 `inventory.changed` 后自动失效；
     - 验证进程 2 执行 `app.stop` / `app.start` 经由 `WriteArbiter` 自动切 `Interactive` 并在结束后自动回落 `ReadOnly`；
     - 验证单连接内同时调用 High-Level `dom.combat.vitals.state` 与 Low-Level `dom.bridge.status()` 正常。
  4. 将重构后的单进程双层架构与实施过程中踩到的所有新坑同步更新至 `docs/DESIGN.md`、`docs/MODULE_DEV_GUIDE.md`（第 5 节）与 `README.md`。

---

## 9. 关键工程细节与防坑提示（给实施者必读）

1. **避免在 `wb-ipc` 持锁期间发送 channel 或回调**：`HubInner.clients` 使用 `std::sync::RwLock`，发送 `ClientLifecycleEvent` 前务必先释放 `RwLock` 守卫，防止死锁。
2. **`rmp_serde` 与 Python `msgpack` 互操作**：
   - Rust 序列化给 Python 的所有结构体必须使用 `rmp_serde::to_vec_named`（带字段名 Map），禁止用 `to_vec`（位置数组），确保字段增删向前兼容。
   - 二进制字段必须标注 `#[serde(with = "serde_bytes")]`，防止被序列化为整数数组。
   - 空 Lua 表 `{}` 经 MiniPack 解码后可能是 `MpValue::Map(vec![])` 也可能是 `MpValue::Array(vec![])`，Rust 解码器对两者都必须按“空集合”处理。
3. **`GlyphSnapshot` vs `GlyphDelta`**：
   - `wb-daemon` 在 `runtime.rs` 中发送的是 `GlyphDelta`（通过 `hub.publish_glyph`）以及在首次/全量时更新 `hub.set_glyph_snapshot`。`wd-core` 的 `DomainStore` 必须内部维护一份完整的 `BTreeMap<String, GlyphModuleState>`，同时响应 `GlyphSnapshot`（全量替换）与 `GlyphDelta`（增量更新 `updated` + 删除 `removed`，更新 `available`），不要只依赖某一种消息。
4. **Manifest 到达晚于首批 `StateFrame`**：
   - `wb-daemon` 已在 `runtime.rs:299-320` 实现了 Manifest 更新后自动重解析并重发 `StateFrame`。`wd-core` 收到 `slot.ns` 为空或数字占位时应安全忽略，待 Manifest 解析后重发的命名 `StateFrame` 到达即自动补齐。
5. **时间精度与时钟**：
   - 缓存过期（TTL）、锁超时、限流间隔一律使用 `std::time::Instant`（单调时钟），对外 DTO 的时间戳使用 `u64` 纳秒（`now_unix_ns()`）。
6. **`Interactive` 恢复安全网**：
   - 若启动写操作前用户已手动在托盘将模式设为 `Interactive`（即 `base_uplink_mode == Interactive`），写操作结束后 **不得** 擅自把用户手动开启的 `Interactive` 切回 `ReadOnly`；仅当本次写操作自己触发了 `ReadOnly -> Interactive` 提权时，才在 `interactive_refs` 归零时切回 `ReadOnly`。

# `wow-bridge-domains` Rust 单例守护进程重构进度与 WP-3 交接文档

> **关联规范**：[RUST_DAEMON_REFACTOR_SPEC.md](./RUST_DAEMON_REFACTOR_SPEC.md)
> **最后更新** 2026-12-03
> **当前总进度** WP-1 ✅ 完成并验收 | WP-2 ✅ 完成并验收 | WP-3 ✅ 完成并验收 | WP-4 ✅ 完成并实机验收通过

---

## 1. 阶段进度总览

| Work Package | 负责范围 | 状态 | 验证结果 |
|---|---|---|---|
| **WP-1** | `wow-bridge` 通用扩展插槽 + Python `ext_*` 原语 | ✅ **已完成** | Rust `51 passed` (`cargo test --workspace`) + Python `8 passed` (`pytest`) + `cargo build --release --bin wow-bridge-daemon` 编译通过 + 0% 游戏语义红线扫描通过 |
| **WP-2** | `wow-bridge-domains/daemon` Rust 引擎 + `wow-domains-daemon.exe` | ✅ **已完成** | Rust `19 passed` (`cargo test --workspace`, 0 warnings) + `cargo build --release --bin wow-domains-daemon` 产出 `4.24 MB` 单一可执行文件 |
| **WP-3** | `wow-bridge-domains/sdk/python` 瘦身改造 + Overlay 升级 | ✅ **已完成** | Python `84 passed`，包括真实 synthetic daemon 双层 IPC，另完成重启恢复和 Overlay offscreen 验证；已在 `py313` 中 editable 安装 |
| **WP-4** | 实机 `_forever_` 替换验收 + 文档同步 | ✅ **已完成** | 默认单例已切换，光学锁、跨进程状态、Overlay 上下线、背包缓存及 `app.stop` / `app.stop_all` / `app.start` 全量实机验收通过（含全缩容至 `apps=1` `S` 档），文档已全部同步 |

> **环境备注**：已切换至 `wow-domains-daemon.exe` 并解除旧版 EXE 文件锁，已补编 `wow-bridge-daemon.exe` Release 二进制。

---

## 2. WP-1 完成详情与核查结论（`e:\Code\wow\wow-bridge`）

### 2.1 已交付文件与能力
- **`daemon/crates/wb-types/src/ipc.rs`**：
  - `LOCAL_EXTENSION_CLIENT_ID = 0`
  - `ClientMsg::Hello` 新增向后兼容字段 `#[serde(default)] defer_initial_replay: bool`
  - `ClientMsg::Ext { client_req_id, channel, payload }`
  - `ServerMsg::ExtResp { client_req_id, ok, error_code, error, payload }`
  - `ServerMsg::ExtEvent { channel, rev, payload }`
  - `ClientLifecycleEvent::{Connected { client_id, client_name, sdk_version }, Disconnected { client_id }}`
- **`daemon/crates/wb-ipc/src/hub.rs`**：
  - `IpcHub::register_local_sink()` & `IpcHub::register_lifecycle_sink()`
  - `IpcHub::send_to_client(0, msg)` 直接回流至 `local_sink`（零 TCP、`UplinkArbiter` 零改动）
  - `DisconnectGuard`（Drop 守卫）保证正常断连、TCP reset、慢客户端驱逐、关闭时均在释放 `clients` 锁后发送 `ClientLifecycleEvent::Disconnected`
  - `defer_initial_replay=true` 时初始订阅设为全 `false` 且跳过首帧快照重放；后续收到 `Subscribe` 时仅在 `include_state/events/streams/glyph` 有任一为 `true` 时补发 `Manifest` / 对应快照，纯 High-Level 客户端设 `include_status=True` 时 **0 冗余 Low-Level 流量**
- **`daemon/crates/wb-daemon/src/{extension.rs, runtime.rs, lib.rs}`**：
  - `DaemonExtension` trait、`ExtensionContext`、`ExtensionAction`（含 `SendExtResp` / `SendExtEvent` / `LocalQuery` / `LocalCall` / `LocalPressKey` / `LocalControl`）
  - `run_daemon_with_extension(...)`（原 `run_daemon(...)` 签名 100% 保留）
  - 主循环已接入 `StateFrame`、`GlyphDelta`、`Manifest`（含 Manifest 补解析后的 `StateFrame`）、`Event`、`Stream`、`Status` 零序列化 tap，以及 `epoch_changed`、`uplink_mode_changed`（含 Kill Switch、托盘、外部 `Control`）、`on_tick`
- **`sdk/python/src/wow_bridge/{types.py, client.py, async_client.py, __init__.py}`**：
  - 导出 `ExtResponse(ok, error_code, error, raw, data)` 与 `ExtEvent(channel, rev, raw, data)`
  - `WowBridgeClient` 与 `AsyncWowBridgeClient` 均已提供：
    - `ext_request(channel, payload=None, *, timeout=10.0) -> ExtResponse`（自动 `msgpack.packb(..., use_bin_type=True)` 与 `msgpack.unpackb(..., raw=False)`）
    - `on_ext_event(channel=None)` 回调装饰器 & `ext_events(channel=None)` 迭代器
    - `on_reconnect(fn)` 钩子（同步版在独立线程异步回调，异步版在 event loop task 中回调，**避免阻塞 reader loop**）
    - `defer_initial_replay: bool | None = None`：当未显式传入且 `include_state/events/streams/aux_roi/glyph` 全为 `False` 时，**自动置 `True`**

### 2.2 遗漏与红线核查
- **红线检查**：对 WP-1 全部改动文件做关键词扫描（`domain.core`/`dom_v`/`vitals`/`auras`/`inventory`/`auction`/`wow_domains`/`wd-core`），**0 命中**，严格满足 0% 游戏语义红线。
- **测试覆盖**：Rust `51/51` 通过（含 `test_ext_forwarding_local_sink_lifecycle_and_deferred_replay`、`daemon_extension_in_process_tap_local_rpc_and_lifecycle_e2e`）；Python `8/8` 通过（含同步与异步 `ext_request` / `on_ext_event` / `on_reconnect` / `defer_initial_replay`）。
- **无遗漏项**。

---

## 3. WP-2 完成详情与核查结论（`e:\Code\wow\wow-bridge-domains\daemon`）

### 3.1 已交付 Crate 与模块
- **`daemon/Cargo.toml`**：Workspace 管理 `wd-types`、`wd-core`、`wd-daemon`，单向依赖 `../../wow-bridge/daemon/crates/wb-*`。
- **`crates/wd-types`**：
  - `error.rs`：`DomainErrorCode`（全部规范错误码 + 底层状态映射码）
  - `protocol.rs`：通道常量与全部请求/响应/推送 DTO（统一 `rmp_serde::to_vec_named`）
  - `core.rs` / `combat.rs` / `world.rs` / `inventory.rs` / `auction.rs`：4+1 域强类型状态与事件结构
- **`crates/wd-core`**：
  - `decoder/*`：全部 4+1 域 Plan A（位置数组+位掩码）+ Plan B（`Stream("registry")`）+ 旧 Map 兼容 + MiniPack 空表 `{}` 容错 + Glyph 表格解析 + `parse_duration_text`（含 `"27 m"`, `"8.5s"`, `"1 h"`, `"<1m"`, `"12"` 等）+ `MpValue <-> serde_json::Value` 双向转换
  - `store.rs`：`DomainStore` 单一真源、单调 `rev`、`CapMask` 位掩码级增量 Diff、`/reload` epoch 重置、Manifest 前未解析 slot 安全忽略、权威依赖前置校验
  - `cache.rs`：`SharedQueryCache`（按 `(domain, method, params)` 规范化键、方法默认 TTL、并发 Singleflight 请求合并、`inventory.changed` / `core.app_changed` / `Stream("registry")` / 写操作成功 / epoch 重置驱动失效）
  - `write_arbiter.rs`：`WriteArbiter`（全局 FIFO 串行队列、`lock_timeout_ms`、`Interactive` 引用计数与 `ReadOnly` 自动恢复、尊重手动 `Interactive` 安全网、Kill Switch 立即中止、`TIMEOUT_UNCERTAIN` 原样透传禁止重试）
  - `subscriptions.rs`：`SubscriptionManager`（按 `client_id` 维护域/能力/通配符订阅、`push_min_interval_ms` 限流合并、epoch 切换广播 `domain.snapshot`、有序 `domain.event` 分发）
  - `clients.rs`：`ClientTracker`（外部客户端存活、角色、App 绑定与最后一位客户端断连触发 `auto_stop_on_disconnect`）
  - `extension.rs`：`WowDomainsExtension`（完整实现 `wb_daemon::DaemonExtension`）
- **`crates/wd-daemon`**：
  - `src/main.rs`：编译产出 `daemon/target/release/wow-domains-daemon.exe`（复用原生托盘、`SingleInstanceLock`、`daemon.json`，同时支持 `--synthetic` 与 `--capture synthetic`、`--no-tray`、`--port`、`--discovery-file`）。

### 3.2 联调核查中发现并已修复的 3 个边界问题
在 WP-1/WP-2 交叉审计中提前发现了 3 个容易在 WP-3/实机暴露的细节并已当场修复补测：
1. **断连同时持有 `Interactive` 租约与 `auto_stop_on_disconnect` 的动作顺序竞态**：
   - 原因：客户端断连时先释放租约发出了 `LocalControl(SetReadonly)`，紧接着排队 `app.stop` 若仍读回调入口快照 `ctx.uplink_mode == Interactive`，会漏发 `SetInteractive`，导致 `drain_ext_actions` 先切 `ReadOnly` 再执行 `app.stop` 触发 `UplinkDisabled`。
   - 修复：`extension.rs` 通过 `effective_uplink_mode(ctx.uplink_mode, ctx.actions)` 计算当前动作队列生效后的模式，保证顺序为 `SetReadonly -> SetInteractive -> LocalCall(app.stop)`，并在 `app.stop` 返回后再次自动回落 `ReadOnly`（已补回归单测）。
2. **`auto_interactive=false` 排队写操作不应“搭便车”进入前一个 `auto_interactive=true` 的提权窗口**：
   - 修复：`WriteArbiter::on_call_result` 仅在下一个队首请求同样要求 `auto_interactive=true` 时无缝保持 `Interactive`；否则先释放引用计数回落 `ReadOnly`，再处理下一个请求（正确返回 `READONLY_MODE`，已补回归单测）。
3. **慢查询非 OK 错误响应保留原始结构化 `data`**：
   - 修复：`domain.get` 底层 `QueryResult` 返回 `UNREADABLE` / `BAD_PARAMS` 等非 OK 状态时，除设置 `ExtResp.error_code` 与 `ExtResp.error` 外，若 WoW 返回了结构化表（如 `{"error": "bank closed"}`），一并写入 `ExtResp.payload`，使 Python 侧 `ExtResponse.data` 可完整还原 `DomainCallError.data`。

### 3.3 测试与产物验证
- `cargo test --manifest-path e:\Code\wow\wow-bridge-domains\daemon\Cargo.toml --workspace`：**19/19 通过，0 warnings**（覆盖 `wd-types` 往返、全域解码回归、多客户端作用域快照与 Diff、限流合并、Singleflight 与事件失效、WriteArbiter/Kill Switch/断连清理、`run_daemon_with_extension` synthetic 真实 TCP 双层端到端）。
- `cargo build --manifest-path e:\Code\wow\wow-bridge-domains\daemon\Cargo.toml --release --bin wow-domains-daemon`：编译通过，产物路径 `e:\Code\wow\wow-bridge-domains\daemon\target\release\wow-domains-daemon.exe`。

---

## 4. 给 WP-3 接手者的完整上下文与接口契约（必读）

WP-3 的范围严格限定在 `e:\Code\wow\wow-bridge-domains\sdk\python\` 与 `scripts/`（禁止触碰 `wow-bridge`、`addon/`、`daemon/`）。

### 4.1 单连接双层客户端建议架构（`WowDomainsClient`）
- 内部持有或复用一条 `WowBridgeClient`：
  - `low_level=False`（默认 / Overlay）：构造 `WowBridgeClient(..., include_state=False, include_events=False, include_streams=False, include_aux_roi=False, include_glyph=False, include_status=True)` -> WP-1 会自动启用 `defer_initial_replay=True`，实现**零 Low-Level 冗余流量**，同时保留 `dom.bridge.status()` 与 `dom.bridge.press_key()` 等低层能力。
  - `low_level=True`：按需开启 Low-Level 通道（例如混合客户端或需要流式 `CallStream` 的 `auction.read` / `auction.trade`）。
- 兼容旧构造方式（`CombatDomain(bridge_client)` 等）：当传入的是裸 `WowBridgeClient` 而非 `WowDomainsClient` 时，在 `bridge_client` 上幂等挂载一个共享的 `_DomainExtAdapter`（类似原有 `ensure_core_registry_listener` 的挂载思路），自动发送 `domain.subscribe` 并维护本地服务端镜像缓存。
- **断线重连自动恢复**：注册 `bridge.on_reconnect(...)`（已在 WP-1 实现，在独立线程调用，可安全调用 `bridge.ext_request(...)`），重连后自动重新发送 `domain.session(register / bind_app)` 与 `domain.subscribe`。

### 4.2 精确线协议速查（已与 `wd-types` 100% 对齐）

所有 `Ext` 请求均通过 `bridge.ext_request(channel, payload_dict, timeout=...)` 发送，返回 `ExtResponse(ok, error_code, error, raw, data)`；所有服务端推送均通过 `@bridge.on_ext_event(channel)` 接收 `ExtEvent(channel, rev, raw, data)`，其中 `data` 已自动 `msgpack.unpackb(..., raw=False)` 为 Python `dict`。

1. **`domain.subscribe`**
   - Request：`{"domains": ["core", "combat", "world", "inventory", "auction"], "include_events": True, "push_min_interval_ms": 0}`（支持 `"*"`、域粒度 `"combat"`、能力粒度 `"combat.vitals"`）。
   - Response `data`：`{"subscribed": [...], "rev": 42}`；紧随其后服务端单播一条 `ExtEvent(channel="domain.snapshot")`。
2. **`domain.unsubscribe`**
   - Request：`{"domains": [...]}`（空列表取消全部）。
   - Response `data`：`{"subscribed": [...]}`。
3. **`domain.snapshot` / `domain.delta`**（`ExtEvent`）
   - `data` 结构：
     ```python
     {
         "epoch_id": int,
         "rev": int,
         "updated_at_ns": int,
         "core": {"hub": dict | None, "external_clients": list[dict], "write_lock": dict},
         "combat": {"vitals": dict, "auras": dict, "casting": dict, "cooldowns": dict},
         "world": {"zone": dict, "nav": dict},
         "inventory": {"summary": dict},
         "auction": {"status": dict},
         "removed": list[str],  # 仅在有能力被清空/卸载时出现，如 ["combat.auras"]
     }
     ```
   - **关键字段名对齐提醒**：
     - `AuraEntry` / `CooldownEntry` 字段为 **`remaining_sec`**（不是 `remaining_s`），`CooldownsState` 为 **`gcd_remaining_sec`**，与现有 Python dataclass 1:1 一致！
     - `AurasState` 同时包含 4 个组（`player_buffs`/`player_debuffs`/`target_buffs`/`target_debuffs`，各含 `entries`/`available`/`complete`）以及顶层 `available`/`complete`。
     - `HubState.apps` 为 `dict[str, {"state": str, "deps_ok": bool}]`。
     - `CoreStateSection.external_clients` 每项为：`client_id`, `client_name`, `sdk_version`, `role`, `bound_apps`, `subscribed_domains`, `interactive_leases`, `connected_at_ns`。
     - `CoreStateSection.write_lock` 为：`holder_client_id`, `holder_name`, `holder_method`, `queue_len`, `interactive_refs`。
     - `domain.snapshot` 到达时（首次订阅或 `/reload` epoch 切换），应**全量替换**订阅范围内的本地镜像状态；`domain.delta` 到达时按出现的键增量覆盖，并对 `removed` 中的 `"domain.cap"` 清空对应项。
4. **`domain.event`**（`ExtEvent`）
   - `data` 结构：`{"event": str, "domain": str, "capability": str, "seq": int, "lost": int, "received_at_ns": int, "data": dict}`。
   - 已支持的 `event` 值：
     - `core.app_changed`
     - `combat.cast`、`combat.state`、`combat.encounter`、`combat.player_dead`
     - `inventory.changed`、`inventory.loot_item`、`inventory.loot_money`
     - `auction.lifecycle`、`auction.sold`、`auction.outbid`、`auction.trade_settled`
5. **`domain.get`**
   - Request：
     ```python
     {
         "domain": "inventory",
         "capability": "items",
         "method": "bags.snapshot",   # 传 "state" 可直接读内存快照（0 上行）
         "params": {},
         "cache_policy": "default",   # "default" | "refresh" | "cache_only"
         "max_age_ms": None,          # None 使用服务端方法默认 TTL
         "timeout_ms": 10000,
         "auto_interactive": False,   # True 时若当前 ReadOnly 可自动借用引用计数提权
         "require_active": True,
     }
     ```
   - Response `data`（`ok=True`）：`{"data": ..., "from_cache": bool, "age_ms": int, "rtt_ms": float}`。
6. **`domain.action`**
   - Request：
     ```python
     {
         "domain": "inventory",
         "capability": "actions",
         "method": "bags.sort",
         "params": {},
         "auto_interactive": True,
         "allow_hardware_click": False,
         "timeout_ms": 8000,
         "lock_timeout_ms": 5000,
     }
     ```
   - Response `data`（无论 `ok=True/False` 均携带结构化响应体）：
     `{"ok": bool, "status": str, "code": str, "data": Any, "error": str | None, "rtt_ms": float}`。
   - **重要提示**：`core.registry` 的 `app.start` / `app.stop` 在 Lua 端参数键为 **`{"app_id": app_id}`**（见 `CoreDomain.lua:148,172`），`wd-core` 已按 `app_id` 处理，WP-3 保持一致即可。
7. **`domain.session`**
   - Request：`{"op": "register" | "bind_app" | "unbind_app" | "acquire_interactive" | "release_interactive", "role": ..., "app_id": ..., "auto_stop_on_disconnect": False}`。
   - Response `data`：`{"ok": True, "client_id": int, "interactive_refs": int, "bound_apps": list[str]}`。
   - WP-3 的 `interactive_session(client)` 上下文管理器应改为调用 `domain.session(acquire_interactive)` / `domain.session(release_interactive)`（若传入的是无扩展的旧 mock client 可保留兜底）。
8. **`domain.info`**
   - Request：`None`（空 payload）。
   - Response `data`：`{"daemon_version", "epoch_id", "rev", "uplink_mode", "loaded_domains", "active_caps", "external_clients", "write_lock", "cache": {"hits", "misses", "coalesced", "invalidations", "entries"}}`。

### 4.3 错误码映射表（Python 异常映射）

| 服务端 `ExtResp.error_code` | 建议映射 Python 异常 |
|---|---|
| `CORE_HUB_UNAVAILABLE` | `CoreHubUnavailableError` |
| `DOMAIN_NOT_LOADED` | `DomainNotLoadedError` |
| `CAPABILITY_NOT_ACTIVE` | `CapabilityNotActiveError` |
| `UNKNOWN_CHANNEL` | `WowDomainsError` |
| `INVALID_PARAMS` | `ValueError` 或 `DomainCallError(..., BAD_PARAMS)` |
| `CACHE_MISS` | `DomainCallError(..., UNREADABLE)` |
| `WRITE_LOCK_TIMEOUT` | `DomainCallError(..., BUSY)` |
| `KILL_SWITCH_TRIGGERED` | `DomainCallError(..., UPLINK_DISABLED)` |
| `READONLY_MODE` | `DomainCallError(..., UPLINK_DISABLED)` |
| `TIMEOUT_UNCERTAIN` | `DomainCallError(..., TIMEOUT_UNCERTAIN)`（严禁自动重试） |
| `NO_HANDLER` / `UNREADABLE` / `BUSY` / `REJECTED` / `EXPIRED` / `ADDON_ERROR` | `DomainCallError`（映射对应 `ResponseStatus`） |
| `TIMEOUT` / `CONNECTION_CLOSED`（WP-1 客户端本地生成） | `DomainCallError(..., TIMEOUT_UNCERTAIN)` / `ConnectionClosedError` |

### 4.4 `auction` 域在 WP-3 中的处理建议
- `auction.read.status` 已由 `wd-core` 完整解码（同时支持 Phase 1 2 元组壳与完整 10 元组状态），直接读服务端 `auction.status` 镜像。
- `auction.read` 的事件（`ah.lifecycle`/`sold`/`outbid`）与 `auction.trade` 的 `trade.settled` 事件已由 `wd-core` 转发到 `domain.event`（也可继续兼容 Low-Level）。
- **注意**：`auction.read` 中的大批量流式扫盘（`dump.market` / `scan.commodity` / `scan.item` / `scan.browse` / `owned.list` / `bids.list`、`Stream("book.depth")`）和 `auction.trade` 的两阶段报价流（`buy.commodity.quote`）依赖 Layer 1 `CallStream` 与 `Stream("book.depth")`；WP-3 保留其通过同一条连接的 `dom.bridge.app("domain.auction")` Low-Level 通道运行即可，无需重复造流式协议。

### 4.5 WP-3 端到端自测启动命令
已验证以下单二进制命令可直接用于 WP-3 Python 端到端集成测试：
```powershell
e:\Code\wow\wow-bridge-domains\daemon\target\release\wow-domains-daemon.exe --no-tray --synthetic --port 0 --discovery-file <temp_daemon.json>
```
Overlay 烟雾测试命令（需使用 `py313` 环境）：
```powershell
$env:QT_QPA_PLATFORM = "offscreen"
C:\Users\admin\anaconda3\envs\py313\python.exe -m pytest e:\Code\wow\wow-bridge-domains\sdk\python\tests -v
```

## 5. WP-4 `_forever_` 实机验收

- [x] `wow-domains-daemon.exe` 接管 `127.0.0.1:19730`，默认 `daemon.json` 已写入新进程。启动第二个实例被单例锁拒绝，退出码为 `1`。
- [x] 现有 `wow-bridge status` 可连接。实机链路 `locked`，CRC `100%`，Glyph 可用。
- [x] 两个独立 Python 进程在同一 `epoch_id=50`、`rev=318` 读到相同的 Hub、Vitals、Auras、Casting、Cooldowns、Zone、Nav 和 Inventory Summary。两个进程均在各自的单一连接上完成高层 Vitals 读取、底层 Ping 和 Status 读取。
- [x] 连接实机守护进程的离屏 Overlay 探针用实际 Core 页验证上线和下线。`verify_live.py` 启动后约 `329 ms` 出现在列表中，开始关闭连接后约 `100 ms` 从列表移除。
- [x] 一个进程预热背包快照，另一个已连接进程以 `cache_only` 读取同一份数据，实测 `0.608 ms`。手动移动物品后收到 `inventory.changed`，再次仅读缓存返回 `CACHE_MISS`。
- [x] 通过守护进程执行 `app.start`，同时观测到 `core.app.start` 持有写锁与 `Interactive`。收到成功响应，App 恢复 `RUNNING`，守护进程自动回到 `ReadOnly`，租约引用为 `0`。
- [x] `app.stop` / `app.stop_all` / `app.start` 实机全量复核通过（`epoch=57`，WoW `/reload` 加载修复版插件后）：
  - `app.stop("demo.phase1")`：`ok=True`, `rtt_ms=261.2 ms`，`manifest ver=75 apps=2` 同步到达，自动回落 `ReadOnly`（`interactive_refs=0`）；
  - `app.stop_all()`（全量卸载 `demo.phase1` + `demo.auction.trade`，`DATA` 通道完全缩容至仅剩 `domain.core` 的 `S` 档）：`ok=True`, `rtt_ms=264.5 ms`，`manifest ver=107 apps=1` 同步到达，自动回落 `ReadOnly`；
  - `app.start("demo.phase1")` & `app.start("demo.auction.trade")`：`ok=True`, `rtt_ms=322.1 ms` / `273.3 ms`，恢复全部 13 项能力与 `manifest apps=5`，自动回落 `ReadOnly`。
  - **已根治原因**：Layer 1 `addon/WowBridge/Queue.lua`（`repeatKey` 跨块时间分集）、`Core.lua`（单分片 `KIND_RESPONSE` 双发 + 修复 `elapsedManifestKeepalive` 不被周期队尾清零）与 Layer 2 `addon/WowBridgeDomains_Core/{DomainRegistry.lua, AppManager.lua}`（`AcquireCaps`/`ReleaseCaps` 按域批量合并重建）。
- [x] 已同步 [README](../README.md)、[架构设计](DESIGN.md) 和 [模块开发指南](MODULE_DEV_GUIDE.md)。

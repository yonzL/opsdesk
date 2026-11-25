# Aerlyn Wire 命名与迁移

## 1. 名字边界

| 层级 | 名字 | 说明 |
|---|---|---|
| 仓库 / 产品 | **Aerlyn** | 远程运维产品与仓库名；协议库是其中的线协议层 |
| 协议库 | **Aerlyn Wire** | 线协议与 Rust 库名；crate 为 `aerlyn-wire` |
| 应用与支撑 crate | **`opsdesk-*`** | `opsdesk-net`、`opsdesk-service`、`opsdesk-client-core`、`opsdesk-codec`、`opsdesk-lan`、`opsdesk-media`、`opsdesk-ui`；`apps/opsdesk-*` 保持不变 |

命名理由：

- **Aerlyn** = air + line，表达直连、低延迟、轻量；作为产品/仓库名，短且可读。
- **Aerlyn Wire** 明确这是“线协议/协议库”，不是整个应用；Cargo 包名收敛为 `aerlyn-wire`。
- 只有协议库换名。其他 crate/app 保持 `opsdesk-*`，避免把品牌改名扩大成无关的全局重构。

## 2. 代码与路径映射

| 旧 | 新 |
|---|---|
| `opsdesk-proto`（包名） | `aerlyn-wire` |
| `crates/opsdesk-proto` | `crates/aerlyn-wire` |
| Rust import `opsdesk_proto` | `aerlyn_wire` |
| `docs/35-opsdesk-vs-landesk-gap.md` | `docs/35-aerlyn-vs-landesk-gap.md` |
| `docs/51-opsdesk-proto-implementation-status.md` | `docs/51-aerlyn-wire-implementation-status.md` |
| `docs/55-opsdesk-proto-vs-upstream-direct-connect.md` | `docs/55-aerlyn-wire-vs-upstream-direct-connect.md` |
| `docs/58-opsdesk-proto-conformance-and-roadmap.md` | `docs/58-aerlyn-wire-conformance-and-roadmap.md` |

以下**保持不变**：

- `crates/opsdesk-net`、`crates/opsdesk-service`、`crates/opsdesk-client-core`、`crates/opsdesk-codec`、`crates/opsdesk-lan`、`crates/opsdesk-media`、`crates/opsdesk-ui`
- `apps/opsdesk-client`、`apps/opsdesk-realtime`、`apps/opsdesk-bench`

随协议库身份一起替换的标识：

| 旧 | 新 |
|---|---|
| 环境变量 `OPSDESK_*` | `AERLYN_*` |
| ALPN `opsdesk/4` | `aerlyn/4` |
| 测试域名 `opsdesk.test` | `aerlyn.test` |
| 仓库 `github.com/yonzL/opsdesk` | `github.com/yonzL/aerlyn` |

## 3. 版本与兼容

- 协议库版本为 **0.5.0**；wire 仍为 `proto_version=400`，ALPN 为 `aerlyn/4`。
- tag 序列：`0.4.0`（保留、不移动）→ `0.5.0` → `0.6.0` → `0.6.1` → `v1.0.0`（2026-11-21 冻结，用户批准）。
- 旧包名 `opsdesk-proto` 不再作为 crate 别名保留；其他 `opsdesk-*` 包名不变。
- 源码与 Git 物理根仍是 `D:\dev_ai\opsdesk`；`D:\dev_ai\aerlyn` 只是指向它的目录联接（junction），不作为独立副本使用。

## 4. 验证

```bash
cargo metadata --no-deps --format-version 1 --offline
cargo check -p aerlyn-wire -p opsdesk-net -p opsdesk-service -p opsdesk-client-core --offline
cargo test -p aerlyn-wire -p opsdesk-service -p opsdesk-client-core -p opsdesk-codec -p opsdesk-net --offline
```

## 5. 分层契约

命名不是产品拆分，而是分层身份：`aerlyn-wire` = L0/L1 线格式与协议引擎；`opsdesk-net` = L2 传输绑定；`opsdesk-service`/`opsdesk-client-core` = L3 参考宿主/客户端；其余 `opsdesk-*` = L4 产品。

完整规则、依赖方向与 `MessageIo`/`Transport` 分层边界（已迁移）见 [`docs/63-aerlyn-wire-layering.md`](../architecture/protocol-layering.md)。提交前运行：

```bash
bash tools/check_layering.sh
```

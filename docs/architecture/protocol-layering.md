# Aerlyn Wire 分层与命名契约

> 目的：把「协议标准 / 参考实现 / 产品」三件事分开，避免 `aerlyn-wire` 既像协议库、又像产品 crate。
> 本文是架构约束，不新增线格式。

## 1. 四层

| 层 | 职责 | 归属 |
|---|---|---|
| L0 线格式 | 字节布局、消息 schema、媒体头、错误码、版本/ALPN | `aerlyn-wire` |
| L1 协议引擎 | 握手、状态机、分片/重组、ack、预算、时钟、背压策略 | `aerlyn-wire`（纯逻辑，无 socket） |
| L2 传输绑定 | QUIC/TCP、TLS、八平面流、DATAGRAM、异步 writer、flush | `opsdesk-net` |
| L3 参考宿主/客户端 | `HostSession`/`ClientSession`、文件 I/O、编解码器、音频、BroadcastHost | `opsdesk-service` / `opsdesk-client-core` |
| L4 产品 | UI、CLI、实时示例、运维工具 | `opsdesk-ui` / `opsdesk-lan` / `opsdesk-realtime` 等 |

**完整协议 = docs/45 规范 + L0/L1 参考实现 + L2/L3 参考绑定。**
`aerlyn-wire` 一个 crate 不等于完整协议。

## 2. 依赖方向

```text
aerlyn-wire
    ↑
opsdesk-net
    ↑
opsdesk-service   opsdesk-client-core
    ↑
opsdesk-codec / opsdesk-lan / opsdesk-media / opsdesk-ui / apps
```

硬规则：

1. `aerlyn-wire` 不得依赖 `opsdesk-*`、tokio、quinn、rustls。
2. `opsdesk-net` 可以依赖 `aerlyn-wire`；不得被 `aerlyn-wire` 反向依赖。
3. `opsdesk-service`/`opsdesk-client-core` 可以依赖 `aerlyn-wire` 与 `opsdesk-net`。
4. 线格式/错误码/消息表只改 `aerlyn-wire` + docs/45；socket/async/池化只改 `opsdesk-net`。
5. `tools/check_layering.sh` 检查 1–2；CI/提交前运行。

## 3. 规范条款的归属

docs/45 中的条款分两类，必须写清楚：

- **wire 保证**：任何实现 `aerlyn-wire` 的栈都必须满足。例：36 B 媒体头、FrameAck 20 B、错误码、握手转录、SliceNack 编码。
- **reference host 要求**：参考 `opsdesk-service`/`opsdesk-client-core` 必须满足，但不是 wire crate 的 API。例：zstd 压缩率、原子 rename、音频重锚、BroadcastHost 一次编码、文件 BDP 窗口。

写法约定：

- wire 保证：`aerlyn-wire` 必须……
- reference host：参考实现 `opsdesk-service` 必须……；其他实现可替换，但必须满足可观测判据。

## 4. SPI 边界（已迁移）

`aerlyn-wire` 只暴露消息边界 `MessageIo`：`recv`、`recv_timeout`、`send`、`flush`、`close`。传输能力在 `opsdesk-net` 的 `Transport: MessageIo`：`recv_channel`、`last_channel`、`supports_async_video`、`send_video_batch`、`is_tcp`、`set_stream_priorities`、`stream_priorities`、datagram 方法。

迁移已完成：

1. `PlaneIo`、背压队列、异步视频泵已迁到 `opsdesk-net`。
2. `aerlyn-wire` 只保留 `SessionMachine`、消息编解码、分片重组与时序/策略类型。
3. `TCP_MAX_VIDEO_FPS`/`TCP_MAX_VIDEO_KBPS` 已从 `aerlyn-wire` 移到 `opsdesk-net`。
4. `tools/check_layering.sh` 锁定 wire 不依赖产品/传输 crate。

## 4.1 engine 的两种测试底座

`aerlyn-wire` 不依赖 socket，但协议引擎必须能在“分帧语义”下被验证；只测
`MemoryConnection` 会漏掉分帧/合帧类缺陷。

| 底座 | 语义 | 用途 |
|---|---|---|
| `MemoryConnection` | 一次 `send` 恰好一次 `recv` | 快速状态机/消息测试 |
| `ChoppyConnection` | `send` 加 4 B 长度前缀并随机切块；`send_batch` 可把多条消息合进同一底层流；`recv` 按长度重组，半条返回 `UnexpectedEof` | 分帧、合帧、截断、超时、关闭 |

`ChoppyConnection` 是 engine/测试适配器，不是线格式，也不进入 `opsdesk-net`。
它和 `VideoReassembler` 的多帧 property 测试一起覆盖 OP-1 的结构性盲区：

- 200 条随机长度消息在随机切块下保持边界；
- 3 条消息合批后仍逐条还原；
- 截断的半条消息报 `UnexpectedEof`，不静默截断；
- 8 帧、跨帧乱序、每帧多片的重组全部还原。

测试计数：`aerlyn-wire --lib` = 174 passed；六包合计（wire/net/service/client-core/codec/lan）= **316 passed / 4 ignored**。

## 5. 命名

- 仓库/产品：`Aerlyn` / `aerlyn`。
- 协议标准与参考引擎：`Aerlyn Wire` / crate `aerlyn-wire`。
- 其他 crate：`opsdesk-*`，表示参考实现与产品层。
- ALPN、wire version、错误码属于协议身份；产品版本独立。

这不是“两套产品”，而是“一个协议 + 一个参考栈”。如果未来没有第二个实现，拆分仍可作为边界约束保留；如果决定只做产品，则应把 `aerlyn-wire` 并入 `opsdesk-*` 并删除协议身份，而不是保留半套命名。

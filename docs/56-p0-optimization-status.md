---
type: optimization-status
status: active
date: 2026-11-18
version: 0.5.0
related:
  - docs/45-protocol-spec-v4.md
  - docs/51-aerlyn-wire-implementation-status.md
  - docs/52-protocol-drift-audit.md
  - docs/55-odp4-vs-upstream-direct-connect.md
  - crates/opsdesk-net/src/transport.rs
---

# P0 优化状态（0.5.0 → 1.0.0）

## 1. 版本与冻结

版本号是 **接口字段版本 . 功能实现版本 . 修补版本**（`I.F.P`），不是普通 SemVer 的“主.次.补”。

| 版本 | I | F | P | wire | 说明 |
|---|---:|---:|---:|---|---|
| 0.5.0 | 0 | 4 | 0 | 400 | 当前开发线；已提交并打 tag |
| 0.4.x | 0 | 4 | x | 400 | R1/R3 等兼容补丁 |
| 0.5.0 | 0 | 5 | 0 | 500 | R4/R2 等冻结前不兼容改动 |
| 1.0.0 | 1 | 0 | 0 | 固定 | 首次冻结；不协商 |
| 2.0.0 | 2 | 0 | 0 | 2000 | 只与 1.0.0 协商 |

- 冻结前不做版本协商；0.5.0 的 `version_range` 是遗留字段，R4/0.5.0 已删除（工作树）；`ClientConfig`/`ServerConfig` 只保留单一 `version`。
- 1.0.0 不协商；只有 2.0.0 与 1.0.0 协商，不回溯 0.x。
- `proto_version` 跟线格式变化走，不强行与 package tag 对齐。
- 0.5.0 tag 不移动。

## 2. P0 顺序

| 阶段 | 内容 | 版本 | 状态 |
|---|---|---|---|
| P0-0 | 基准/回归工具：90s 空闲、首帧、文件+视频并发、输入 p95、4 viewer | 0.5.0 | **完成 v1**：`tools/p0.sh` 输出 QUIC loopback JSON 并串行跑 95s 空闲；`p0_baseline` 内存对照。边界：交错单流、调度器、真实编码器未接 |
| P0-1 | R1 定制 QUIC TransportConfig | 0.4.1 | **完成（LAN 主场景）**：配置/窗口注入、95 s 空闲、本地 500 MB、T4 2 s 黑洞通过；WAN 16 MiB 3.30 Mbps 为参考数据，不作门槛 |
| P0-2 | R3 应用层心跳 | 0.4.2 | 完成：`Heartbeat` 5s/3 misses、15s 检出单测；`heartbeat_detects_15s_udp_blackhole` 真实 QUIC/UDP 代理全丢包 15.05s 检出；常驻 loop 由调用方按 250ms 轮询驱动 |
| P0-3 | R4 2 RTT 握手 + 删除 version_range | 0.5.0-rc | **结构完成**：`Hello.version` 与 `ClientConfig.version`/`ServerConfig.version` 均为单值；`Challenge`+`Welcome` 同航班，客户端乐观拿到 Welcome 后发 Auth，服务端验 Auth 后才处理业务；失败补 `Bye{12}`；`negotiate_version` 删除。WAN ready 738/1891 ms 仅参考，不作门槛 |
| P0-4 | R2 默认 8 平面多流 | 0.5.0 | **完成本地出口**：`PlaneConnection` 为默认（`DEFAULT_MULTISTREAM=true`），`lan_probe` 默认 8 流、`--single-stream` 回退；`concurrent_file_does_not_block_video_or_input` 100 轮 64 KiB file + input + video，video p95 168.4→450.4 µs（增量 282 µs）、input p95 506.4 µs；默认多流握手/Ping smoke 通过 |
| P0-5 | 审计 + 全量回归 + 用户批准 | 1.0.0 | 审计完成；LAN 主场景判据闭环，WAN 仅参考；冻结待用户明确批准 |

T1–T22 全绿只证明验收闭环，不等于可以冻结。

## 3. R1 TransportConfig

已实现：

- `crates/opsdesk-net/src/transport.rs`
- `TransportProfile`：`keep_alive=15s`、`idle_timeout=90s`、`stream_receive_window=8 MiB`、`receive_window=32 MiB`、`send_window=16 MiB`。
- `optimized_transport()` 注入 `server_endpoint*` / `client_endpoint*` 创建的 QUIC `ServerConfig`/`ClientConfig`。
- 拥塞控制默认 Cubic；`AERLYN_CONGESTION=bbr` 可切 BBR 做 A/B，不默认启用。本地 `m2_transport_t1_t5` 对照：Cubic T1 2857.1 fps / 500 MB 339.6 MB/s / 输入 p95 0.198 ms；BBR T1 967.7 fps / 500 MB 315.6 MB/s / 输入 p95 0.185 ms。BBR 在本机吞吐明显更低，默认保留 Cubic。

证据：

```text
cargo test -p opsdesk-net --lib --offline --quiet
8 passed

cargo test -p opsdesk-net --test idle --offline -- --ignored --nocapture
idle_90s_keeps_connection_alive ... 1 passed in 95.01s
```

全量协议/服务/客户端/codec/net：

```text
cargo test -p aerlyn-wire -p opsdesk-service -p opsdesk-client-core -p opsdesk-codec -p opsdesk-net --offline --quiet
256 passed, 0 failed
4 ignored：idle_90s、P0 内存、P0 QUIC、15s 心跳黑洞
```

## 4. R1 完成证据（WAN 参考）

- 本地 R1 传输复跑：`m2_transport_t1_t5` 在 R1 配置下通过，T1 2857 fps、输入 p95 0.198 ms、500 MB 文件 1544 ms / 339.6 MB/s、错误证书拒绝。
- T4 在 R1 配置下复跑通过：`quic_survives_two_second_udp_blackout`，2.52 s，Ping1/Pong1→Ping2/Pong2。
- WAN 16 MiB 原始文件上传：40.664 s，约 3.30 Mbps；500 MB 未跑，跨 NAT 90 s 未验。该数据仅用于证明协议可在 WAN 直连运行，**不是冻结门槛**；吞吐受 64 KiB 块 + credit=8 + 215 ms RTT 限制，属文件窗口问题
- Cubic/BBR 已完成本地 A/B，默认 Cubic；BBR 在本地 T1/500 MB 上更差，不设为默认。90s 空闲已在真实 QUIC 连接验证；跨 NAT 行为仅作参考。
- 0.4.1 未单独发布；R1 归入 1.0.0 审计，不另打 tag。

## 5. R4 2 RTT 握手（结构完成，WAN 仅参考）

- `Hello.version_range{min,max}` 已删除，改为单一 `Hello.version`；`ClientConfig`/`ServerConfig` 也改为单一 `version`，服务端只接受等于自身 `version` 的版本，不做协商。
- 成功路径：C `Hello` → S `Challenge`+`Welcome`（同一航班）→ C `Auth`（可带首条业务消息）；客户端读到 Welcome 即返回会话，服务端先验 Auth 再处理业务消息。
- Auth 失败：服务端在 Welcome 之后补 `Bye{SignatureInvalid=12}`；客户端可能已乐观拿到 Session，必须把后续 `Bye` 当作会话终止。`bad_signature_rejected` 已改为覆盖该顺序。
- Wire 仍为 400；0.5.0 为库版本发布，不改 wire；未来线格式变化再升 500；1.0.0 沿用最终冻结值。WAN ready 实测 738/1891 ms（RTT 177–263 ms）仅作参考，**不是冻结门槛**。
- 结论：R4 结构（2 RTT 航班、单版本、删 `version_range`）完成；LAN 主场景与 WAN 可适用性均有证据，不以 WAN 绝对首帧判据阻塞 1.0.0。

## 6. R2 默认 8 平面多流

- `crates/opsdesk-net/src/plane_conn.rs` 导出 `DEFAULT_MULTISTREAM=true`；`lan_probe` 默认 `PlaneConnection`，`--single-stream` 回退 `QuicConnection`。
- `crates/opsdesk-net/tests/plane_conn.rs` 的 `concurrent_file_does_not_block_video_or_input`：
  - 100 个 video RTT 基线后，做 100 轮 64 KiB file + input + 1 KiB video。
  - `video_base_p95=168.4µs`、`video_loaded_p95=450.4µs`、增量 `282µs`；`input_p95=506.4µs`；文件字节数精确。
  - 默认多流握手/Ping 本地 smoke：`mode=multi`；`--single-stream` smoke：`mode=single`。
- 边界：单连接 8 流、loopback；真实编码器负载未接；WAN 数据仅参考，不作复跑要求。

## 7. 下一步

1. P0-0 v1 已闭环（`tools/p0.sh`）；P0-5 复核见 `docs/57-p0-freeze-audit.md`，结论为“1.0.0 已冻结（2026-11-21 用户批准，tag v1.0.0）”：P0/P1 已按协议库层面关闭（D1–D23 全部关闭；D21 为异步泵默认路径），P2 按 OP-6 降级关闭。
2. 主场景 LAN-only 判据已闭环；WAN 16 MiB 3.30 Mbps、R4 ready 738/1891 ms 作为“协议可在 WAN 直连运行”的参考数据，不参与冻结判定。
3. 剩余：`docs/59` 的 P0/P1 已关闭；保持全量回归与 `bash tools/p0_audit.sh` 绿，等待用户明确批准 1.0.0；0.5.0 tag 不动。

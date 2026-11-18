---
type: verification-record
status: draft
date: 2026-11-16
scope: M2 transport skeleton
related:
  - docs/41-protocol-spec-v3.md
  - docs/46-v4-implementation-plan.md
  - crates/opsdesk-net/
---

# M2 传输骨架验证（quinn + TLS1.3 + 四平面）

> 结论：**传输骨架通过**（control/input/video/feedback 四平面 + T3 file 流）。
> 这是 **transport-level** 结果：没有 H.264/AV1 编解码，没有 2% 丢包/40ms RTT 注入，T4 是重连不是 resume，T5 只验证书拒绝。

## 1. 环境与实现

| 项 | 值 |
|---|---|
| 传输 | quinn 0.11.12 |
| TLS | rustls 0.23.46，TLS 1.3 |
| ALPN | `opsdesk/4` |
| 地址 | `127.0.0.1` 回环 |
| 证书 | rcgen 0.13.2 自签；测试用 `TestVerifier` 控制接受/拒绝 |
| 消息 | `opsdesk-proto::ControlMessage` JSON + `InputBatch`/`MediaHeader`/`FrameAck` 二进制 |
| crate | `crates/opsdesk-net` |
| 测试 | `crates/opsdesk-net/tests/m2_transport.rs` |

平面映射：

| 平面 | QUIC 流 | 方向 | 负载 |
|---|---|---|---|
| control | bidi | client → server | Hello → Welcome |
| input | uni | client → server | 1000 × InputBatch（1ms 间隔） |
| feedback | uni | client → server | FrameAck |
| video | uni | server → client | 120 × MediaHeader + 100 KiB 合成负载 |
| file | uni | client → server | 500 MiB，1 MiB 块（T3） |

## 2. 指标（一次运行，回环）

```text
M2_METRICS {
  "t1_fps": 2666.7,
  "t1_frames": 120,
  "t1_payload_bytes": 102400,
  "t2_input_p95_ms": 0.157,
  "t2_batches": 1000,
  "t3_file_mb": 524.288,
  "t3_file_ms": 3006,
  "t3_file_mbps": 174.4,
  "t4_reconnect_ms": 1,
  "t5_cert_rejected": true,
  "transport": "quinn 0.11 + TLS1.3 + ALPN opsdesk/4"
}
```

复现：

```powershell
cd D:\dev_ai\opsdesk
cargo test -p opsdesk-net -- --nocapture
```

## 3. VPS 真机结果

环境：Ubuntu 22.04 / kernel 5.15，VPS `192.129.220.76`，UDP 4433；Windows 客户端。
证书：测试 CA 签发，SAN `opsdesk.test` / `localhost` / `127.0.0.1`；客户端连 IP、SNI 用 `opsdesk.test`。

```text
M2_CLIENT connect_ms=162 handshake_ms=151 welcome=Welcome
client: {"video_frames":120,"video_ms":5224,"file_mb":16,"file_ms":75069,"file_mbps":1.705}
server: {"video_frames":120,"video_ms":4175,"video_mbps":23.554,"file_bytes":16777216,"file_ms":74914,"file_mbps":1.792}
```

| 项 | 结果 | 说明 |
|---|---|---|
| QUIC/TLS 握手 | connect 162 ms / handshake 151 ms | 含一次 RTT + 应用层 Hello/Welcome |
| control | Welcome | ALPN `opsdesk/4`、证书校验通过 |
| input | 1000 batch 全部到达 | 两机时钟未同步，**不报 p95** |
| video | 120 帧，下行 **23.55 Mbps** | 100 KiB 合成帧，仍不是 H.264 码流 |
| file | 16 MiB，上行 **1.7 Mbps** | 受客户端上行带宽限制；loopback 500 MiB 为 174 MB/s |

命令：

```powershell
# VPS
/opt/opsdesk/src/target/release/m2_server --full --listen 0.0.0.0:4433 \
  --cert /opt/opsdesk/certs/server.crt --key /opt/opsdesk/certs/server.key

# Windows
target\debug\m2_client.exe --full --server 192.129.220.76:4433 \
  --name opsdesk.test --ca certs\ca.crt --file-mb 16
```

结论：**真实公网 QUIC + TLS1.3 + 四平面已打通**；但仍是传输级测试，没有编码/解码、丢包注入、resume 或应用层签名。

## 5. 对应 V3 T1–T5 的覆盖度

| V3 | 本次做了什么 | 明确未覆盖 |
|---|---|---|
| T1 1080p60 | 120 帧 × 100 KiB 合成负载走 video 平面；测的是传输吞吐/分帧 | **没有 H.264 编码、没有 1080p 像素、没有 8 Mbps 码率、没有 2% 丢包** |
| T2 丢包+输入延迟 | 1000 个输入 batch 回环，p95 0.157 ms | **没有 2% 随机丢包、没有 40 ms RTT、没有真实 SendInput** |
| T3 500 MB 文件 | 500 MiB 走 file 单向流，174 MB/s | **没有块级 digest/credit、没有 92% 线效率判据、没有断点续传** |
| T4 拔网线恢复 | 关闭后重新 QUIC/TLS 握手，1 ms | **不是 resume ticket；没有 2 s 断网、没有首帧 IDR** |
| T5 错误信任 | 错误证书被 `TestVerifier` 拒绝 | **没有错误指纹/错误签名/无 token 的应用层鉴权** |

## 6. 已验证的骨架行为

- QUIC + TLS1.3 握手成功，ALPN `opsdesk/4` 两端一致。
- 四平面独立流：control bidi、input uni、feedback uni、video uni 同时工作。
- 文件流可作为第五条单向流复用同一连接。
- 500 MiB 流式传输不 OOM（1 MiB 块）。
- 显式 done/ack 握手后关闭；重连可再次握手。
- 错误证书在 TLS 层被拒绝。

## 7. 下一步

1. **M2.1**：把 `opsdesk-proto::Connection` 的同步语义适配到 QUIC 流（或给 service/client 提供 async 版本），让现有 `opsdesk-service`/`opsdesk-client-core` 直接跑在 quinn 上。
2. **M2.2**：加 2% 丢包/40ms RTT 注入（netem 或 quinn 测试钩子），补 T2/T4。
3. **M2.3**：补应用层指纹/签名/token 拒绝（T5 完整版）。
4. **M3**：见 [`docs/49-m3-codec-baseline.md`](49-m3-codec-baseline.md)——当前缺编码器依赖，1080p60 H.264/AV1 **未验证**。

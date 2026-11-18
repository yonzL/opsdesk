---
type: implementation-plan
status: 0.4-dev
date: 2026-11-16
target: docs/45-protocol-spec-v4.md
related:
  - docs/41-protocol-spec-v3.md
  - docs/44-v3-vs-rustdesk-vnc-rdp.md
  - crates/opsdesk-proto/
---

# V4 实施计划（直连场景胜出或持平 Airhand）

> 目标：直连场景 **0 负，胜或平即达标**；验收为 T18–T22 全绿 + V3 的 T1–T15 全绿（不要求每个维度都胜）；直连、原生、五编码、RAW 兜底、音频同步、每 viewer 公平。
> 当前进度：**M2 通过 loopback + VPS 真机**；**M3 编码基线通过**（H.264 338 fps、AV1 206.5 fps）；**H.264 10 s 边抓边传 full-wall 69.1 fps**（1 MiB 块，docs/50）；per-sample 传输+解码 63.3/65.1 fps；逐 sample 并发解码/直连 decoder 仍待接。详见 `docs/48`、`docs/49`、`docs/50`。

## 0. 已完成

| 项 | 状态 |
|---|---|
| V4 五编码矩阵、协商/回落、CodecConfig、质量档、注册表 | draft（`docs/45`） |
| V3 直连 QUIC/通道/会话/文件/剪贴板/输入/光标/音频 继承 | draft（`docs/41`） |
| `opsdesk-proto`：Codec 枚举、CodecCap、`select_codec`、36B 帧头、质量档 | **完成** |
| `opsdesk-proto` 参考重写：`SupportedEncoding/Decoding`（RustDesk 形状）、`QualitySettings`（Airhand 形状）、`MediaHeader::decode_any`、extradata 校验 | **完成，33 tests** |
| **M1.5 控制面闭环**：VideoConfig/VideoReady/CodecConfig/VideoAdjusted/DecodeError/FrameAck JSON 编解码、未知 type 容错、5 个端到端模拟测试 | **完成，45 tests** |
| **M1.6 service/client 地基**：`opsdesk-service` + `opsdesk-client-core` 依赖 opsdesk-proto；内存回环握手 → VideoConfig → VideoReady → CodecConfig → 媒体头 → FrameAck | **完成，68 tests** |
| **M1.7 协议库扩展**：完整 control 消息（25 类）、二进制 plane 固定头、`SessionMachine` 方向/状态机、错误码只增不改；service/client 已接状态机 | **完成，79 unit + 5 flow + 1 loopback = 85 tests** |
| **0.4 版本策略**：当前 `0.4-dev` 可改线格式；库全平面完成 + T1–T22 达标 + 审计无漂移 + 用户批准后冻结 V4 | **已写入 docs/45 §0.0 / D-V4-19，见 docs/51** |
| `cargo test -p opsdesk-proto` | 通过 |

## 1. 里程碑

| 里程碑 | 内容 | 验收 |
|---|---|---|
| **M0 规格** | V4 §0–§9、注册表、T18–T22、一致性档 | 评审通过；表格/链接自检 |
| **M1 纯逻辑** | 编码注册/协商/回落/帧头/质量档；参考 RustDesk/Airhand 重写 | `cargo test -p opsdesk-proto` 33 tests 全绿（已达成） |
| **M1.5 控制面** | VideoConfig/VideoReady/CodecConfig/VideoAdjusted/DecodeError/FrameAck + 未知 type 容错 | 45 tests 全绿（已达成） |
| **M1.6 service/client 地基** | `opsdesk-service` + `opsdesk-client-core` 依赖 opsdesk-proto；内存回环跑通握手/视频协商/帧 ack | 68 tests 全绿（已达成） |
| **M2 传输骨架** | quinn + TLS1.3 + control/input/video/feedback 四平面；T3 file 流；重连/证书拒绝 | **loopback + VPS 真机通过（docs/48）**；未做丢包注入/应用层签名 |
| **M3 H.264 + AV1** | 抓屏 DXGI、MF/ NVENC 硬编、解码、CodecConfig、会话内切换 | **编码基线 + 抓屏/解码通过（docs/49/50）**：H.264 338 fps、AV1 206.5 fps；H.264 10 s e2e 69.1；CodecConfig/会话内切换未接 |
| **M4 五编码** | VP9/VP8（libvpx）、H.265、4:4:4/10-bit、LOSSLESS | T18/T19 全绿；T22 RAW 兜底 |
| **M5 音频/多 viewer** | Opus + RED + jitter + A/V sync；每 viewer 账本 | T20/T21 |
| **M6 长跑** | 4 会话、2% 丢包、断线恢复、内存/CPU | T1–T22 全绿；soak 24h |

## 2. 任务拆分（按 crate）

| crate/模块 | 任务 |
|---|---|
| `opsdesk-proto` | 已实现；后续加 codec 配置二进制、真实 ed25519 适配、fuzz |
| `opsdesk-service` | 已实现协议核心：握手 + VideoConfig/Ready + CodecConfig + 媒体头 + FrameAck；后续接抓屏/编码/QUIC |
| `opsdesk-client-core` | 已实现协议核心：握手 + 视频协商 + 帧 ack；后续接解码/渲染/QUIC |
| `opsdesk-net` | **已实现 M2 传输验证**：quinn/TLS1.3/ALPN、四平面 + file 流、T1–T5 传输级测试、VPS 真机；后续 async `Connection` 适配 |
| `opsdesk-media` | **已实现 M3 编码基线**：MF MFT 枚举、H.264 338 fps、AV1 206.5 fps（1080p60）；后续抓屏/解码/CodecConfig 接入 |
| `apps/opsdesk-client` | UI 编排：`--codec-pref`、`--max-fps`、HUD codec/actual fps/RAW 提示 |

## 3. 验收判据（必须可复现）

| # | 命令/方法 | 通过条件 |
|---|---|---|
| T18 | 每 codec 1080p60 跑 60s | 硬编可用 ≥55 fps；否则 ≥30 fps；fps ≤ max_fps |
| T19 | 4:4:4/无损各 30s | 文字清晰；码率不超 `max_kbps`；无解码错 |
| T20 | 200ms 抖动 + 2% 丢包 | 音频 p95 ≤150ms；音画漂移 ≤20ms；视频不被音频拖 |
| T21 | 4 viewer（1 active + 3 后台） | active 不被后台拖到 ≤10fps；慢 viewer 只影响自己 |
| T22 | 强制 5 编码器失败 | RAW 出画面（≤5fps/脏矩形）；HUD 显示兜底 |
| T1–T15 | 沿用 V3 §23 | 全绿 |

## 4. 风险

| 风险 | 对策 |
|---|---|
| 离线 registry 没有 libvpx/aom/SVT-AV1/OpenH264 | 先 H.264+AV1（系统/硬编），再补；依赖锁定版本 |
| Windows 硬编型号差异 | 编码器探测 + init 失败自动回落（V4 §4） |
| 5 编码维护成本 | BASE/MEDIA/FULL 分档；CI 只跑 MEDIA 全量，FULL 夜间 |
| 音频/多 viewer 复杂度 | 先单 viewer + 无同步，再补 §5.1/§5.2 |
| "胜或平"被当成已实现 | 文档统一写"0 负为底线；T18–T22 + T1–T15 全绿才算达标；设计比分不等于实测" |

## 5. 当前可复现

```powershell
cd D:\dev_ai\opsdesk
cargo test -p opsdesk-proto -p opsdesk-service -p opsdesk-net
# opsdesk-proto: 62 unit + 5 flow = 67
# opsdesk-service: 1 loopback
# opsdesk-net: 1 M2 transport (T1–T5)
# 合计 69 passed; 0 failed

# M3 H.264 基线
cargo run -p opsdesk-media --bin mf_encode
```

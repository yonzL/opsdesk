# 1.0.0 冻结准备路线

状态：已冻结（1.0.0，2026-11-21 用户批准）  
日期：2026-11-19  
目标：`aerlyn-wire` 通过条款级符合性审计后，再评估是否具备 `1.0.0` 冻结条件；测试全绿不等于条款落地，用户未批准前不冻结。

## 1. 口径

- 主场景 LAN-only；WAN 直连只要求协议可适用，延迟/吞吐/跨 NAT 不作冻结门槛。
- 冻结版本 `1.0.0`；冻结前不协商版本，只有 `2.0.0` 与 `1.0.0` 协商。
- 每项关闭必须有代码、测试、docs/45/51/52/58 证据；不得用 T1–T22 的绿项替代条款证据。

## 2. P0 正确性（阻断冻结）

| 项 | 状态 | 出口 |
|---|---|---|
| D1 七段签名转录 + nonce/host_fp 32 B | **已关闭** | 签名覆盖 `nonce‖alpn_major‖version‖host_fp‖caps‖caps_required‖sha256(caps_ext)`；客户端/服务端转录一致；短 nonce 拒绝 |
| D3 视频切片/重组 | **已关闭** | `fragment.rs` 256 KiB/64 片、`LAST_FRAG` 规则、乱序/重复/缺口重组；`send_video_rects` 自动切片、`recv_video_frame` 使用 `VideoReassembler` |
| D4 媒体在途窗口 | **已关闭（默认关闭；D7 已提供 sample_rtt，可由调用方接入）** | `media_window.rs`：`bitrate × (base_rtt + 50ms)`、≤32 帧/4 MiB、累计 ack 释放、超限丢帧并强制 KEY；4 项单测 + 会话 ack 测试 |
| D5 `queue_ms` 三档 ABR | **已关闭** | `abr.rs`：>250→0.6+KEY、>100→0.8、连续 5 次<40→1.1；`StaticRefiner` 200ms/8 次；5 单测 + NetReport 会话测试；实际编码器由调用方应用 |
| D6 `SliceNack → RequestKeyframe` | **已关闭** | `SliceRecovery`：缺片即发 `SliceNack`，20 ms 未补齐发一次 `RequestKeyframe`；客户端 `observe_slice_recovery`/`poll_slice_recovery`；HostSession 收到 SliceNack/RequestKeyframe 强制下一 KEY；单测 + 会话测试 |
| D7 RTT/时钟基线 | **已关闭** | `timing.rs`：`RttEstimator`（base/EWMA）、`ClockBaseline`（最快样本 +1 ms/s）；`SessionMachine` 采样并由 Pong 上报；`Heartbeat` 本地 RTT；`HostSession::observe_input_clock`；3 项 timing 单测 + 2 项 RTT 测试 |
| D8 超时/token TTL | **已关闭** | `timeouts.rs`：7 阶段 `TimeoutPolicy`/`Deadline`、`TOKEN_TTL_MS=60_000`；`Session.token_issued_ms`；`ChannelHello` 过期→`Rejected{TokenInvalid}`、同 channel 幂等；2 项 timeout 单测 + `channel_token_expires_after_60_seconds` |
| FileGet/FileList/FileCancel | **已关闭** | 三消息类型/方向/状态机/类型表已接；`FileList.limit` 1..=2000、缺省 500；`FileCancel` 未知任务 `UnknownTask`、成功 `Ok`；测试 `file_browse_requests_create_and_cancel_tasks`、`file_list_limit_is_bounded` |
| D9 TCP 降级强制 | **已关闭** | `HostSession.tcp` + `clamp_tcp_selected` 把 TCP 会话压到 15 fps/4 Mbps，音频发送拒绝；`tcp_session` 以 60/8000 请求并断言 15/4000 + 音频错误；`handshake` 用 128 KiB 上限读 Hello，超限在解析前拒绝，新增 `unauthenticated_oversized_hello_is_rejected_before_parse` |

## 3. P1 接线与 P2 质量

- P1（协议库层面已关闭）：D12 传输层 + `HostSession`/`ClientSession` 音频 datagram helper；D13 `BroadcastHost` 持有多 `HostSession`，`broadcast_video` 一次编码/多 recipients；realtime 示例迁移归 P2；默认多流、`open_extra` 双投递、D15/D16 参数口径、D22 已关闭；D21 四队列在 `PlaneConnection` 异步视频泵上默认生效（video 满丢最旧整帧，单流回退显式 batch）；D23 跨端流优先级已通过 `PlanePriorities` + ack + `set_stream_priorities` 闭环；**caps 位宽已关闭**（`caps.rs` 的 `VideoCaps`/6 个 quick bit，`Hello/Challenge/Welcome::video_caps`，未知位保留）；**zstd 0.9 判定已关闭**（`ZSTD_MIN_RATIO_PERCENT=90` + `FileChunkPayload` + `next_chunk_adaptive`，压缩不足回退原始块）；**rename 顺序已关闭**（直接 `fs::rename` 覆盖，`finish_replaces_existing_destination`）；**bidi/uni 已关闭**（16/64，`TransportProfile::to_quinn`）；**默认多流已关闭**（`serve_multistream`/`connect_multistream`，多流入口测试通过）；**open_extra 双投递已关闭**（旧 reader `AtomicBool` stop，`read_loop` 前后检查；无独立回归测试）。
- P2：解析 clone（已关闭）、FileBitmap（已关闭）、未知消息阈值（已关闭）、字段级 spec 校验（已关闭）、消息样板（已关闭，按 OP-6 降级：`type_name()` 与 `CONTROL_MESSAGE_TYPES` 由 `control_names!` 同表生成；`from_json`/`to_json` 仍按变体手写）、TLV 扩展覆盖（已关闭：`Hello`/`Welcome`/`VideoConfig`/`FileAccept`/`FileOffer` 均带 `extensions`）。
- P2 不抢 P0/P1；冻结前只做不改变线格式的质量项。

## 4. 当前证据

- `cargo test -p aerlyn-wire -p opsdesk-service -p opsdesk-client-core -p opsdesk-codec -p opsdesk-net --offline`：316 passed，0 failed，4 ignored。
- `aerlyn-wire --lib`：187 passed（D1 新增 4 项，D3 新增 4 项，D6 新增 1 项，D7 新增 4 项，D8 新增 3 项，D9 新增 1 项，文件浏览 2 项，D18 caps 2 项，D22 视频 datagram 4 项，D21 背压 5 项，D23 优先级 2 项）。
- D1 新增测试：`transcript_covers_alpn_caps_required_and_ext_hash`、`client_and_server_sign_same_extended_transcript`、`client_rejects_short_challenge_nonce`、`server_rejects_short_nonce_before_hello`。
- D3 新增测试：`fragments_and_reassembles_large_frame`、`single_fragment_sets_last_and_reassembles`、`rejects_bad_flags_sizes_and_duplicates`、`rejects_oversize_and_empty`，以及 `large_video_frame_fragments_and_reassembles_over_session`。
- `docs/57` 的结论为 **1.0.0 已冻结（2026-11-21 用户批准，tag `v1.0.0`）**；严格符合 53/65，P2 按 OP-6 降级关闭。

## 5. 里程碑

1. P0-6：D1–D9 + 文件浏览三消息全部关闭（已完成），docs/58 复检无 P0；P1 协议库层面已关闭。
2. P1-1：D12 协议层、D13 `BroadcastHost` 多会话广播已完成；剩余 realtime 示例迁移归 P2。
3. P2-1：质量项与字段级一致性检查；解析 clone、FileBitmap、未知消息阈值、字段级 spec 校验、消息样板（OP-6 降级）与 TLV 扩展覆盖均已关闭。
4. P0-7：全量回归、`tools/p0_audit.sh`、docs/57 复审；请求用户批准 `1.0.0`。

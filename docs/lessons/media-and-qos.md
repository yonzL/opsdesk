# 上游考古 · 视频媒体面与 QoS（评审 v2 用）

> **覆盖**：帧语义（拉/推）、编码协商、帧号与 ack、关键帧、脏区、光标、音频、多屏与 DPI、压缩适用面、码率/帧率自适应。
> **规模**：已确认 **23 条**（其中 2 条含本机字节数实测）+ 需真机 **7 条**；覆盖 29 个文件。
> **只读边界**：未编译、未修改任何上游或 opsdesk 文件。路径缩写与版本见 [transport-and-session.md](transport-and-session.md#证据基线与路径缩写)。

---

## 一、已确认（23 条）

| # | 坑（现象） | 源码真相 | 证据（文件:行） | 新项目采纳 |
|---|---|---|---|---|
| M01 | 固定节拍拉流被当成帧率 | 250 ms 是 gpui UI `timer`，回调里**阻塞**取一帧；注释自述"约 4 fps"、"UI 每 250ms 的阻塞取帧会和输入事件串帧" | `crates/opsdesk-ui/src/window/session/mod.rs:104`、`:119`、`:470-483` | 节拍改服务端推送；`FrameRequest{monitor,max_fps,max_bw_kbps}` 只在参数变化时发 |
| M02 | 请求-响应怎么摊 RTT | 客户端**只有收到更新才补发**下一个请求（`isUpdated()` 消费标志）；服务端 `sendUpdate()` 第一件事是"没有请求就 return" | `tvnc/viewer-core/UpdateRequestSender.cpp:59-84`、`:117-123`；`tvnc/viewer-core/RemoteViewerCore.cpp:150`、`:347-371`；`tvnc/fb-update-sender/UpdateSender.cpp:329-339` | 在途窗口 `MAX_INFLIGHT_FRAMES=1`，但补发必须由 `FrameAck` 触发，不能由定时器 |
| M03 | 增量语义 ≠ 第 N 帧 | `incremental` 为真把请求矩形并入"增量区"，为假并入"全量区"；一次 `FB_UPDATE` 携带多组矩形 | `tvnc/fb-update-sender/UpdateSender.cpp:710-733`；`tvnc/rfb/MsgDefs.h:36`、`:48` | 帧必须带 `frame_id` 与"自上次以来"语义：`FrameRequest{since_frame_id:u64}` |
| M04 | v2 是快照语义，成熟栈是流语义 | 换 H.264 后"请求一帧"不成立；至少缺 `FrameStart/End{frame_id,ts}`、`FrameAck`、`RequestKeyframe`、`EncoderConfig` | `docs/39-protocol-spec-v2.md:76`、`:300`（现状）；对照 M08/M09/M13 | 先定 `FrameHeader`，再谈编码器替换 |
| M05 | 编码协商：客户端报能力、服务端裁决 | 客户端 `SupportedDecoding{ability_*, prefer, i444, prefer_chroma}`，服务端 `SupportedEncoding{h264,h265,vp8,av1,i444}`；生效值是 `negotiated_codec()`，建编码器失败回落 VP9 | `rs/libs/base/protos/message.proto:109-123`、`:656-674`；`rs/src/server/video_service.rs:661-692`、`:772-779`、`:1092` | `CodecCaps{codec,profile,chroma,max_w,max_h,max_fps,hw}` 列表随 `Welcome::Ok` 下发，host 裁决 |
| M06 | RDPGFX 的 caps 是"广告版本串 + 服务端确认" | 客户端一次广告 8/8.1/10/10.1…，服务端 `CapsConfirm` 选一个；可用 codec 由**版本 + flags** 推导（AVC444v2 ≥103 且未禁、AVC420 需 8.1+flag、HEVC ≥113+flag） | `frdp/channels/rdpgfx/client/rdpgfx_main.c:390-520`、`:746-788`；`frdp/include/freerdp/channels/rdpgfx.h:115-116` | `CodecCaps.codec_version:u16`；回落链写死 `h264→vp9→mjpeg`，HUD 显示实际选中项 |
| M07 | 单 bit 表达不了 codec 的 profile/chroma/硬件 | H.264 还分 I420/I444，`SupportedEncoding.i444` 是**独立子结构**，并有 `prefer_chroma` | `rs/libs/base/protos/message.proto:117-123`、`:672-673`；`frdp/channels/rdpgfx/client/rdpgfx_codec.c:352-380` | caps 保留位里定 4 位：`CODEC_H264=41`、`CODEC_VP9=42`、`CHROMA_I444=43`、`HW_ENCODE=44`；profile 走 `CodecCaps` 不占 caps |
| M08 | 帧标识 + 深度的最小集合 | `RDPGFX_FRAME_ACKNOWLEDGE{queueDepth,frameId,totalFramesDecoded}`；QoE ack 另有 `timestamp/timeDiffSE/timeDiffEDR` | `frdp/channels/rdpgfx/client/rdpgfx_main.c:837-839`、`:888-891`、`:1576-1587` | `FrameAck{frame_id,queue_depth,decoded,recv_ts_us,decode_done_ts_us}` 走 channel 2 上行 |
| M09 | 服务端"发一帧等 ack"（3s） | 发完一帧最多等 3s，每 300 ms 轮询"所有连接是否都确认"，齐了才进下一帧；客户端回 `Misc::VideoReceived` | `rs/src/server/video_service.rs:1009-1021`；`rs/src/server/connection.rs:3953-3957` | `MAX_INFLIGHT_FRAMES=2`；3s 无 ack 判流故障并 `Bye{code=9}` |
| M10 | 客户端队列满了要主动要关键帧 | `VIDEO_QUEUE_SIZE=120`；`force_push` 溢出时发 `RefreshVideo` 请求重建 | `rs/src/client.rs:112`；`rs/src/client/io_loop.rs:1716-1729` | `RequestKeyframe{reason:u8}`（1=溢出 2=新接入 3=解码错 4=丢包），服务端必须回 `key=true` |
| M11 | ABR 的输入是**排队延迟**不是路径 RTT | 注释自述：`TestDelay` 与视频共用同一条流，测的是"视频前面的队列"；基线取本连接历史最小值，150 ms 阈值、连续 3 次坏才降、每次最多降 1/5、1s 超额腰斩 | `rs/src/server/video_qos.rs:42-47`、`:66`、`:104-154` | `FrameAck` 带 `send_ts_us` + `queue_depth`，服务端自算排队延迟；阈值照抄 150ms/3 次/1s 腰斩 |
| M12 | 码率型编码器有下限 → 先降码率后降帧 | 注释："bitrate-targeted encoders do not send fewer bytes at fewer frames"；1080p 基准 2073 kbps，Balanced(0.67)=1389 低于 2000 → 乘 2.0 得 ~2778 kbps；非 H.264 ×1.5 | `rs/src/server/video_qos.rs:21-22`、`:57-61`；`rs/libs/scrap/src/common/codec.rs:893-895`、`:929-959`；`rs/libs/scrap/src/common/hwcodec.rs:254-283` | `target_bitrate_kbps = clamp(base*ratio,800,8000)`，`ratio∈{0.5,0.67,1.5}`；先降码率，1s 内压不住再降帧 |
| M13 | 关键帧 = 重建整条编码器 | 刷新、新订阅、codec 变化、编码失败全走 `bail!("SWITCH")` 重建；macOS 注释自述重入会"restarting the warm-up forever" | `rs/src/server/video_service.rs:760-771`、`:1290-1297`、`:1333-1345` | `RequestKeyframe` 必须能**只**请求 IDR（`EncoderCmd::ForceIntra`），不许重建 encoder |
| M14 | RDPGFX 没有"请求关键帧"命令 | 0x00–0x1B 全表只有 `FRAMEACKNOWLEDGE(0x0D)` 与 `QOEFRAMEACKNOWLEDGE(0x16)`；恢复靠 `RESETGRAPHICS`/`CREATESURFACE` | `frdp/include/freerdp/channels/rdpgfx.h:64-92` | 这条要自定，写进附录 B；不能指望"照 RDP 抄" |
| M15 | 脏区是"区域加法"不是矩形列表 | `addChangedRegion` 用 `Region::add` 合并、`crop` 裁边；发送时 `splitRegion` 切成编码器友好的矩形，一次 `FB_UPDATE` 带 normal/lossless/video/copy 四组 | `tvnc/desktop/UpdateKeeper.cpp:40-54`、`:139-161`；`tvnc/fb-update-sender/UpdateSender.cpp:490-559` | `FrameHeader.rect_count:u16` + `Rect{x,y,w,h}`(u16×4)；先支持 1 个全屏矩形，字段现在就留 |
| M16 | 脏区收益量化 | lossless 补刷每次只取 1/100 屏，"at 20 fps full screen will be sent in 5 sec"；本机实测 1080p q70：纯色 32.5KB / 照片 45.5KB / 混合 244.6KB / 文字 **443.5KB** | `tvnc/fb-update-sender/UpdateSender.cpp:513-516`；本机合成图实测（System.Drawing → JPEG q70，2026-11-15） | 容量规划按文字/IDE 场景 25–35 Mbps/会话，不许按 4 Mbps 做 |
| M17 | 全屏 JPEG 的 4 会话账 | 上述实测 ×10fps：单会话 2.66 / 3.73 / 20.04 / 36.33 Mbps；4 会话 10.6 / 14.9 / 80.2 / **145.3 Mbps**（4.8–65.4 GB/h） | 本机实测；对照 `rs/libs/scrap/src/common/codec.rs:929-959`（RustDesk 1080p 目标 2.0–2.8 Mbps） | 补判据 T1b：1080p 文字场景 4 会话 ≤ 40 Mbps（H.264 目标），JPEG 路径标注"仅排障用" |
| M18 | 光标是三条独立消息 | `CursorData{id,hotx,hoty,w,h,colors}`（zstd、按 id 去重）、`CursorPosition{x,y}`、`CursorId`；位置由独立 service 每次移动即发 | `rs/libs/base/protos/message.proto:317-331`、`:1016-1018`；`rs/src/server/input_service.rs:356-393`、`:425`；`rs/src/client/io_loop.rs:1827-1857` | 新增 channel 4 `cursor`：`CursorShape{id,hotx,hoty,w,h,colors}` + `CursorPos{x,y}`（≤8 B/次） |
| M19 | 把光标画进画面的代价 | "draw cursor" 路径在客户端移动时 `Restore background under the cursor shape` 并把该矩形 `changedRegion.addRect`；另有 `X_CURSOR(-240)/RICH_CURSOR(-239)/POINTER_POS(-232)` 伪编码 | `tvnc/fb-update-sender/CursorUpdates.cpp:60-65`、`:86-104`；`tvnc/rfb/EncodingDefs.h:68-70` | 帧头 `flags.CURSOR_EXCLUDED`，光标本地合成；否则鼠标一动整屏重编码 |
| M20 | 音频与画面同连接，但积压时只丢音频 | 10 ms 一包（`960*4` B @48k stereo）、100 包/s，先发 `AudioFormat`；`latency > 1000ms` 且是音频帧则丢弃，视频不丢 | `rs/src/server/audio_service.rs:24`、`:133`、`:213`；`rs/src/server/connection.rs:1095-1103` | channel 5 `audio`（uni，host→client）：`AudioFmt{codec=0(opus),rate=48000,ch=2,frame_ms=10}` + 裸包；`caps::AUDIO=45` |
| M21 | "抬视频优先"被回滚过的物证 | `select!` 里 `// biased; // video has higher priority // causing test_delay_timer failed while transferring big file` | `rs/src/server/connection.rs:739-740` | 音频/画面/文件三条独立 QUIC 流；control 只跑 JSON，永不放媒体 |
| M22 | 多屏与显示参数的完整集合 | `DisplayInfo{x,y,w,h,name,online,cursor_embedded,original_resolution,scale}`；`SwitchDisplay{display,x,y,w,h,cursor_embedded,resolutions,original_resolution}`（屏可为子矩形）；`CaptureDisplays{add,sub,set}`；FreeRDP `MapSurfaceToScaledOutput{originX,originY,targetW,targetH}` | `rs/libs/base/protos/message.proto:38-48`、`:605-621`；`rs/src/server/connection.rs:3908-3912`、`:4610-4625`；`frdp/channels/rdpgfx/client/rdpgfx_main.c:2179-2193`、`:2224-2249` | `DisplayInfo` 加 `scale,orig_w,orig_h,online,cursor_embedded`；`FrameRequest` 加 `rect{x,y,w,h}` |
| M23 | 压缩的真实适用面 | zstd level 3 只用于剪贴板、光标形状、终端输出；**视频帧一次没用过**（走编码器）。RFB 的 Tight(zlib)/ZRLE 省的是**位图块**，还协商压缩级 `-256..-247`；RDPGFX 用 surface↔cache | `hbb/src/compress.rs:7`、`:14`、`:17-39`；`hbb/src/config.rs:51`；`rs/src/server/connection.rs:3413`；`tvnc/rfb/EncodingDefs.h:57-66`；`frdp/include/freerdp/channels/rdpgfx.h:65-82` | 只对 channel 3 的 `kind=1` 文件块按阈值开 zstd：`payload ≥ 4 KiB && ratio < 0.9` 才发压缩帧，新增 `kind=2` |

补充（同一路证据，未编号计数）：TightVNC 连 **JPEG 质量级与压缩级都协商**（`QUALITY_LEVEL_0..9 = -32..-23`、`COMPR_LEVEL_0..9 = -256..-247`，`tvnc/rfb/EncodingDefs.h:57-85`）；v2 把 JPEG q70 写死，等于放弃了成熟实现里最便宜的一档画质控制。

## 二、需真机验证（不计入 23 条）

1. 250 ms 定时器 + 阻塞取帧的真实端到端帧率：双机 RTT 5/20/60 ms 三档，预期 3.2–3.9 fps。
2. 真实 Windows 桌面（IDE + 浏览器 + 文档）的 1080p q70 帧字节数，确认文字场景 ~440 KB 量级。
3. JPEG q70 再套 zstd 的实际压缩率（预期纯色/照片 <2%，文字位图 5–10%）。
4. channel 3 文件块的 zstd 收益（源码/日志/CSV 各 100 MB）。
5. QUIC 上 audio(100 pkt/s)+frame(30fps)+file 并发时 frame 的 ack 间隔与 audio underrun 次数。
6. RustDesk `SWITCH` 重建 1080p60 H.264 硬件编码器的首帧时延。
7. `FrameAck` 带 `queue_depth` 后 ABR 在 200 ms 抖动 + 2% 丢包下的收敛速度。

## 三、被推翻的写法

| v2 原写法 | 源码真相（文件:行） | 后果 |
|---|---|---|
| §9「画面永不排队：请求-响应模式天然如此（客户端 250ms 要一帧）」 | 250 ms 是 UI timer + 阻塞取帧；成熟栈是服务端推 + ack（M01/M09） | "永不排队"只在 4 fps 下偶然成立；换推流后整节失效 |
| §9「服务端只保留最新 1 帧」「满了丢弃旧帧」 | 服务端发一帧是在等**每连接 ack**，没有帧队列可丢；真队列在客户端（120），溢出必须 `RefreshVideo`（M09/M10） | 伪优化：丢帧后没有恢复路径，画面会一直花 |
| §2.2「二进制 `u32 w \| u32 h \| u32 len \| JPEG`」 | 成熟栈帧头都有 `frameId/pts/key/queueDepth` 反馈（M04/M08） | 无帧号 ⇒ 无法 ack / ABR / 端到端时延；且是 wire 格式，日后再补等于破版本 |
| §3.2 caps bit0 `VIEW` | codec 协商是 (codec, profile/chroma, hw, prefer) 四元组 + 版本×flags 二维（M05–M07） | 单 bit 之后只能靠改 caps 语义，而 §3.2 自己禁止"回收语义" |
| §0.2「链路 0.5–0.8 MB/s，压缩收益 <5%，CPU 换不起」 | 该结论只对已编码视频成立；文字场景 1080p q70 一帧 443.5 KB，10 fps 即 36.3 Mbps（M16/M17/M23） | 带宽预算整体差 1–2 个数量级；channel 3 文本块失去 70% 级收益 |
| §6.1 `Displays{id,x,y,w,h,primary}` | 上游还有 `scale/online/original_resolution/cursor_embedded`，且屏可以为子矩形（M22） | 150% 缩放下坐标必错；无法做窗口共享；拔插屏无法降级 |

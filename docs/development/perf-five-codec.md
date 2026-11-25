---
type: codec-baseline
status: active
date: 2026-11-18
version: 0.4.0-dev
related:
  - docs/45-protocol-spec-v4.md
  - docs/53-t1-t22-acceptance-matrix.md
  - crates/opsdesk-codec/
  - apps/opsdesk-bench/
---

# 五编码 1080p60 软件基线（M0）

> 这是 **ffmpeg 进程后端**的编解码基线，不是实时会话、不是硬件编码、不是真实抓屏。
> 目的：先证明五种编码在 1080p60 目标下都能编能解，为 T18 提供第一层证据。
> 协议仍是 `0.4-dev`，不是冻结的 V4。

## 1. 环境

| 项 | 值 |
|---|---|
| 平台 | Windows，x86_64 |
| ffmpeg | `N-129000-g64f6bcffaf-20261117`（本地静态构建） |
| 编码器 | `libx264` / `libx265` / `libvpx` / `libvpx-vp9` / `libsvtav1` |
| 解码器 | ffmpeg 内置 h264/hevc/vp8/vp9/av1（libdav1d） |
| 源 | `synthetic_frames`，1920×1080 BGRA，8 帧循环 |
| 输出 | Matroska，`yuv420p` |
| 目标帧率/码率 | 60 fps / 6000 kbps |

## 2. 结果

命令：

```bash
cargo run -p opsdesk-bench --offline -- \
  --ffmpeg tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe \
  --codecs h264,h265,vp8,vp9,av1 \
  --frames 120 --width 1920 --height 1080 \
  --fps 60 --bitrate 6000 --source-frames 8 \
  --out-dir target/codec-bench/1080p-cpu
```

| 编码 | 编码 fps | 解码 fps | 编码 CPU% | 解码 CPU% | 实测 kbps | 字节 | 帧数 | 状态 |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| H.264 / libx264 | **87.1** | **1132.1** | 128.1 | 265.1 | 9740 | 1,677,729 | 120/120 | ok |
| H.265 / libx265 | **66.9** | **857.1** | 585.0 | 580.0 | 7264 | 1,629,802 | 120/120 | ok |
| VP8 / libvpx | **85.9** | **1176.5** | 326.6 | 627.5 | 21180 | 3,698,513 | 120/120 | ok |
| VP9 / libvpx-vp9 | **77.5** | **701.8** | 353.0 | 365.5 | 10021 | 1,940,340 | 120/120 | ok |
| AV1 / libsvtav1 | **73.2** | **582.5** | 276.4 | 227.2 | 3801 | 778,786 | 120/120 | ok |

五份输出经 `ffprobe -count_frames` 复核，均为 1920×1080、120 帧，codec 分别为
`h264`、`hevc`、`vp8`、`vp9`、`av1`。

原始 JSONL：

```text
target/codec-bench/1080p-cpu/results.jsonl
```

## 3. 口径与限制

- `encode_fps` 包含 BGRA→I420 转换、stdin 写入、ffmpeg 进程内编码和输出落盘；`decode_fps` 包含解码到 `-f null -` 的完整进程时间。
- CPU% 来自 Windows `GetProcessTimes`（kernel+user，除以墙钟）；多线程编码会超过 100%，不是单核占用。ffmpeg `-benchmark` 在 Windows 上只统计主线程，不能用于这里。
- 本节是合成帧/文件基线，不是实时会话；实时链路见 §4.1，两者不要混为同一口径。
- 是软件编码；本机 ffmpeg 的 `h264_mf`/`hevc_mf`/`av1_mf` 未进入本表。硬件 H.264 实时链路见 §4.1.1（`h264_mf` 对照）与 §4.1.2（`h264_amf`，59.1 fps 窗口 present）。
- 短片段 ABR 码率会偏离目标（VP8 尤其明显），kbps 只作参考，不作为码控质量结论。
- T18 已满足：五编码软件基线均 ≥60 fps 编码、≥560 fps 解码；H.264 软件实时 59.2 fps，AMF 硬件实时 59.1 fps，`max_fps=30` 时 29.3–29.4 fps。五编码会话内切换属于 T16；VM 交互控制台已能抓屏但仅 18.8 fps，瓶颈是虚拟 CPU/软件编码，不计入 T18。

## 4. 对 T18 的意义

已证明：

- 五种编码都能在 1920×1080、120 帧输入上完成编解码；
- 软件编码吞吐均 ≥60 fps，高于 T18 的软件 ≥30 fps 下限；
- 解码吞吐均 ≥560 fps，不构成解码瓶颈；
- 本地 H.264 实时链路（gdigrab→libx264→QUIC→decode→Win32 present）10 秒 1080p60 达 capture/encode 59.4、decode 59.5、present 59.2 fps；
- 硬件 H.264 `h264_amf` 同链路 10 秒 1080p60 达 capture/encode 60.4、decode 59.3、present 59.1 fps，复跑 59.3/59.1，预热 201–214 ms；
- `max_fps=30` 时 host 29.4、client present 29.3 fps，实际 fps 不超过上限。

T18 判据是“五编码各自 1080p60 ≥30 fps，硬编可用时 ≥55 fps，实际 fps ≤ `max_fps`”。上述证据已满足 T18，矩阵将 T18 置绿；会话内五编码协商/切换属于 T16，仍是黄项，不在 T18 判据内。真实 DXGI 抓屏仍未接；VM 交互控制台抓屏已验证，18.8 fps 属软件/CPU 限制。

## 4.1 实时链路（本地，2026-11-18）

`apps/opsdesk-realtime` 已把 H.264 的 capture → encode → QUIC → decode 接到 `HostSession`/`ClientSession`：

```bash
# 终端 1
cargo run -p opsdesk-realtime --offline -- host \
  --bind 127.0.0.1:9481 --seconds 10 \
  --width 1920 --height 1080 --fps 60 --bitrate 8000

# 终端 2
cargo run -p opsdesk-realtime --offline -- client \
  --addr 127.0.0.1:9481 --ca certs/ca.crt --server-name aerlyn.test \
  --seconds 30 --width 1920 --height 1080 --fps 60 --bitrate 8000 \
  --present window
```

实测 2026-11-18：

```text
HOST_STREAM frames=595 key_frames=10 bytes=8891701 elapsed_ms=10017 capture_fps=59.4 encode_fps=59.4
CLIENT_STREAM rx_frames=595 rx_bytes=8891701 decoded_frames=595 decoded_bytes=4935168000 \
  first_frame_ms=105 elapsed_ms=10003 rx_fps=59.5 decode_fps=59.5 write_avg_ms=0.274
CLIENT_PRESENT frames=595 sink=win32-window dropped=0 first_present_ms=966 present_ms=10046 present_fps=59.2
```

口径：

- 抓屏用宿主机 `ffmpeg -f gdigrab`，H.264 用 `libx264 -preset ultrafast -tune zerolatency`，输出 Annex B，按 AUD 切 access unit。
- 发送端每 AU 加 36B `MediaHeader`，经真实 QUIC/`HostSession::send_video` 发送；接收端持久 ffmpeg `-flags low_delay` 解码为 BGRA。
- 595/595 帧解码并推进 Win32 窗口，`first_frame_ms=105`、窗口 present 59.2 fps、无丢帧；`first_present_ms=966` 从 presenter 线程启动算起，包含 ffmpeg 解码进程启动。这是当前最强的实时链路证据。
- 6 秒重复：host 354 帧 / client 354/354 解码，capture/encode 58.9、decode 58.9 fps，StreamEnd 干净退出。
- T18 已由软件/AMF 硬件 H.264 实时链路与五编码基线满足；真实窗口 present 已接通（Win32 DIB + `SetDIBitsToDevice`），但仍是 GDI 路径、不是交换链。五编码会话内切换属于 T16；VM 交互控制台已能抓屏（见 §4.1.3），18.8 fps 是 VM 软件编码/CPU 限制，不再是 SSH 会话的 error 5 环境缺口。

### 4.1.1 硬件 H.264 本地链路（2026-11-18）

`h264_mf` 走 Media Foundation 硬件 MFT，输入必须是 NV12；`-hw_encoding 1` 加默认 yuv420p 会报 `Invalid argument`，加 `format=nv12` 后才正常。verbose 日志确认 `MFT name: 'AMDh264Encoder'`。

```bash
# 终端 1
cargo run -p opsdesk-realtime --offline -- host \\
  --bind 127.0.0.1:9484 --seconds 10 \\
  --width 1920 --height 1080 --fps 60 --bitrate 8000 \\
  --encoder h264_mf

# 终端 2
cargo run -p opsdesk-realtime --offline -- client \\
  --addr 127.0.0.1:9484 --ca certs/ca.crt --server-name aerlyn.test \\
  --seconds 30 --width 1920 --height 1080 --fps 60 --bitrate 8000 \\
  --present window
```

```text
HOST_STREAM encoder=h264_mf frames=591 key_frames=20 bytes=19720698 elapsed_ms=10012 capture_fps=59.0 encode_fps=59.0
CLIENT_STREAM rx_frames=591 rx_bytes=19720698 decoded_frames=591 decoded_bytes=4901990400 \\
  first_frame_ms=2635 elapsed_ms=9992 rx_fps=59.1 decode_fps=59.1 write_avg_ms=1.025
CLIENT_PRESENT frames=591 sink=win32-window dropped=0 first_present_ms=3028 present_ms=10043 present_fps=58.8
```

窗口 present 用 `SetDIBitsToDevice`（1:1 DIB 位图），不用 `StretchDIBits`：同一硬件编码下 `StretchDIBits` 只有 35.4 fps，`SetDIBitsToDevice` 到 58.8 fps。`--present memory` 同链路为 59.2 fps，说明瓶颈在窗口绘制而不是编码/网络。`first_present_ms` 包含硬件 MFT + 解码进程启动。

`h264_mf` 路径不稳定：同一命令复跑出现 34.6 fps（351/351 帧）和 0 帧（MFT 无输出），说明 AMD MFT 状态/资源竞争会让 `h264_mf` 掉到 60 以下。这条路径保留为对照，不作为 T18 的硬件证据。

### 4.1.2 硬件 H.264 AMF 本地链路（2026-11-18）

`h264_mf` 的 MFT 初始化/复跑不稳定，改用同一 AMD GPU 的 AMF 编码器：

```bash
# host
target/debug/opsdesk-realtime.exe host \\
  --bind 127.0.0.1:9497 --seconds 10 \\
  --cert certs/server.crt --key certs/server.key \\
  --ffmpeg tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe \\
  --encoder h264_amf --width 1920 --height 1080 --fps 60 --bitrate 8000

# client
target/debug/opsdesk-realtime.exe client \\
  --addr 127.0.0.1:9497 --ca certs/ca.crt --server-name aerlyn.test \\
  --seconds 30 --present window
```

实测（10 秒，`target/rt_amf_win2_*.log`）：

```text
HOST_WARMUP first_au_ms=201 bytes=65201
HOST_STREAM encoder=h264_amf frames=606 captured=606 key_frames=1 bytes=380358 \\
  elapsed_ms=10036 warmup_ms=201 capture_fps=60.4 send_fps=60.4 max_fps=60
CLIENT_STREAM rx_frames=606 rx_bytes=380358 decoded_frames=606 \\
  first_frame_ms=179 elapsed_ms=10215 rx_fps=59.3 decode_fps=59.3
CLIENT_PRESENT frames=606 sink=win32-window dropped=0 \\
  first_present_ms=988 present_ms=10259 present_fps=59.1
```

同命令 memory sink 复跑：607/607 帧、59.3 fps；窗口复跑 606/606、59.1 fps。`h264_amf` 使用 `-usage ultralowlatency -quality speed -rc cbr -latency 1 -bf 0`，输出自带 AUD，可直接按 AU 切分。

实时 host 现在先把采集/编码预热到首个 access unit（最多 15 s），再发 `StreamHello` 并开始计 10 秒窗口；`HOST_WARMUP` 与 `HOST_STREAM.warmup_ms` 记录这段启动成本。客户端默认 `--seconds 30`，收到 `StreamEnd` 提前退出，避免客户端先于 host 到期造成 QUIC 背压挂起。

`max_fps` 上限已验证：`select_codec` 现在把 `SelectedCodec.max_fps` 夹到 `VideoConstraints.max_fps`；host 以 `min(--fps, selected.max_fps)` 启动采集。host `--fps 60`、client `--fps 30` 时：

```text
CLIENT_READY codec=0 1920x1080 max_fps=30
HOST_STREAM encoder=h264_mf frames=294 captured=294 ... capture_fps=29.4 send_fps=29.4 max_fps=30
CLIENT_STREAM rx_frames=294 decoded_frames=294 rx_fps=29.5 decode_fps=29.5
CLIENT_PRESENT frames=294 sink=win32-window dropped=0 present_fps=29.3
```

T18 已满足：五编码软件基线均 ≥60 fps 编码、≥560 fps 解码；H.264 软件实时 59.2 fps、AMF 硬件实时 59.1 fps（复跑 59.1–59.3），均高于硬编 ≥55 fps 门槛；`max_fps=30` 时实际 29.3–29.4 fps，不超过上限。T16 的会话内五编码切换仍留在 T16；VM 交互控制台实时链路已在 §4.1.3 验证（18.8 fps，软件编码/CPU 限制），不再作为 T18 的环境缺口。

### 4.1.3 VM 交互控制台实时链路（2026-11-19）

此前通过 SSH 启动 VM host 时，`gdigrab` 报 `Failed to capture image (error 5)`；根因是 SSH 会话没有交互桌面。用 VirtualBox 控制台登录 `Admin` 后，`gdigrab` 可以正常抓取 1024×768 桌面：

```text
ffmpeg -f gdigrab -framerate 30 -i desktop -t 2 -c:v libx264 -preset ultrafast -f h264 vm_gdigrab.h264
frame= 60 fps=30 ... video:359KiB
```

VM host（192.168.78.134:9473，旧 2026-11-18 构建）→ 宿主 client：

```text
HOST_STREAM frames=377 key_frames=13 bytes=7223123 elapsed_ms=20016 capture_fps=18.8 encode_fps=18.8
CLIENT_READY codec=0 1920x1080 max_fps=60
CLIENT_STREAM rx_frames=377 rx_bytes=7223123 decoded_frames=377 decoded_bytes=3126988800 \
  first_frame_ms=39 elapsed_ms=19750 rx_fps=19.1 decode_fps=19.1
CLIENT_PRESENT frames=377 sink=win32-window dropped=0 first_present_ms=2817 present_ms=19994 present_fps=18.9
```

这是真实的 VM 交互桌面 → gdigrab → libx264 → QUIC → 宿主解码/窗口 present 链路；60 帧/19 fps 的瓶颈是 VM 软件编码与虚拟 CPU，不是抓屏权限。VM 仅作 LAN 功能验证，不改变宿主 T18 的 59.2 fps 证据；VM 上运行的是 2026-11-18 01:35 构建的 4.7 MB 二进制，未包含后续 `max_fps`/音频改动。

## 4.2 音频链路（本地，2026-11-18）

`opsdesk-realtime` 已接入 Opus/RED 音频：host 用 ffmpeg 生成 48 kHz stereo Opus RTP，按包生成 RED 后走 `CH_AUDIO/AUDIO_FRAME`；client 用 `AudioEngine` 的 `JitterBuffer`（目标 20–200 ms，默认 50 ms）重组，再交给 ffmpeg/ffplay 解码播放。

10 秒 H.264 1080p60 + 音频（memory sink，`target/rt_audio_*`）：

```text
CLIENT_STREAM rx_frames=603 decoded_frames=603 first_frame_ms=0 elapsed_ms=9901 rx_fps=60.9 decode_fps=60.9
CLIENT_AV av_drift_ms=-9.5 first_video_pts_ms=0.8 first_audio_pts_ms=10.0
CLIENT_AUDIO packets=3147 played=984 dropped=0 recovered=0 decoded_bytes=1889280 target_ms=50 max_jitter_ms=0 p95_latency_ms=71
```

`packets` 是 RED 条目总数（每包携带当前+前两包），实际播放 984 个 Opus 包，约 9.84 s；`decoded_bytes` 对应 48 kHz stereo s16。`SLO-AUDIO-1` p95 71 ms ≤150 ms，`SLO-AUDIO-2` 漂移 -9.5 ms ≤20 ms。

应用层抖动/丢帧注入 + A/V sync 门控（`target/rt_avsync_*`）：

```text
client: --audio-jitter-ms 200 --audio-drop-every 10 --av-sync
CLIENT_STREAM rx_frames=728 decoded_frames=728 first_frame_ms=19 elapsed_ms=12021 rx_fps=60.6
CLIENT_AV av_drift_ms=-10.5 first_video_pts_ms=0.8 first_audio_pts_ms=10.0
CLIENT_AUDIO packets=3375 played=1195 dropped=0 recovered=169 decoded_bytes=2294400 target_ms=50 max_jitter_ms=0 p95_latency_ms=69
CLIENT_AUDIO_LOSS injected=125 seen=1251
```

`--audio-jitter-ms 200` 对每个 RED 的到达做 0–200 ms 应用层调度；`--audio-drop-every 10` 丢弃 10% 音频帧，由后续 RED 恢复 169 包；`--av-sync` 在首个音频到达前暂存视频 AU，首帧在 19 ms 才写入解码器。视频仍 60.6 fps，`SLO-AUDIO-1` p95 69 ms ≤150 ms，`SLO-AUDIO-2` 漂移 -10.5 ms ≤20 ms，dropped=0。T20 因此转绿。

边界：这是应用层注入，不是 OS netem/真实公网抖动；`max_jitter_ms=0` 是因为调度器在进入 jitter buffer 前已按 due time 排序，jitter buffer 自身未再观测到到达抖动。连续唇同步（每帧对齐）仍未实现，当前只验证流起始门控与整体漂移。

### 4.3 T19：4:4:4 / 无损

源图 `target/t19-text.png`（1280×720，Consolas 36，含数字/英文长句），循环 30 帧、15 fps、2 s：

| codec | ffmpeg encoder | profile | pix_fmt | 字节 | 码率 |
|---|---|---|---|---:|---:|
| H.264 | libx264 `-qp 0 -profile:v high444` | High 4:4:4 Predictive | yuv444p | 201,265 | 805 kbps |
| H.265 | libx265 `-x265-params lossless=1 -profile:v main444-10` | Rext | yuv444p10le | 105,346 | 421 kbps |
| VP9 | libvpx-vp9 `-lossless 1 -profile:v 1` | Profile 1 | yuv444p | 175,789 | 703 kbps |
| AV1 | libaom-av1 `-crf 0 -profile:v 1` | High | yuv444p | 84,886 | 340 kbps |

四份输出均 30/30 帧、1280×720，码率均 ≤8 Mbps。四宫格 `target/t19_contact.png` 中三行文字逐字可读。`libsvtav1` 的 `-profile:v high` + `yuv444p` 在本机 ffmpeg 报 `Profile 1 requires 4:4:4 color format`，因此 AV1 4:4:4 用 libaom-av1；这不是协议回退。

协议侧新增 `QualityMode` → `VideoConstraints` 映射：`Lossless/Text` 首选 I444 + 10-bit，失败回 I420 + 8-bit；`negotiate` 单测覆盖 H.264 High444、H.265 RExt、VP9 P1、AV1 High 的 profile/chroma/bit-depth 选择。T19 因此转绿；运行时编码器切档仍由调用方执行。

## 4.4 4K30 硬件 H.264（T8）

软件 libx264 4K30 基线只有 22.1 fps 编码，不能作为实时证据；本机 `h264_amf` 可以 4K30。

```bash
time ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=3840x2160:rate=30 -t 2 \
  -vf format=nv12 -c:v h264_amf -hw_encoding 1 \
  -usage ultralowlatency -quality speed -rc cbr -b:v 20000k \
  -y target/t8_4k_amf.mp4

ffprobe -v error -count_frames -select_streams v:0 \
  -show_entries stream=codec_name,width,height,nb_read_frames \
  -of default=nw=1 target/t8_4k_amf.mp4
```

结果：

```text
real 0m0.521s  (60 帧，约 115 fps 墙钟)
h264 3840x2160 nb_read_frames=60
target/t8_4k_amf.mp4 = 5,292,536 B / 2 s ≈ 21.2 Mbps
解码 60 帧 real 0m0.230s ≈ 260.9 fps
```

`ffprobe` 确认 3840×2160、60/60 帧。T8 因此转绿，边界是离线硬件编解码，不是 4K 实时会话/窗口 present。

## 5. 复现

```bash
cargo test -p opsdesk-codec --offline
cargo run -p opsdesk-bench --offline -- \
  --ffmpeg tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe \
  --codecs h264,h265,vp8,vp9,av1 \
  --frames 120 --width 1920 --height 1080 \
  --fps 60 --bitrate 6000 --source-frames 8 \
  --out-dir target/codec-bench/1080p-cpu
```

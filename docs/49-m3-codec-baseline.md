---
type: verification-record
status: complete
date: 2026-11-16
scope: M3 H.264 + AV1 1080p60 编码基线
related:
  - docs/46-v4-implementation-plan.md
  - docs/48-m2-transport-verification.md
  - crates/opsdesk-media/
---

# M3 编码基线：H.264 + AV1 1080p60 均已跑通

> 结论：在 Windows Media Foundation 上，**H.264 与 AV1 都完成了 1080p60 真实编码**，
> 输出为有效 MP4（`avc1` / `av01`）。这里测的是**编码吞吐**，不是端到端远程桌面帧率。

## 1. MFT 枚举

```text
H264: 5 encoder MFT(s)
  [0] NVIDIA H.264 Encoder MFT
  [1] H264 Encoder MFT
  [2] AMDh264Encoder
  [3] AMDh264Encoder
  [4] Microsoft AVC DX12 Encoder

AV1: 2 encoder MFT(s)
  [0] AMDav1Encoder
  [1] NVIDIA AV1 Encoder MFT
```

工具：`cargo run -p opsdesk-media --bin mft_probe`

## 2. 关键修复：打开硬件转换

`MFCreateSinkWriterFromURL` 默认没有启用硬件 MFT。设置：

```rust
attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
```

之后 AV1 的 `SetInputMediaType` 不再返回 `0xC00D5212`，H.264 也切到硬件编码器（文件从 254 KB 变为 4.0 MB，码率更接近 target）。

## 3. 1080p60 结果

输入：NV12 1920×1080@60，120 帧，移动渐变；输出 MP4。

| 编码 | fps | elapsed | 输出 | sample entry |
|---|---:|---:|---:|---|
| H.264 | **338.0** | 355 ms | 4,001,994 B | `avc1` / `avcC` |
| AV1 | **206.5** | 581 ms | 68,049 B | `av01` |

另一次运行：H.264 258.6 fps / 464 ms；AV1 199.3 fps / 602 ms。数值随机器负载波动，但都远高于 60 fps 编码吞吐。

MP4 校验：

```text
target/m3_h264.mp4  ftyp=4 moov=4000793 mdat=67 avc1=4001182 avcC=4001268
target/m3_av1.mp4   ftyp=4 moov=66866   mdat=67 av01=67255
```

复现：

```powershell
cd D:\dev_ai\opsdesk
cargo run -p opsdesk-media --bin mf_encode
```

## 4. 解码腿（SourceReader）

| 编码 | 解码帧数 | 耗时 | 解码 fps |
|---|---:|---:|---:|
| H.264 | 120 | 139 ms | 863.3 |
| AV1 | 120 | 104 ms | 1153.8 |

命令：`cargo run -p opsdesk-media --bin mf_decode`

注意：这是 **MP4 文件解码**；直连 decoder MFT 仍在 `ProcessInput` 报 `0xC00D36B4`，见 [`docs/50-e2e-1080p60.md`](50-e2e-1080p60.md)。

## 5. 明确边界

已验证：
- H.264/AV1 1080p60 编码吞吐 ≥60 fps。
- MP4 容器与 sample entry 存在，文件非空。
- H.264/AV1 MP4 解码 120 帧成功。

未验证：
- **直连 decoder MFT** 的 sample/type 约定（当前阻塞）。
- 抓屏 → 编码 → QUIC → 解码 → 显示的端到端 60 fps。
- NVENC/AMD MFT 的具体选择与 GPU 占用（SinkWriter 内部选择，未固定）。
- 4:4:4/10-bit/无损，以及 VP8/VP9/H.265。

因此可以写“**M3 编码基线通过**”，不能写“端到端 1080p60 已通过”。

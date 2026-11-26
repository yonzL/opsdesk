# 上游 F 直连协议对照：我们哪里落伍、哪里领先

> **问题**：把新增上游 F（crossdesk）的线上协议与我们的 `aerlyn-wire` 逐面比对，找出我方确实落伍的地方，以及刻意不同、不算落伍的地方。
> **证据基线**：上游 F = `D:/dev_ai/_upstream/crossdesk-mcp`（解压自 crossdesk-mcp.zip），只读，未编译未改动；我方 = `D:/dev_ai/aerlyn/src/*`（v1.1.0，proto_version 400 / ALPN aerlyn/4）+ `crates/opsdesk-service`。全部结论标 [源码]，行号取自本次实读。
> **一句话结论**：线格式密度与可靠性我们仍领先（位图续传、8 平面优先级、片级 NACK、RED 音频）；落伍集中在「版本粒度（整端 ALPN 硬门槛）」「能力/主机画像协商」「隐私屏与分辨率这两个整块功能面」「语义光标」「逐观众订阅」五处。

## 一、总判定

| 面 | 我方 aerlyn-wire | 上游 F | 判定 |
|---|---|---|---|
| 握手/认证 | ed25519 挑战签名 + `resume_ticket`(TTL 300 s) + known_hosts | IP 直连 Argon2id 口令 + 6 位码 + 限流；ID 模式 Ed25519 设备签名 | 平（路线不同） |
| 版本治理 | `proto_version 400` + ALPN 主版本，不一致直接拒连 | 子系统各自版本（preview v1/v2、`file_clipboard_version`）+ 可选字段 + `supports_*` 功能位；`RemoteAction` 本身不带版本 | 负 |
| 能力协商 | 只有 6 个编解码位 | `HostInfo` 10 个功能位 + 平台/版本/显示器表 | 负 |
| 显示与分辨率 | 只有当前几何（`DisplayInfo`） | 当前 + `modes`≤256 + `display_key` + 改分辨率请求/应答 + 按屏持久化 | 负 |
| 输入 | 7 类事件 + `InputBatch`≤16 + `InputStatus` 回传 | 鼠标/键盘 + 全量按键快照(seq, ≤32) | 胜（批量与注入回执是上游没有的） |
| 光标 | 位图（BGRA/PNG/mask，≤1 MiB） | 29 个语义形状 + 渲染模式 + 隐藏原因 + 视觉偏移 | 负（我们全、他们语义） |
| 视频协商 | 编码列表/chroma/位深/scale/质量模式/自适应 | quality 0-2 + 30/60 fps + 三选偏好 | 胜 |
| 隐私屏/阻断输入 | 只有 `ControlOwner` + `InputConfig` 开关 | 完整状态机 + overlay + revision + 本地解锁 | 负（整块缺失） |
| 平面调度 | 8 平面 + `PlanePriorities` + backlog 自适应 | 24 通道 + ICE/SRTP 优先级 | 胜 |
| 文件 | 4 MiB 块 + 位图续传 + SHA-256 + credit 窗口 | 31 B packed 头 + offset + ack，无块位图 | 胜 |
| 剪贴板 | 16 MiB 单条 / 64 MiB 总量 / 256 KiB 分块 | 128 KiB 单条，另有浏览器专用 16 B 头协议 | 胜（但缺 web 那条极简通道） |
| 音频 | 抖动缓冲 + RED 冗余 | 仅有音频开关布尔 | 胜 |
| 多观众 | 静态 `ViewerConfig`，无 wire 订阅消息 | `PreviewSubscription`（逐 peer fps/质量/分辨率/码率预算） | 负 |
| 传输 | QUIC + TLS 1.3，纯 LAN 直连 | MiniRTC/WebRTC（ICE/TURN/DTLS/SRTP）+ WebSocket | 平（场景不同；浏览器/移动端入口我们被堵住） |

## 一·五、契约面逐项对照：`libs/wire` 的 10 个头与 aerlyn 的 8 个平面

上游 F 的 `libs/wire` 是「桌面端与 iOS Bridge 共用的静态契约」：10 个头 + 3 个 .cpp（`app_version`、`file_transfer`、`remote_action`），只做常量、JSON 编解码、线格式与纯函数；不持有 socket、不定义握手、不做加密、不调度平面，传输交给 MiniRTC/WebRTC 与 WSS。aerlyn-wire 是完整协议库：传输抽象、握手、恢复、分帧、编码协商、QoS 都在库内。**两者层次不同**，逐项判胜负只在同一件事上比细节；下面按用户点名的五块契约展开，证据均取自两边源码。

### 1.5.1 数据流名与通道映射

| 用途 | 上游 F 的 stream 名 | 我方通道 | 差异 |
|---|---|---|---|
| 控制 | `control_data`（网页端别名 `data-stream`） | ch0，`[u32 len][JSON]` | 上游每条控制消息一个 DataChannel 消息；我方多流时另加 1 B channel 号 |
| 鼠标 | `mouse` | ch1 input | 上游每事件一条 JSON；我方 `INPUT_BATCH` ≤16 事件/帧，带 seq |
| 键盘 | `keyboard` | ch1 input | 上游另有 `keyboard_state` 全量快照（≤32 键） |
| 视频 | `Display1`…`DisplayN` | ch2 video，36 B 头 | 上游按屏各开一条视频流；我方用 `display:u8` 在头里选屏 |
| 音频 | `control_audio` | ch5 audio | 上游音频轨由 WebRTC 承载，这条流只走音频控制 |
| 文件 | `file` / `file_feedback` | ch3 file | 上游数据与 ACK 分两条流；我方 ACK 是同一平面内的独立消息 |
| 剪贴板 | `clipboard` / `clipboard_files` | ch7 clipboard | 上游文本与文件剪贴板分成两条流 |
| 网页剪贴板 | `web-clipboard` | 无对应 | 16 B 头的独立极简协议（见 G8） |
| 通用数据 | `data` | 无对应 | 上游旧版/网页通用数据流 |
| 反馈 | 无 | ch6 feedback | 我方 `FrameAck` / `NetReport` / `SliceNack` |

判定：上游用「一条命名流一个用途」把调度交给 SCTP，接收端按名字路由；我方用 8 个平面号 + 单流/多流两种承载，路由在帧头，好处是统一优先级与恢复，代价是浏览器/移动端桥接要自己实现分帧。上游的命名流对 iOS Bridge 更直接：`CrossDeskRTCBridge.mm` 就是按这些名字加流、按名字回调。

### 1.5.2 显示流 ID 与显示身份

上游 `display_stream_id.h`：`MakeDisplayStreamId(index)` = `Display` + (index+1)；`ResolveDisplayStreamId(reported,count,preferred=-1,previous={})` 的候选顺序是 reported → preferred → previous → 只有单屏时 `Display1` → 空串；注释明确这是 MiniRTC 的线面逻辑标识，独立于平台显示句柄与用户可见名。`display_resolution.h` 另有 `display_key`（不透明原生身份，专防热拔插后按 index 改错屏）与 `DisplayResolutionPreference{display_key,resolution}` 持久化。

我方：`control.rs` 的 `DisplayInfo{id:u8,x,y,w,h,scale,primary,name}` + `DisplayList`/`DisplayChanged` 全量；视频与输入按 `display:u8` 索引。没有独立的「流 ID」概念，也没有 `display_key` 与 `modes` 列表。

差距：上游把「线面 ID」「原生身份」「用户可见名」拆成三件事；我方 `id` 同时承担三种角色，热拔插后只能靠 `DisplayChanged` 重排，客户端缓存旧 id 就会指错屏。这条与 G4 是同一个坑的两半：G4 缺改分辨率，这里缺稳定身份。

### 1.5.3 文件传输线格式

| 字段 | 上游 F（`#pragma pack(1)`） | 我方（ch3 平面） |
|---|---|---|
| 块头 | `FileChunkHeader` 31 B：magic u32(`JNTM`) / file_id u32 / offset u64 / total_size u64 / chunk_size u32 / name_len u16 / flags u8 | `FILE_CHUNK` 8 B offset u64 + 块数据 |
| 块大小 | 固定 64 KiB（`kFileChunkSize`） | 默认 1 MiB，最大 4 MiB |
| 块标志 | first=0x01 / last=0x02 / cancel=0x04；取消包只有 31 B 头 | 无块级标志；取消是控制面 `FileCancel`，结束是 `FileEnd{sha256}` |
| 文件名 | 只在首块，`name_len` ≤65535 | 走控制面 `FileOffer.path`，不占块头 |
| ACK | `FileTransferAck` 28 B：magic(`JNTC`) / file_id / acked_offset u64 / total_size u64 / flags u32；逐块回，走 `file_feedback` | `FILE_ACK` 10 B：received_upto u64 + credit u16；credit 由接收方声明 |
| 并发标识 | `file_id`，只区分并发文件，不区分任务类型 | 控制面 task_id + 方向（offer/accept） |
| 完整性 | 无块哈希、无整文件哈希，只有 SCTP 的 CRC32 | 块级可选 SHA-256 + `FileEnd` 全文件 SHA-256 |
| 续传 | 无位图、无 resume hint；断线只能重传 | 块位图 ≤1024 B + `FileResumeHint` + `FileAck.received_upto` |
| 压缩 | 无 | `FILE_CHUNK_ZSTD`，压后 ≥90% 时回退未压缩 |

判定：上游把「最小可用」压到 31 B，靠 SCTP 可靠有序 + 逐块 ACK；我方把「一批机器分发大文件」做成 credit + 位图 + 哈希 + zstd。上游的 `file_id` 只是并发槽位，任务语义（上传/下载/浏览/重命名）全在控制面 JSON 里；我方把路径与任务放进 `FileOffer`，块平面只认 offset。两种都能跑，但上游的逐块 ACK 在 64 KiB 块 + 千兆 LAN 上大约是每 0.5 ms 一个 ACK，SYSTEM 服务宿主还要额外转发，量级上不划算。

### 1.5.4 控制消息

上游：`RemoteAction{type: ControlType, union{...}, std::string text, vector<DisplayResolutionInfo>, ...}`，`to_json` 产出 `{"type":<int>, "<子对象>":{...}}`；17 种 `ControlType`（invalid=-1、mouse=0 … display_resolution_status=16）；未知/非法 type 不序列化，接收端忽略未知 type。没有统一 req_id：`video_settings` / `display_resolution` / `privacy` 各自带 request_id，mouse/keyboard 不带。`host_infomation` 就是上游原文的拼写，同时承担主机画像与能力广告。

我方：53 条控制消息，JSON `type` 是字符串，serde tagged union；多数请求带 `req_id`；未知 type 保留 `Unknown{type_name, raw}` 交上层裁决。

判定：上游的「数值枚举 + 子对象」紧凑，扩展要改枚举；我方的字符串 type 更耐演化，Unknown raw 还能把新消息转交上层。上游把主机画像塞进一条控制消息，我方分散在 `SessionInfo`/`HostStats`/`caps` 三处——这正是 G2 要补的。

### 1.5.5 鼠标指针类型

上游的「指针类型」是 OS 光标语义：`MouseFlag` 9 值（move/left_down/left_up/right_down/right_up/middle_down/middle_up/wheel_vertical/wheel_horizontal）+ `RemoteCursorShape` 29 值（注释称对齐 Slint `MouseCursor`）+ `CursorRenderMode` 5 值 + `CursorHiddenReason` 6 值；坐标是 0..1 归一化 float，另有 `s` 字段；`CursorState` 带 `position_valid`、`visual_offset_x/y`、`display_id`、`position_update`、`seq`。

我方：`MouseButton` 事件（bit0 down + button + x/y i32）、`Wheel{delta,pan,x,y}`；光标是 `CursorShape`（BGRA8/PNG/mask 位图 + 热点）+ `CursorPos{x,y,shape_id,generation,visible}`。没有语义形状枚举、render_mode、hidden_reason、视觉偏移。

判定：上游用「29 个内置形状 + 渲染模式」换小带宽与 OS 一致的外观，代价是自定义光标只能退化；我方传位图，保真但贵。两者不是同一层：上游的 shape 更像「让客户端画系统光标」，我方的 bitmap 是「把被控端光标原样搬过去」。上游多出来的 `render_mode`/`hidden_reason`/`visual_offset` 与位图方案正交，可以直接补进 `CursorPos`（G5）。

### 1.5.6 其余头文件（已在前几节展开的不再重复）

- `web_clipboard_protocol.h`：16 B 头（kind/id/total/offset 四个 LE u32）+ 16 KiB 块 + 严格 UTF-8 + HELLO/READY/ACK，见 G8。
- `preview_subscription.h`：见 G6。
- `display_resolution.h` / `display_resolution_preferences.h`：见 G4。
- `app_version.h`：应用更新协议（`VersionInfo`/`IsNewerVersion`/`CheckPlatformAppUpdate`），不是线协议；上游把它放进 wire 库，说明其「共享契约」边界包含客户端更新。我方没有对应物，也不该有：分发走运维，更新不进线协议。
- 三个 .cpp 只实现这三个头：`remote_action.cpp`（JSON）、`file_transfer.cpp`（首块/末块判定与 ACK 组包）、`app_version.cpp`（版本比较与平台下载地址）；其余 7 个头是纯头文件。

### 1.5.7 契约的可测试性

上游 `libs/wire/tests/wire_test.cpp`（15,310 B）把 ControlType 数值、29 个光标形状、31/28 B 结构体大小、JSON 往返、截断/越界拒绝、stream 名与 `Display1` 解析全部写成断言；布局靠 `static_assert` 锁死。我方对应的是单测 + `tests/spec_consistency.rs` 用 `include_str!` 锁文档与 `src/control.rs`/`src/message.rs` 的注册表一致性。两边都把「常量漂移」当一等 bug，判平。差别在上游的测试和头文件在同一个静态库里，改线格式当场编译失败；我方的文档一致性测试是另一层保险。

## 二、真落伍（建议进待办）

### G1 版本治理是全有或全无——分发场景的硬伤

- 上游 F 的做法：没有统一的线协议版本号。`RemoteAction` 的 17 种控制消息靠 JSON 可选字段与「未知 type 忽略」向前兼容，功能可用性靠 `HostInfo` 的 10 个 `supports_*` 位与 `app_version` 判断；只有两个子系统各自带版本号——`web_clipboard_protocol.h` 的 `kVersion=1`、`preview_subscription.h` 的 `version` 1|2（v1 不带宽高），另有 `HostInfo.file_clipboard_version`。新端因此能按功能或子系统降级，不必整端同版本。
- 我方：`handshake.rs:82` 只有 `ALPN_MAJOR=4` 一个整数，`docs/architecture/README.md:38` 写明一端新一端旧、直接拒连。
- 后果：现场 50 台机器版本一不齐就得整批升级；我们的核心场景恰恰是往一批机器推文件。
- 建议：保留 ALPN 主版本硬拒，但把 `proto_version` 改成 (major, minor) 且 minor 只影响能力位；或对 `ext` 容器加消息级修订号，让 VideoConfig/FileOffer/ClipOffer 各自声明支持的修订。

### G2 没有功能能力位与主机画像

- 上游 F `remote_action.h` `HostInfo`：`host_name[64]`、`app_version[64]`、`HostPlatform`(7 值)、显示器列表与四边坐标、10 个 `supports_*`（privacy_screen / video_settings / video_codec_status / text_input / preview / resolution / fps15 / bandwidth / file_browser / file_clipboard）+ `file_clipboard_version`。
- 我方：`caps.rs:9-19` 只有 `VIDEO_H264` 到 `RAW` 共 6 个编解码位；`control.rs:590` `SessionInfo` 只有 `session_id/share/control_owner/client_name`；`control.rs:396` `HostStats` 只有 fps/码率/耗时/丢帧/`codec`。
- 后果：客户端无法在协商前知道这台支持不支持隐私屏/改分辨率/文本注入，只能试错；`codec` 回的是编码类型而不是实现名，排障时分不清是 MF 还是 ffmpeg（上游 F `VideoCodecStatus.encoder[128]` 直接给名字）。
- 建议：`Hello/Welcome` 加 `host_name/app_version/platform`；`caps` 增设功能位区（`CAP_PRIVACY`、`CAP_DISPLAY_MODES`、`CAP_TEXT_INPUT`、`CAP_PREVIEW`）；`HostStats` 加 `encoder: String`。

### G3 隐私屏 / 阻断本地输入整块缺失

- 上游 F：`PrivacyState{unsupported,off,starting,on,stopping,failed}`、`PrivacyCommand{flag:query|enable|disable|lock, block_local_input}`、`PrivacyStatus{state,supported,input_block_supported,overlay_active,input_blocked,remote_paused,revision,reason[256],local_unlock_revision}`。
- 我方：只有 `ControlOwner{owner,since_ms}` 与 `InputConfig{enabled,keyboard,mouse,touch}`。
- 差距不在能不能关输入，而在：开始/停止是异步过渡态（我们只有布尔）、overlay 是否真的盖住了（失败可见性）、revision 竞态（本地解锁 vs 新请求谁先到）、reason 给人类看。
- 建议：先补 `caps::PRIVACY` 位 + `PrivacyRequest{req_id,action,block_local_input}` / `PrivacyStatus{req_id,state,revision,reason}` 两个消息；overlay 与本地解锁放宿主侧实现（我方 HostBackend 已有输入阻断能力面）。

### G4 显示只有现在多大，不能改

- 上游 F：`DisplayResolutionInfo{display_id, display_key, current, modes<=256}`、`DisplayResolutionChange{...,request_id,accepted}`、`DisplayResolutionPreference{display_key,resolution}` 持久化；`display_key` 是不透明原生身份，专防热拔插后按 index 改错屏。
- 我方：`control.rs:58` `DisplayInfo{id,x,y,w,h,scale,primary,name}` + `DisplayList`/`DisplayChanged`。
- 后果：运维改分辨率必须人跑到机器前；热拔插时我们只有 `id:u8` 与 `name`，索引漂移风险与上游 F 修掉的是同一个坑。
- 建议：`DisplayInfo` 增 `key: String` 与 `modes: Vec<Resolution>`（可协商关闭，防超大列表）；新增 `DisplayModeRequest{display_key,resolution,req_id}` / `DisplayModeChanged{req_id,accepted,current}`。

### G5 光标只有位图，没有语义

- 上游 F：`RemoteCursorShape` 29 个枚举（刻意对齐 Slint `MouseCursor`，传语义不传句柄）、`CursorRenderMode{legacy,separate,embedded,hidden,unknown}`、`CursorHiddenReason{system_hidden,system_suppressed,no_pointing_device,sampling_failed,secure_desktop_pending}`、`visual_offset_x/y`。
- 我方：`payload.rs:58` `CursorShape{header,data}`；`plane.rs:182` `CursorShapeHeader{cursor_id,generation,hx,hy,width,height,format}`，format 0=BGRA8/1=PNG/2=mask，上限 1 MiB、1024 px；`data.rs:264` `CursorPos{x,y,shape_id,generation,visible}`。
- 差距：我们没有系统把光标藏了、别画这个表达（`visible=false` 混在位置里，语义不够）；没有这个位置是光标热点还是视觉偏移的分离；位图在 macOS 主题光标 + 动态缩放时要么糊要么贵。
- 建议：`CursorPos` 拆出 `render_mode` 与 `hidden_reason`；加 `CursorShape::Semantic(u16)`（对齐 CSS/Slint 命名，复用上游 F 那 29 个值），位图作为 fallback 保留。

### G6 多观众只能由被控端静态决定

- 上游 F：`PreviewSubscription{request_id, fps(0 暂停/1,8/15/60), quality, frame_rate, preference, audio, width, height(version2 物理像素), version, max_bitrate_bps}`，JSON `type="deskhub_preview"`；`max_bitrate_bps` 是该 peer 的视频总预算，0 = 交还拥塞控制。
- 我方：`crates/opsdesk-service/src/viewers.rs:20` `ViewerConfig{id,active,paused,max_fps,max_kbps,width,height,codec,window_bytes}`，注释 Static per-viewer subscription；`BACKGROUND_MAX_FPS=10`。
- 后果：监视端想我这路降到 8 fps、720p 只能改被控端配置；多观众共享一条下行时没有逐观众预算语义（我们只有全局 `max_kbps`）。
- 建议：新增 `PreviewConfig{req_id, display, fps, quality, max_kbps, w, h, audio}` / `PreviewStatus{req_id, accepted}`，被控端按观众独立调度；这与 `ViewerConfig` 一一对应，改动面小。

### G7 文本注入单事件 255 B，且没有声明上限

- 我方：`data.rs:124` 编码 `text.len().min(255)`，`data.rs:158-161` 解码严格 UTF-8；没有公开常量说明上限 255。
- 上游 F：`kMaxTextInputBytes = 16*1024`，且 `RemoteAction.text` 用 `std::string` 独立于 POD union。
- 后果：长段粘贴/中文长句走 `Text` 会被静默截断；调用方无从得知。
- 建议：`MAX_INPUT_TEXT = 255` 提为公开常量并在文档写明超长请分片或走剪贴板；或把上限提到 4 KiB（QUIC 上只是头开销）。

### G8 浏览器/移动端入口被自己的传输选型堵住

- 上游 F：数据面是 MiniRTC/WebRTC + WebSocket；`libs/wire` 被桌面端与 iOS Bridge 静态库同时依赖；另有 `web_clipboard_protocol.h` 让网页端只靠 16 B 头（kind/request/total/offset 四个 LE u32）参与剪贴板。
- 我方：QUIC 为主、可降级到裸 TCP+TLS，浏览器两种都接不了（要自建网关）。
- 判定：LAN 工控场景不需要为此改传输；但如果将来要手机上看一眼，缺口是真实的。最小成本是先抄上游 F 的 web 剪贴板极简协议（`kStream="web-clipboard"`、`kHeaderBytes=16`、`kChunkBytes=16*1024`、严格 UTF-8 校验），而不是换数据面。

## 三、刻意不同，不算落伍

| # | 上游 F 做法 | 我方做法与理由 |
|---|---|---|
| D1 | IP 直连用 6 位 ASCII 口令 + Argon2id(m=19456,t=2,p=1)，900 s 限流窗口（20 来源·5 目标） | 我们是 ed25519 公钥绑角色，无口令（设计原则没有账号系统）。代价是临时给同事看一眼没有入口——这是产品取舍，不是协议落伍 |
| D2 | 鼠标坐标 float 归一化 | 我们 `Move{x:i32,y:i32}` 物理像素，`lessons-input-clipboard-file.md` I10 已论证禁归一化 |
| D3 | 通道准入硬上限 24 通道 / 未认证 16 / 并发准入 8 | 我们 8 平面固定 + u32 长度前缀，DoS 面靠服务端实现约束。建议把上限写进 wire 文档，别只留在代码里 |
| D4 | 控制面 JSON（nlohmann） | 我们也是 JSON（serde tagged），同级；但我们对未知 type 保留 raw（`Unknown{type_name, raw}`），比上游 F 更耐演化 |
| D5 | 文件块 31 B packed 头 + static_assert 锁布局 | 我们是平面二进制 + 块位图 + SHA-256 + credit 窗口；两者都用编译期断言思路，我们功能更强 |

## 四、我们明确领先的地方（对照时别改掉）

1. **文件续传**：`transfer.rs:17-18` `MAX_FILE_BLOCKS=8192` + 位图（`FileBitmap/FileSendWindow/FileRecvWindow/FileSparse`）+ `FileAck{received_upto, credit}`。上游 F 只有 `FileTransferAck{acked_offset}`，无块级选择重传。
2. **平面优先级**：`control.rs:436` `DEFAULT_PLANE_PRIORITIES=[100,90,50,10,60,40,30,20]` + 按 backlog 自适应；上游 F 靠 WebRTC 传输层，无应用层平面权重。
3. **片级恢复**：`plane.rs` `SliceNack`、`RequestKeyframe`、`VideoAdjusted` 加 6 种 `AdjustReason`（含 `EncoderInit/DecoderError/CodecFallback`）；上游 F 只有 `VideoCodecStatus` 一个编码器名字。
4. **输入回执**：`InputStatus{seq,code,injected,failed}`；上游 F 的 `RemoteAction` 是一股脑单向投递。
5. **音频**：`audio.rs` 抖动缓冲 + RED 冗余；上游 F 只有 `audio_capture` 一个 ControlType。
6. **剪贴板容量**：我方 16 MiB/条、64 MiB/总量、256 KiB 分块带窗口；上游 F 128 KiB 无分块（`kMaxClipboardBytes=128*1024`）。
7. **未知消息保真**：`Unknown{type_name, raw}` 交上层裁决，而不是丢弃或报错。

## 五、建议顺序

- **P0（本轮就该做）**：G1 版本粒度（它决定了现场能不能混版本部署）、G2 能力位 + `encoder` 名（几乎零成本，只是加字段）。
- **P1（下一阶段功能面）**：G3 隐私屏、G4 改分辨率——这两块是运维到不了现场的核心诉求，也是我们目前完全没有的腿。
- **P2（体验/生态）**：G5 语义光标、G6 逐观众订阅、G7 文本上限、G8 仅补 web 剪贴板极简协议。

## 五·五、值得学的做法（按成本/收益排序）

判据两条：能不能在 `aerlyn/src` 现有结构里低成本落地；落地后是否直接解掉 §二 的某条。上游 F 的设计前提与我们不同（WebRTC 传输、契约即头文件），所以只取做法，不取选型。

| # | 学什么 | 上游做法 | 落到我们哪 | 成本 | 收益 |
|---|---|---|---|---|---|
| L1 | 能力位从「编解码」扩到「功能面」 | `HostInfo` 10 个 `supports_*` + `app_version` + 平台/显示器表，未知位无害 | `src/caps.rs` 已有注册表与「未知位必须保留」的规则，但只有 6 个视频位（bit 12–16、34）；扩到 privacy / text_input / file_browser / preview / resolution / fps15 / bandwidth，host 画像另起一条控制消息而不是塞 caps | 低 | 直接解 G2，缓解 G1 |
| L2 | 未知消息转给上层，不要悄悄丢掉 | 未知 `ControlType` 忽略，但保留原始 JSON 由上层裁决 | `src/machine.rs:252` 现在对 `Unknown` 直接 `return Ok(Vec::new())`；`message.rs` 的 `Unknown{raw}` 本来留着，改成原样交给 opsdesk-service | 极低 | 向前兼容从「不崩」升到「可协商」 |
| L3 | 稳定显示身份 | `display_key` 是不透明原生身份，独立于 `reported` 索引与可见名 | `src/control.rs:58` 的 `DisplayInfo{id:u8,…}` 补 `key:u64`（EDID/设备路径哈希），`id` 只当本次会话索引 | 低 | 解热拔插串屏；G4 的前置 |
| L4 | 语义光标三件套 | 29 形状 + `render_mode` + `hidden_reason` + `visual_offset` | `src/data.rs:264` 的 `CursorPos` 扩字段，位图 `CursorShape` 保留为 fallback；29 值与 Slint 对齐，表可直接借 | 中 | G5，顺带省带宽（32×32 BGRA 一帧 4 KiB → 1 B） |
| L5 | 线格式用字节快照锁死 | `static_assert` 锁结构大小 + `wire_test.cpp` 锁数值枚举 | 我方只有 `tests/spec_consistency.rs` 锁文档；补每结构体 golden bytes + `const` 长度断言 | 低 | 防常量漂移，比上游更省（Rust 有编译期断言） |
| L6 | 隐私屏按「带 revision 的状态机」建模 | `PrivacyState{state, overlay, revision, reason, local_unlock}` | 新增 `PrivacyState` 控制消息，单调 revision + 本地解锁；不要做成事件流 | 中 | G3，需产品先定语义 |
| L7 | 逐 peer 订阅进线协议 | `PreviewSubscription` 带 fps/质量/分辨率/码率预算，按 version 1\|2 演进 | `ViewerConfig` 现在是 host 侧静态配置（`crates/opsdesk-service/src/viewers.rs`）；下沉为 wire 消息，viewer 可请求、host 可回绝 | 中 | G6 |

### 结构性的一条：把「可绑定面」和「实现面」切开

`libs/wire` 的 10 个头能在 `CrossDeskRTCBridge.mm` 里直接 `#include`，因为它只有常量、JSON、纯函数和线格式。我们的 `aerlyn/src` 同样不碰 socket 与 OS 头（README 说得没错），但它是**带状态机的完整协议库**：Swift/Kotlin/JS 要绑定就得吞下整个状态机与 Rust 工具链。如果要 G8 的移动/浏览器入口，值得抽一个 `aerlyn-contract` 子 crate：常量表、JSON schema、纯函数（`MakeDisplayStreamId` 那类）、无 tokio、无状态机，配 C ABI 或 UniFFI。这不是抄选型，是学它把「可绑定面」单独切出来——这也是上游能同时喂桌面端和 iOS Bridge 的真正原因。

### 不要学的四样

- **WebRTC/MiniRTC 传输选型**：我们走 QUIC 直连，别为浏览器把整个栈翻掉；浏览器缺口用网关或契约子 crate 补。
- **把 `app_version` 放进 wire 库**：客户端更新是产品面，不是线协议。
- **64 KiB 固定块 + 无哈希 + 无语义 `file_id`**：那是「最小可用」，我们的批量分发需要位图、哈希与 credit。
- **整端不设版本号**：我们仍需要 `proto_version` 做线格式演进；要学的是「按子系统细分版本」，不是「取消版本」。

## 六、没覆盖到的

- 上游 F `apps/android`、`apps/desktop`（Slint）的调用侧未读——本对照只看 `libs/wire` 契约与 `docs/connection-architecture.md`。
- 未做线路字节实测（上游 F 无构建产物）；我方数字沿用 `docs/archive/55-aerlyn-wire-vs-upstream-direct-connect.md` 的既有实测口径。
- 上游 F 的 TURN/ICE 打洞成功率和我们 QUIC 直连的稳定性没有可比数据（场景不同）。

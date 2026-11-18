# 上游考古 · 输入 / 剪贴板 / 文件（评审 v2 用）

> **覆盖**：键盘编码（vk/scancode/unicode/AltGr/死键/IME）、鼠标坐标与相对移动、注入结果语义、事件批量与时序、剪贴板格式与回环、文件块与续传、目录分页、心跳与文件块共用通道。
> **规模**：已确认 **25 条** + 需真机 **5 条**；覆盖 18 个文件。
> **只读边界**：未编译、未修改任何上游或 opsdesk 文件。路径缩写与版本见 [transport-and-session.md](transport-and-session.md#证据基线与路径缩写)。

---

## 一、已确认（25 条）

| # | 坑（现象） | 源码真相 | 证据（文件:行） | 新项目采纳 |
|---|---|---|---|---|
| I01 | 键盘要四种编码并存 | `KeyEvent` 同时有 `chr`(scancode/keycode)、`unicode`、`seq`(字符串)、`win2win_hotkey`，外加 `mode`+`modifiers` | `rs/libs/base/protos/message.proto:298-315`；`rs/src/keyboard.rs:1018-1034` | `Key{vk:u16, scan:u32, chr:u32, mode:u8, mods:u16, down:bool}` |
| I02 | AltGr 会多送一个假 Ctrl | 按下 AltGr 时系统先发一个带 bit9 特殊 scancode 的 `VK_LCONTROL`，RustDesk 直接丢弃并置 `IS_ALT_GR`；Translate 模式遇 AltGr 整段 return | `rs/src/keyboard.rs:1121-1130`、`:1551-1554` | `mods` 位图加 `MOD_ALTGR=0x0040`；规定 `KeyText` 后必须跟 `Key{vk:0xE38,down}` 复位 |
| I03 | 死键必须有端上状态机 | Translate 模式遇 `is_dead` 直接 return（状态留客户端）；TightVNC 另建 `m_doubleDeadCatched` + 12 个死键字符表 | `rs/src/keyboard.rs:1525-1536`；`tvnc/rfb/RfbKeySym.cpp:131-151`、`:218-226` | `KeyText` 增 `dead:bool`；或规定 `seq:String` 一次性提交组合结果 |
| I04 | scancode 跨平台要四套映射 | Windows 端过滤 `>255 && 高字!=0xE0`；macOS/Linux/Android 各一套；ISO 布局单独分支 | `rs/src/keyboard.rs:1364-1379` | `scan` 定义为 USB HID usage code（跨平台唯一），`vk` 降级为提示字段 |
| I05 | 只有码点表达不了组合键 | `win2win_hotkey` = 高 16 位 vk + 低 16 位 unicode，专给"热键+字符"；`try_fill_unicode` 只在按下时补 | `rs/src/keyboard.rs:1449-1476`、`:1565-1567` | 写死分工：`Key{vk}` 走组合键，`KeyText` 仅"纯文本注入" |
| I06 | 上游输入不带时间戳/序号 | `MouseEvent{mask,x,y,modifiers}`、`KeyEvent` 均无 ts/seq；RDP 唯一时间戳是独立 `TS_FP_QOETIMESTAMP_EVENT` | `rs/libs/base/protos/message.proto:197-202`、`:298-315`；`frdp/libfreerdp/core/fastpath.c:818-847` | `InputEvent` 外层加 `seq:u32` + `ts_us:u64`（诊断/延迟测量用），服务端单调丢旧 seq |
| I07 | 输入投递即返回，注入结果不回传 | `tx_input` 是 **unbounded** `std_mpsc::channel()`，`send(...).ok()` 忽略失败；单线程 `handle_input` 消费 | `rs/src/server/connection.rs:410`、`:557`、`:713`、`:1254-1289`、`:2462-2471` | `Input` 答复改 `Accepted{}`；新增 `InputStatus{seq,code}`（0 已注入 / 1 已受理未验证 / 2 拒绝） |
| I08 | 注入失败只落日志 | 所有 `mouse_down/key_down` 都包 `allow_err!`；只有 block-input 有专用失败通知 | `rs/src/server/input_service.rs:1377-1392`；`rs/src/server/connection.rs:1291-1313` | 新增错误码 `26 InjectFailed`；`Denied` 只留给角色/权限 |
| I09 | RDP 每 PDU 打包 ≤15 个输入事件 | `if (iNumEvents > 15) goto fail`，注释引 MS-RDPBCGR 2.2.8.1.2 | `frdp/libfreerdp/core/fastpath.c:1130-1136` | channel 1 允许 `InputBatch{evs,n}`，上限 15；或改二进制 `[u8 kind][payload]` |
| I10 | 坐标是"相对桌面"的 16 位，不是归一化 | RDP `pMouseEvent(flags,UINT16 x,UINT16 y)`；RFB `UINT8 mask + UINT16 x + UINT16 y` | `frdp/include/freerdp/input.h:80`；`tvnc/viewer-core/RfbPointerEventClientMessage.h:41-43` | `MouseMove{x:i32,y:i32,disp:u8}`，明确"相对 disp 的物理像素"，禁归一化 |
| I11 | 相对移动是独立事件类型 | `MOUSE_TYPE_MOVE_RELATIVE=5`，服务端 `mouse_move_relative(dx,dy)` 并 clamp ±10000；RDP 有 `RelMouseEvent` | `rs/src/common.rs:73-80`；`rs/src/server/input_service.rs:1347-1376`；`frdp/include/freerdp/input.h:81` | 新增 `MouseMoveRel{dx,dy}`，clamp ±10000 |
| I12 | 服务端会反向回传真实光标位置 | `new_pos()` 每 **33 ms** 上报 `CursorPosition{x,y}`，并排除 300 ms 内刚发过输入的那条连接 | `rs/src/server/input_service.rs:336-340`、`:356-393` | 新增 H→M `CursorPos{x,y}`（30 Hz），`caps::CURSOR_POS` |
| I13 | DPI/合成器会改写坐标 | macOS `retina.on_mouse_event(&mut me, display_idx)`；Wayland uinput 按当前布局 `remap_wayland_uinput_coord` | `rs/src/server/connection.rs:3216-3217`；`rs/src/server/input_service.rs:1321-1333` | `Displays` 带 `scale` 与 `x,y,w,h`，客户端用它换算 |
| I14 | 剪贴板是 7 种格式的集合 | `ClipboardFormat{Text,Rtf,Html,ImageRgba,ImagePng,ImageSvg,Special}`；`MultiClipboards{repeated Clipboard}` 一次带多格式 | `rs/libs/base/protos/message.proto:338-358`；`rs/src/clipboard.rs:61-71` | `SetClipboard{items:Vec<ClipItem>}`，`ClipItem{format:u8,data:Vec<u8>}`；`Text=0/Rtf=1/Html=2/Png=22/Files=64` |
| I15 | 剪贴板能力要按平台/版本降级 | 对端 <1.3.0、iOS、Android <1.3.3 时 `is_support_multi_clipboard=false`，退化成"只发第一条 Text" | `rs/src/clipboard.rs:543-556`、`:582-595` | caps 拆成 `CLIPBOARD_TEXT=4`、`CLIPBOARD_RICH=13`、`CLIPBOARD_FILES=14` |
| I16 | 双向剪贴板靠"单槽 + owner 标记"防回环 | TightVNC 只存 `m_storedClip` + `m_hasNewClip` 布尔；RustDesk 在内容里塞私有 owner 格式标记 | `tvnc/rfb-sconn/ClipboardExchange.cpp:115-121`、`:139-167`；`rs/src/clipboard.rs:283-289` | `SetClipboard` 加 `seq:u32` + `owner:u8`（1=master/2=host），收到自己 owner 丢弃 |
| I17 | 剪贴板长度不设上限，只读角色也要 drain | 读 `length` 后直接分配，仅防 `size_t` 溢出；`m_viewOnly` 时**读完全部再丢弃** | `tvnc/rfb-sconn/ClipboardExchange.cpp:84-98` | 写死 `>1 MiB` 回 `Error{code=27 ClipboardTooLarge}`，不静默截断（v2 现在是截断） |
| I18 | 文件复制是独立 PDU 族 | `Cliprdr` 12 种 PDU：`FormatList`/`FormatDataRequest`/`FileContentsRequest(stream_id,list_index,position,cbRequested)`/`TryEmpty` | `rs/libs/base/protos/message.proto:519-585`；`frdp/include/freerdp/channels/cliprdr.h:186-207` | 二期加 `ClipboardFormat::Files` + `FileList{files:[{name,size}]}` + 按需 `FileRange` 拉取 |
| I19 | 文件剪贴板有独立功能开关 | `ClipboardFeatureMask` 不含 `CLIPRDR_FLAG_LOCAL_TO_REMOTE_FILES` 时直接 `send_error_response` | `frdp/channels/cliprdr/client/cliprdr_main.c:317-323` | 与 I15 同：text/rich/files 三个独立位 |
| I20 | 文件块只带块号，不带 offset | `FileTransferBlock{id,file_num,data,compressed,blk_id}` **无 offset**；确认用 `FileTransferSendConfirmRequest{skip / offset_blk}` 累积 | `rs/libs/base/protos/message.proto:452-458`、`:479-486` | 保留 offset（比上游强），但失配时回 `ResumeHint{resume_offset}`，不许断任务 |
| I21 | 续传靠块级 digest，不靠整文件 sha | `FileTransferDigest{file_num,last_modified,file_size,transferred_size,is_resume,is_identical}`，注释写明 `.digest` 与判定顺序 | `rs/libs/base/protos/message.proto:438-450` | `.meta` 增 `block_size=1048576` + `block_sha:Vec<[u8;16]>`（每块 16 B） |
| I22 | `PutChunk` 走 channel 0 是 JSON **数字数组** | `PutChunk{offset:u64,data:Vec<u8>}` + `serde_json::to_vec`，无 `serde_bytes`/base64 → 每个字节变十进制数字+逗号。本机实测 64 KiB 块：混合 233,985 B（3.57×，28.0%）、全 `0xFF` 262,145 B（4.00×）、全 `0x00` 131,073 B（2.00×） | `crates/opsdesk-ui/src/infra/wire.rs:68`、`:121`；`Cargo.toml:20-21`；`docs/39-protocol-spec-v2.md:338` | 文件块**只能**走 channel 3 二进制；channel 0 只留 `PutChunkMeta{offset,len,sha16}` |
| I23 | 编码开销决定吞吐上限 | 64 KiB 块：JSON 路径 234–262 KB 线路（效率 25–28%，混合/最坏）；二进制 ≈64.1 KB（99.9%）。0.8 MB/s 链路：500 MB 单台 **≈37–42 min**（A）/ **10.4 min**（B）；50 台 × 500 MB（25 GB）共用同一条 0.8 MB/s：**≈31 h**（A）/ **8.7 h**（B）。0.5 MB/s 时分别为 60–66 min / 16.7 min / 50 h / 13.9 h | 按 I22 的**实测**膨胀率计算；0.5–0.8 MB/s 取自 `docs/39-protocol-spec-v2.md:38` | `caps::FILE_BULK` 从"二期"提为 **v2 必置位**；块 64 KiB |
| I24 | 大文件会饿死心跳（规格内部矛盾） | channel 0 同时承载 `List/PutChunk/GetClipboard/Ping`；§9 规定"严格请求-响应，一次一个"，§5 又规定"10s 无 Pong → CLOSING"，§10.1 又要求"每 1 MiB 或 8 块回一次 Ok" | `docs/39-protocol-spec-v2.md:74`、`:282`、`:433`、`:459` | `Ping` 独立 `channel 5` 或允许跨请求插队；`PutChunk` 改窗口 8 流水确认 |
| I25 | 目录一次全量返回 | `FileDirectory{id,path,repeated FileEntry}` 一次全给；`ReadAllFiles{id,path}` 单独递归；`FileEntry` 有 `modified_time`/`is_hidden` | `rs/libs/base/protos/message.proto:368-380`、`:397-401` | `List{dir,offset,limit}` → `Listing{entries,next_offset,total}`；`limit` 默认 500、上限 2000 |

## 二、需真机验证（不计入 25 条）

1. I23 的编码比：用 64 KiB 全 0xFF 块实测 `serde_json::to_vec` 长度（预计 ~262 KB）。
2. 注入失败率：Win11 + 非管理员 agent 跑 1000 次 `SendInput` 统计 UIPI/无桌面失败比例。
3. AltGr/死键错字表：德语（`@`/`€`/`{}`）、法语 AZERTY、波兰语各 20 字符对照。
4. v2 `FILE_BULK=0` 时 500 MB 上传期间 `Ping` RTT p99，验证 I24 是否突破 10 s 判死线。
5. `PutChunk` 每 1 MiB 一个 ack 在 RTT 8/40 ms 下的实际吞吐（确认 RTT 是否成为瓶颈）。

## 三、被推翻的写法

| v2 原写法 | 源码真相（文件:行） | 后果 |
|---|---|---|
| §0.1 G4「500 MB 不发 base64；带宽利用率 ≥ 92%」 | `Vec<u8>` + `serde_json` 无 base64/serde_bytes → 数字数组，效率 25–28%（I22/I23） | 判据不可达；500 MB 单台 24–35 min，50 台 32–46 h |
| §6.2 `Input → Ok/Denied`（暗示注入结果） | 上游投递即返回、失败只日志（I07/I08） | `Ok` 只能表示"已受理"；UIPI/无桌面时客户端与审计都误记"注入成功" |
| §6.2「`MouseMove{x,y}`：服务端归一化 0..65535」 | 上游是 16 位**相对会话桌面**坐标（I10），且有反向 `CursorPosition`（I12） | 归一化后无法还原物理像素；多屏/DPI/光标全部失真 |
| §6.2 单一移动语义 | 相对移动是独立类型（I11） | pointer-lock 游戏/3D/CAD 无表达，"通用"不成立 |
| §6.2 `Key{vk}` + `KeyText{ch}` | AltGr/死键/ISO 布局/热键四类都要额外字段（I01–I05） | 非美式布局与组合键必错，且错得难排查 |
| §6.3 `SetClipboard{text}`「超出截断」 | 上游 7 格式 + 多剪贴板 + 独立文件 PDU（I14–I19） | 复制图片/文件/Excel 区域不可用；截断是静默数据损坏 |
| §9「channel 0 严格一次一个」+ §5「10s 无 Pong」 | 同流扛 Ping 与大文件块，且 §10.1 要求每 1 MiB 才回 Ok（I24） | 按字面实现，大文件期间心跳/指标被挤在后面 |

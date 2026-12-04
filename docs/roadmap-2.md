---
type: roadmap
date: 2026-11-30
supersedes: docs/roadmap.md
---
# opsDesk 路线图 2（V1 收尾 → V2）

> 本文取代 [`docs/roadmap.md`](roadmap.md) 作为**向前排期**的依据；那份继续作为里程碑判据的历史记录保留（M0–M9 的取舍、冻结边界、人日估算都在那里，不搬）。
> 本页每条判据都能被下一轮直接判真假。上游依据一律引 `docs/design/lessons-sunshine.md` 的条目号（C/E/N/I），不重复贴源码行号。

## 当前位置

- **V1 全部落地**：M0–M9 已交付；1.2.0 / 1.2.1 发布包在 VM 装-用-卸跑通（绿色安装、两个用户 + `keys\*_authorized_keys`、按程序防火墙规则、不写卸载注册表）。
- **安全桌面已超出 V1 原计划**：登录界面可抓可输入（VM `qwinsta` → `console Admin N Active`）、UAC 同意框可见且点 Yes 有效。上游 Sunshine 这一项是空白（`lessons-sunshine.md` §九 末行），我们做成了，所以那一行要按"我们已有"读。
- **输入即时性四条完成**（goal-5566cf04）：HUD RTT 595 → 98 ms、连点 20/20 全部 `applied`、点击到响应中位 14 ms、过期输入丢弃并补发三键释放（`applied=3` 对照组 `applied=1`）。
- **未结项**：V1 收尾只剩 R2（设置窗口 DPI）、R3（真实断网 2 s）、R4（帧率下限）未验；2026-11-30 评审的 P0/P1 收尾情况见「评审收尾」一节。

## 阶段表

| 阶段 | 主题 | 关键内容 |
|---|---|---|
| **V1 收尾** | 把已知洞补上 | R1 代理日志 · R2 设置窗口 DPI · R3 真实断网 · R4 帧率下限 |
| **M10** | 画面与传输（V2 主体） | 10.1 采集骨架 · 10.2 采集重建 · 10.3 静止不出帧 · 10.4 光标独立通道 · 10.5 编码自检与软编回落 · 10.6 分段计时与 NVENC 参数 · 10.7 按需 IDR/RFI · 10.8 拥塞与 ABR · 10.9 脏区编码 |
| **M11** | 批量运维（V2） | 11.1 类型化子命令 · 11.2 脚本能力（Rhai + 验签 + 白名单 + 服务端审计） · 11.3 灰度下发 |
| 长线 | 不进当前排期 | 自研编解码 crate（多后端）、多屏拼接、FEC/冗余 |
| 明确不做 | — | HDR / 10-bit 4:4:4 / CUDA interop、HID 驱动与手柄、7 端口 + mDNS、4 位 PIN、`debug_trap()` 自杀 |

## 分项与验收判据

### V1 收尾

- **R1 代理日志** — 依据：`lessons-sunshine.md` I20（单次 I/O 错误杀死后台线程后日志静默消失）。根因：服务投递代理时没把 `--session-agent` 拼进命令行，代理 `logfile::init(false)` 只写 stderr、被 SCM 丢掉。已修：`service::agent_cmdline` 补上该开关；代理写 `logs\opsdesk-host.agent.<pid>.log`（与服务按天切的日志分开，一个文件一个写者），每行单次 `write_all`。
  验收：一次会话结束后代理日志里有 `session`/`video tick` 行。
- **R2 设置窗口 DPI** — 依据：`known-issues` 第 5 条。
  验收：150% 缩放下「常规 / 密钥 / 审计」三个子页各有 ≥ 1 个可交互控件完整可见（截图比对），窗口 820×560 内无内容被裁切。
- **R3 真实断网 2 s** — 依据：goal-5566cf04 ④ 只验了机制。
  验收：阻断 UDP 21118 两秒后恢复，`inject.step` 连续 5 次无 `down` 残留，HUD RTT ≤ 200 ms。
- **R4 帧率下限** — 依据：安全桌面走 GDI，实测 9–10 fps。
  验收：安全桌面 ≥ 15 fps（capture ≤ 60 ms 时）、普通桌面单屏 ≥ 55 fps；HUD 显示的口径与实际一致。

### M10 画面与传输

- **10.1 采集骨架** — C01/C02/C14：幂等释放 → 200 ms 阻塞 → 超时 10 ms 睡眠。
  验收：静止 10 分钟无「采集线程活着但没帧」；采集线程 CPU ≤ 5%；连续 1000 次 acquire 无 `INVALID_CALL` 累积。
- **10.2 采集重建** — C18/E21：异常归一 `Reinit` + 引用栅栏。
  验收：切分辨率或拔插显示器后 3 s 内恢复出帧；重建期控制端显示「重建中」而非黑屏。
- **10.3 静止不出帧** — C04：`AccumulatedFrames==0 && LastMouseUpdateTime==0` 直接不出帧。
  验收：静止桌面视频字节 < 10 KB/s；鼠标移动时视频字节为 0。
- **10.4 光标独立通道** — C10–C12：服务端抓屏关光标，shape/pos/visible 走控制平面。
  验收：鼠标移动时视频字节 0；光标区逐像素比对无重影。
- **10.5 编码自检与软编回落** — E02/E06/E21。
  验收：MFT 激活失败或运行中编码失败时，会话 1 s 内切软编并继续，连续 60 s 无断连；自检记录实际后端与参数。
- **10.6 分段计时与 NVENC 参数** — E07–E12/E16：`convert` 与 `encode` 分开计时；VBV 1.5–2 帧；B 帧 0。
  验收：1080p60 下 `convert+encode < 5 ms` 且 HUD 分两段显示；IDR 帧大小不因 VBV=1 被压扁（同场景 IDR 体积 ≥ 1.5× 现基线）。
- **10.7 按需 IDR/RFI** — E14/E15/N10。
  验收：丢包后 200 ms 内恢复且不重建编码器；无 RFI 后端 10 s 兜底出 IDR；请求无应答要报错。
- **10.8 拥塞与 ABR** — N07/N11/N12/N17：丢到最近 IDR 起点（不清整队）、token bucket、码率热改。
  验收：限速 2 Mbps 下控制端无残帧、输入 RTT ≤ 200 ms；码率 4 → 2 Mbps 在线下调不重建编码器。
- **10.9 脏区编码** — C04/E25：先单矩形全屏，后 tile 比对。
  验收：小区域滚动/闪烁场景带宽下降 ≥ 40%；`MediaHeader.rects` 三端一致（编码端、传输端、解码端）。

### M11 批量运维

- **11.1 类型化子命令** — `--apply-upgrade` / `--install <msi>` / `--collect`。
  验收：一次推送 3 台全部换版成功；坏包回滚 ≤ 15 s 且服务恢复 RUNNING。
- **11.2 脚本能力** — Rhai + 控制公钥验签 + host API 白名单 + 服务端审计。
  验收：未签名脚本被拒且审计留记录；白名单外调用被拒并计数；一次合法脚本在 3 台机器上结果一致。
- **11.3 灰度下发** — 分批 + 逐台 ack。
  验收：50 台按 10/20/20 三批推进，任一批失败率 > 0 即停并回滚，最终 50/50 版本一致。

## 评审收尾：P0 / P1（2026-11-30）

> 来源：当日全仓库评审（报告与 VM 记录在 `.thinkrail/context/`，不入库；这里只留可判真假的条目）。部署、日志、审计类已在 VM 上跑过；其余由单测锁住，行尾给提交号。

### 已交付（原 P0）

| 项 | 现在的行为 | 证据 |
|---|---|---|
| 监视角色数据面 | monitor 会话发 `InputBatch` / `ClipData` / `FileChunk` / `FileEnd` 一律丢弃，首条输入记一条 `denied` 审计 | `7bc3e98`；`full_plane_with_fake::monitor_cannot_write_on_the_data_plane` |
| 私钥熵 | `KeyPair::generate` 取 OS CSPRNG（`getrandom`），取不到就拒绝生成 | `df8898b`；两处 32 次生成不重复测试 |
| 两栏窗方向 | `Download` 直接判失败并给原因，不发任何网络写请求、不读本地文件 | `f859fd5`；`window::transfer` 单测 |
| 备注落盘 | 保存后 `book.json` 的 `note` 原样保留（CSV 导入/导出同链路） | `3b39195`；`book_io::tests::notes_survive_save_and_load` |
| 安装前置检查 | 缺公钥时 `exit 7` 且**旧服务仍在跑**（检查在停服务之前） | `520e0e7`；VM 实测 |
| 安装目录 ACL | owner = Administrators；根 `SYSTEM + Administrators:(OI)(CI)F`，子项继承 `(I)(F)`；无 `Users` / `Authenticated Users` | `7fefd1e`；VM `icacls` |
| 发布包私钥 | 包内 `keys\` 只有 `.pub` + README；`-ControlPub` / `-MonitorPub` 只收公钥行，给错直接报错 | `9046564` `cb2e8da`；本机打包 + zip 清单 |
| 代理日志 | 命令行带 `--session-agent`；代理写 `opsdesk-host.agent.<pid>.log`，每行单次 `write_all` | `1ee7bca` `abbb053`；VM 里 `session` / `video tick` 行 |
| 卸载可验证 | `sc delete` / 规则删除后复核；失败 `exit 6/7`；无 PowerShell；重复卸载幂等 | `c9abbd6`；VM 三轮 |
| 防火墙 | 入站程序 + UDP + 21118，出站程序 + UDP，`profile=any`；加不上 `exit 11` | `9ce2829`；VM `netsh … verbose` |
| 脚本命名 | 三个受控端脚本改英文 `.bat`（不引入 `.ps1`） | `fce13bd`；`package.ps1` 产物 |
| 审计写入 | 进程一个写者；每条一次 `write_all`；100 MiB 滚 `.1`；按文件名日期清 90 天 | `92b24ff` `448611e`；VM 两会话 `bad=0`、103.8 MiB 触发 `.1` |
| 回归全绿 | `cargo test --workspace` 可编译全绿（`prefs` 只在 `ui` 特性下编译）；默认屏数回到决策 S4 的 `All`，单测改用真实构造 | `71dc888`；本机 `cargo test --workspace` + UI 188 passed |
| 升级入口 | `inbox\upgrade\opsdesk-host.exe` 必须有 `.approved`（`FILE_END` 验完摘要后写，含推送者指纹与 `upgrade.pushed` 审计）；执行前查 `MZ`/64 KiB/摘要，不再跑 `--help` 预检；`.approved` 是文件平面保留名 | `5086897`；`upgrade_scan` 11 项 + 上传写标记用例 |
| 调试触发器 | `grab.request` / `uac.request` 只在 `#[cfg(debug_assertions)]` 下编译；release 二进制里 grep 不到这两个字符串 | `5086897`；release `grep -c` = 0、debug = 1 |
| 批量分发入口 | 推送窗「选择主机」现在开 `HostPicker` 独立窗口（确认回写勾选、按通讯录顺序成行）；主窗工具栏有 primary「推送」（无预选，`ui.md` UI-08） | `7932cd0`；`ordered_targets` 两条单测 + UI 190 passed |
| 会话超时 | 建面+握手有 8 s 截止（`OPSDESK_HANDSHAKE_DEADLINE_MS` 可调），到点关 QUIC 连接；`accept_loop` 接上 `AdmissionLimiter`（全局 64 / 每 IP 8）；客户端会话建立 10 s 预算，超时送 `Closed` | `b57d81c` `c8a5de8` `e98de61`；`handshake_timeout` 用例 ~0.3 s 返回 |
| 文件传输挂死 | 文件等待认控制面 `Error`（`req_id` = task）与 `Bye`；`FileOffer`/`FileGet` 回复 5 s、块/ack 静默 10 s 即失败 | `e98de61`；两条单测 + VM 推同名目录 0.6 s 内 `failed:1`（以前永挂） |
| 媒体句柄 | `OutputBuffer` 接管 `ProcessOutput` 的输出 sample：取走时把槽位换成 `None`（不是 `ptr::read`），提前返回或 `Drop` 都只释放一次；三个诊断 bin 一并迁过去。激活后读 `MF_TRANSFORM_ASYNC`，异步 MFT 跳过；ffmpeg 写失败/退出上报，UI 侧重建解码器并要 IDR | `820de38` `e6c8bb4`；media 12 passed / 1 ignored；真机 MFT 与解码侧未实测 |
| 会话单例 | 输入钩子仍是进程级单钩子，但事件经 router 只送“活动会话”；剪贴板 watcher 按会话注册，只有前台会话 `set_active`；`sync_local_clipboard` 非前台直接返回。会话窗建起来就在前台时补一次登记（翻转早于 `hook_tx` 建成） | `607e5e0`；UI 192 passed；VM 多会话未手验 |
| 协议基座 1.2.2 | 依赖改到 `tag = "v1.2.2"`；`FileOffer` 的 `credit` 收紧到 2–64 后，`FileDigestIndex::from_reader` 不再借位传 1；FEC 短尾与 DATAGRAM 重组上界不需要我们改代码 | `d8c4327`；`cargo test --workspace` 448 passed / 8 ignored |
| 反馈平面与准入 | `NetReport` → `abr.observe` → `VideoAdjusted`；`SliceNack` → `force_keyframe`（整帧 IDR，不做切片级重传）；`FrameAck` → `media_in_flight` 窗口；`AdmissionLimiter` 接在 `apps/opsdesk-host` 的接受连接循环里 | `c8a5de8`；`cargo test --workspace` + VM 洪泛 8/16 建立 |

### 仍开着的 P0

无。上一轮列的“会话单例”与“媒体句柄”已交付（见上表）。

### 仍开着的 P1

- **审计与文件平面**：审计在动作执行前就以 `ok` 落盘（失败不写 `failed`）、`FileList` 无审计；文件平面 `offset/size` 无上界、`FileCancel` 只从任务表里摘掉 id（不影响已经在跑的发送线程）、暂存文件按 name 不按 dir。
- ~~生产路径没有 ABR/准入~~（2026-12-01 复核后关闭：见上表「反馈平面与准入」；仍缺的是 10.7 的切片级重传，`SliceNack` 只触发整帧 IDR）。
- **`opsdesk-net` 生命周期**：`PlaneConnection` 无 `Drop`（每次重连漏一个 20 Hz 线程）、视频邮箱会丢 IDR/`StreamHello`、`read_loop` 把错误吞成对端关闭、DATAGRAM 契约不成立、`release_task` 只有测试在调（任务 id 只增不减）。
- **UI**：滚动容器与 `StatusBar` 为 0（`ui.md` D-UI-12）、设置四项只写不读、删除主机无二次确认、审计时间戳恒为当天零点、编辑表单硬编码深色。
- **部署与检查**：`--install-hint` 路线不收紧 ACL、不写授权；`check_layering.sh` 的 consumers 列表 7 个里没有 `crates/opsdesk-client`（它确实依赖 `aerlyn-wire`），host 侧只查 `crates/opsdesk-host`、不看 `apps/opsdesk-host`。
- **文档**：~~`decisions.md` S4 的“默认所有屏”与代码默认单屏不一致~~（已一致：`Monitors::All`，`71dc888`）；`host-backend-contract` §34/§46 仍是 1.1.0 安装器口径（历史记录，勿当现状）。

## 数据来源

- 输入即时性四条与 RTT：本轮 goal-5566cf04 的实测（`docs/development/performance.md` 末节「过期即释放」对照表）。
- 上游依据：`docs/design/lessons-sunshine.md`（97 条已确认）与 `docs/design/input-latency-upstream.md`。
- 未结项：`docs/known-issues.md` 第 5、7 条。
- 产品与协议边界：`docs/roadmap.md` §0–§6 与 `docs/design/decisions.md` §7。

## 与旧计划的关系

`docs/roadmap.md` 的 M10/M11 只写了主题与粗判据；本页把它们拆成 10.1–10.9 与 11.1–11.3，并补上 Sunshine 考古带来的九条具体做法（10.1/10.2/10.3/10.4/10.5/10.6/10.7/10.8/10.9）。旧页 §6.2 的"V1 还差什么"六条里，剪贴板上行、双屏取证、服务端审计、自升级加固、日志落文件、免配连接均已交付，因此本页不再重复，只保留它们的后续风险（R1 即日志那条的收尾）。

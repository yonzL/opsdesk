# aerlyn-wire 待办任务单（交给执行 agent）

> 更新时间：**2026-11-19 21:15（v7）** ｜ 对象：`crates/aerlyn-wire` ｜ 版本：1.0.0 已冻结（tag `v1.0.0`）；本文是 2026-11-19 v7 历史快照
>
> **v7 变更**：OP-7（超时/最后 channel）与 OP-16（冻结口径冲突）已关闭；协议库不再有未关闭的 P0/P1 代码缺口。
> 现行事项只剩 **2 条**：OP-14（应用/服务接线，非协议库缺陷）、OP-15（文档命名治理）。
> 被删正文没有丢失判断依据——每条关闭项都留了 `文件:行` 证据，可直接复验。
>
> 本文件是**任务单**，不是设计文档。

---

## 0. 五分钟读懂

**基线（实测，2026-11-19 17:35）**

| 项 | 值 |
|---|---|
| 源码 | **11,385 行 / 28 个模块**（不含 `tests/`） |
| 测试 | **173 全绿**（proto 单 crate）；含 service/client-core/net 为 306 passed + 4 ignored |
| 依赖 | `serde` + `serde_json` —— 零 IO、零 OS、零加密依赖 |
| 消息类型 | **53 条结构化 control + Unknown**（`control_dispatch!` 单表生成） |
| 新增模块 | `fragment.rs`（视频切片重组）、`abr.rs`（三档 ABR）、`media_window.rs`(在途窗口)、`timing.rs`（RTT/时钟）、`timeouts.rs`（7 阶段超时）、`caps.rs`（视频能力位） |

**协议状态**

| 项 | 值 |
|---|---|
| 发布状态 | `docs/45` = 0.5.0 开发线（已打 tag），冻结目标 **1.0.0** |
| 版本语义 | `Hello.version` 单值，**不协商**；只有 2.0.0 才与 1.0.0 协商 |
| 握手轮次 | **2 RTT**：`Hello` → `Challenge`+`Welcome`（同航班）→ `Auth`+首条业务消息 |
| 流模式 | `PlaneConnection`（8 条 bidi 流）为推荐默认；单流为兼容模式 |
| 场景口径 | **D-V4-21 LAN-only**；WAN 延迟/吞吐不作冻结门槛 |
| 分帧契约 | `docs/45` §7.10.1 = **消息边界接口**硬契约（实现自行长度前缀 + `read_exact`，半条 `UnexpectedEof`） |

**复现命令**

```bash
cargo test -p aerlyn-wire --offline                  # 期望 185 passed
cargo clippy -p aerlyn-wire --offline -- -D warnings # 期望 clean
cargo test --workspace --offline --exclude opsdesk-ui   # UI 需 --features ui，故排除
```

**任务总表（只剩这 2 条）**

| 编号 | 优先级 | 标题 | 预估 | 阻断谁 |
|---|---|---|---|---|
| **OP-14** | 应用层 | 9 类关键 control 消息库能接住，但 service/client/app 没有发送点 | 16–24 h | UI 两栏传输窗、多屏下拉、截图、SAS、剪贴板、音频 |
| OP-15 | P2 | `docs/` 下两个 58 号文件并存 | 0.2 h | 文档检索 |

OP-7 已由 `Connection::recv_timeout`/`last_channel` 关闭；OP-16 已由 docs/57/58/59 与 README 统一口径关闭——**1.0.0 已于 2026-11-21 冻结（用户批准，tag `v1.0.0`）**。

**执行顺序**

```
OP-14 ──> 应用/服务接线与端到端会话测试（列目录/下载/取消）；不改协议库
OP-15 ──> 随时
```

---

## 1. 已关闭条目（证据索引，正文已删）

复验任意一条：照 `证据` 列执行，结果应为 `结论` 列所述。

| 原编号 | 原问题 | 关闭结论 | 证据（可复验） |
|---|---|---|---|
| OP-1 | 控制面「一次 recv = 一条消息」与 QUIC 字节流冲突 | **关闭（文档硬契约）** | `docs/45` §7.10.1:686-690 规定消息边界接口；`channel.rs:119` 的 `len + 4 != buf.len()` 与该契约一致。**类型层仍无约束**——这是选择，不是遗漏 |
| OP-2 | `FileList`/`FileGet`/`FileCancel` 是权限表里的幽灵条目 | **关闭** | 权限表 vs 类型表 `comm -23` → 空；结构体在 `control.rs:191/219/232/258`；`machine.rs:334/338/343` 有参数校验 |
| OP-3 | `from_json` 49 处 `value.clone()` | **关闭** | `grep -c "value.clone()" message.rs` → **0**（改 `from_value` 移动） |
| OP-4 | `ext` TLV 只嵌进 `FileOffer` 一处 | **关闭** | `grep -rn extensions` → **35 处**；`Hello`/`Welcome`/`VideoConfig`/`FileAccept`/`FileOffer` 均带 |
| OP-5 | `ErrorCode` 与规格错误码表偏移 | **关闭** | `error.rs`：`EncoderInitFailed=53`/`DecoderError=54`/`CodecFallback=55`；`spec_consistency` 逐条校验 |
| OP-6 | 加一条消息要手改 6 处 | **关闭** | `message.rs:279 macro_rules! control_dispatch`，`:380` 单表实例化 |
| OP-8 | `FileBitmap` 的 O(n) 扫描 | **关闭** | `transfer.rs` 已改 `count_ones`；`docs/59` §3 |
| OP-9 | 测试不校验字段级 | **关闭** | `tests/spec_consistency.rs` |
| OP-10 | 控制消息发送侧每消息一次 `Vec` 分配 | **关闭** | 随 OP-3 一并处理 |
| OP-11 | 单版本无降级兼容 | **关闭（策略项）** | `docs/60-version-downgrade-and-rollback.md`；`lan_probe.rs:740` 的 `probe` |
| OP-12 | 控制面未知消息无阈值，与数据面不对称 | **关闭** | `plane_io.rs:30 MAX_CONSECUTIVE_UNKNOWN=1024`，`:102`/`:136` 两处判定，3 个测试 |
| OP-13 | `handle()` 里 `Unknown => unreachable!()` | **关闭** | `machine.rs:507` 现为 `return Ok(Vec::new())`；`grep -c unreachable!` → **0** |

> 时间戳说明：`machine.rs:507` 在 2026-11-19 17:2x 与 17:3x 两次快照间从 `unreachable!()` 变为 `return Ok(Vec::new())`。**代码仍在活跃修改，上表任何"关闭"都以上述命令的当前输出为准。**

---

## 2. 当前问题

### OP-14（P0）58 条消息，9 类没有任何一端构造

**症状**：协议库能解析、能校验方向、能拒绝非法参数，但"列目录 / 下载 / 取消 / 要显示器列表 / 截图 / 发 Ctrl+Alt+Del / 推剪贴板 / 开音频"这八个动作**没有任何一侧真的发出**。

**证据**（2026-11-19 17:35 实测，三个发送方目录 `opsdesk-service/src`、`opsdesk-client-core/src`、`apps/*/src`）：

```
FileList=0  FileGet=0  FileCancel=0  DisplayList=0  DisplayChanged=0
Screenshot=0  SendCad=0  ClipOffer=0  AudioStart=0
```

发送方频谱只有 10 种变体，且三轮复测逐字未变：

```
6 VideoReady | 5 Bye | 4 VideoConfig | 4 CodecConfig | 2 VideoAdjusted
2 RequestKeyframe | 2 Ping | 1 InputStatus | 1 HostStats | 1 Error
```

`machine.rs` 的 `FileList`/`FileGet`/`FileCancel` 分支只做参数校验与任务表登记，**不读盘、不开文件、不回 `FileListing`**。

**影响**：UI 侧所有"操作类"功能（两栏传输窗右栏浏览/下载/队列取消、多屏下拉、截图按钮、Ctrl+Alt+Del、剪贴板、音频）都缺对端实现。协议不缺，缺的是接线。

**改法**：

1. `opsdesk-service` 补 responder：
   - `FileList` → 读目录，回 `FileListing{entries:[{name,is_dir,size,mtime}]}`，遵守 `limit 1..=2000`、缺省 500；
   - `FileGet` → 打开文件，按 `FileChunkHeader` 发块（复用 `transfer.rs` 的 `FileSendCursor`），结束发 `FileDone`；
   - `FileCancel` → 关句柄 + 清任务表 + 回 `Ok`；未知任务 `UnknownTask`；
   - `DisplayList` → 回 `DisplayInfo` 列表（`id/x/y/w/h/scale/primary/name`）。
2. `opsdesk-client-core` 补 requester：对应四个方法的发送 + 超时（用 `timeouts.rs` 的 `Deadline`）。
3. **不要改协议库**——这是接线，不是协议缺陷。

**验收**：

```bash
for m in FileList FileGet FileCancel DisplayList; do
  printf "%s=%s " "$m" "$(grep -rho "ControlMessage::$m" \
    crates/opsdesk-service/src/ crates/opsdesk-client-core/src/ | wc -l)"
done; echo
# 达标：四项均 >=1（host responder + client requester 各一处）
```

外加一条端到端会话测试：列目录 → 收 `FileListing` → 下载 3 个块 → SHA 一致 → 取消 → `Ok`。

**预估**：16–24 h（host 侧文件列举与下载语义 10–14 h，是真正的工作量）。

---

### OP-16（已关闭）"能不能冻"两份文档口径相反

**关闭结论**：docs/57/58/59 与 README 已统一为 **1.0.0 已冻结（2026-11-21 用户批准，tag `v1.0.0`）**；docs/58 在 0.6.x 曾为 **53 符合 / 6 部分 / 4 漂移 / 0 缺失（53/65 = 81.5%）**，1.0.0 冻结后 `tools/p0_audit.sh` 输出 `freeze=frozen-1.0.0`。

**证据**：`docs/57` 结论行、`docs/59` 结论行、`README` 0x 行一致；审计脚本通过。

---

### OP-7（已关闭）`Connection` 超时 / 最后 channel

**关闭结论**：

- `Connection::recv_timeout(Duration)` 已加入；超时返回 `WouldBlock`，正常关闭返回 `Ok(None)`；默认实现 `Unsupported`。
- `Connection::last_channel()` 已加入；`PlaneConnection` 在 `recv`/`recv_channel`/`recv_timeout` 成功时记录最后 channel。
- 流 id 仍不暴露；`read_exact` 由 `docs/45` §7.10.1 的消息边界硬契约和实现内部长度前缀覆盖。
- `PlaneConnection::set_stream_priorities`/`stream_priorities` 同时接入 D23。

**证据**：`crates/opsdesk-net/src/plane_conn.rs` 的超时/最后 channel/优先级断言；五包 306 passed。

---

### OP-15（P2）`docs/` 下两个 58 号

```
docs/58-proto-agent-optimization-brief.md         ← 本文件
docs/58-aerlyn-wire-conformance-and-roadmap.md  ← 65 条条款符合性审计（328 行）
```

后者 §0.1.1 自己写了"编号冲突，建议把任务单改为 59"——但 `docs/59` 已被 `59-freeze-candidate-plan.md` 占用。

**改法**：本文件改号为 `docs/61`（或把符合性审计改 `62`）。改名前不要动内容。

**验收**：`ls docs/ | grep -c "^58-"` → 1。

---

## 3. 不要做的事

1. **不要改线格式语义**（媒体头 36 B、平面头长度、位图字节序、caps 位编号）。这些被 `apps/opsdesk-realtime` 的 595 帧实测与 500 MB 传输验证背书；改一处等于作废 T2/T3/T18–T22 的全部证据。
2. **不要加依赖**。`serde + serde_json` 是这条线的护城河：让 `aerlyn-wire` 能在任何宿主（含无 tokio 的同步线程）里跑。加密（ed25519）留在 `handshake.rs` 的 `Signer`/`Verifier` trait 外面实现。
3. **不要动 `crates/opsdesk-ui`**，也不要为了让 `cargo test --workspace` 通过去改 UI 的 feature gate——UI 的 `gpui_kit` 是无条件 `use`，必须带 `--features ui`，这是既有设计。
4. **不要在没有新测试的情况下改 `Connection` trait**。现有 288 条测试里 `MemoryConnection` 天然对齐"一次 send = 一次 recv"，任何分帧类缺陷都测不出来；要改先写 `ChoppyConnection`。
5. **不要改 `docs/45` 的 T1–T22 判据**。那是冻结条件的证据链，`spec_consistency.rs` 有守卫。
6. **不要 commit**。改完留在工作区，由人工审 diff 后决定。
7. **不要恢复 `Hello.version_min/max` 或 `negotiate_version()`**。R4 已定为单版本 2 RTT；兼容问题按 `docs/60` 在部署层解决。
8. **不要动 `docs/45` 的 R4 结论**（单版本、2 RTT、`PlaneConnection` 默认）。要动先找用户确认。
9. **不要再造第二份 docs/58**（见 OP-15）。

---

## 4. 完成后交付什么

1. 逐条 OP 的执行结果（改了什么文件、加了什么测试、改前改后数字）。
2. `cargo test -p aerlyn-wire --offline` 的输出原文（passed 数）。
3. OP-14 的端到端会话测试输出；OP-7 的超时测试输出。
4. `git status --short` 的文件清单（不提交）。

---

## 附：复测命令（注释里是"应为"值）

```bash
# 规模与测试
find crates/aerlyn-wire/src -name '*.rs' | wc -l                        # 28
find crates/aerlyn-wire/src -name '*.rs' -print0 | xargs -0 cat | wc -l # 11,385
cargo test -p aerlyn-wire --offline 2>&1 | tail -3                      # 185 passed

# 已关闭项的守卫（全为 0 / 空）
grep -c "value.clone()" crates/aerlyn-wire/src/message.rs               # 0
grep -c "unreachable!()" crates/aerlyn-wire/src/machine.rs              # 0
awk '/fn direction_allowed/,/^}/' crates/aerlyn-wire/src/machine.rs \
  | grep -o '"[A-Za-z]*"' | tr -d '"' | sort -u > /tmp/perm.txt
sed -n '/CONTROL_MESSAGE_TYPES/,/];/p' crates/aerlyn-wire/src/message.rs \
  | grep -o '"[A-Za-z]*"' | tr -d '"' | sort -u > /tmp/types.txt
comm -23 /tmp/perm.txt /tmp/types.txt                                     # 空
grep -rn "extensions" crates/aerlyn-wire/src/ | wc -l                   # 35
grep -n "control_dispatch" crates/aerlyn-wire/src/message.rs            # 279 / 380
grep -n "MAX_CONSECUTIVE_UNKNOWN" crates/aerlyn-wire/src/plane_io.rs    # 30 / 102 / 136

# OP-14 链路缺口（**当前 9 项全为 0 —— 唯一未关闭的 P0**）
for m in FileList FileGet FileCancel DisplayList DisplayChanged Screenshot SendCad ClipOffer AudioStart; do
  printf "%s=%s " "$m" "$(grep -rho "ControlMessage::$m" \
    crates/opsdesk-service/src/ crates/opsdesk-client-core/src/ apps/*/src/ 2>/dev/null | wc -l)"
done; echo
# 达标：FileList/FileGet/FileCancel >=1，DisplayList >=1

# OP-15 编号（应为 1）
ls docs/ | grep -c "^58-"
```

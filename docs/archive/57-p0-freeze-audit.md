# P0-5 冻结审计：0.6.1 开发线 → 1.0.0

状态：**1.0.0 已冻结（2026-11-21 用户批准；tag `v1.0.0`）**  
日期：2026-11-19  
范围：`aerlyn-wire` 0.6.1 开发线、P0-0～P0-5、T1–T22、docs/58 条款符合性、文档与版本一致性。

> 2026-11-19 用户明确：“协议库这套东西不能作为 1.0.0 冻下来”。该结论已被 2026-11-21 用户批准推翻：1.0.0 已冻结（tag `v1.0.0`）；本文其余内容保留为当时的未冻结记录。

结论：**1.0.0 已冻结（2026-11-21 用户批准）**；冻结前两个 P0 基线用例已修通（见 `docs/62` §10.3）。T1–T22 全绿、316 tests、审计通过只证明验收闭环；docs/58 当前 53 符合 / 6 部分 / 4 漂移 / 0 缺失，P0/P1 已按协议库层面关闭（D1–D23 全部关闭），P2 按 OP-6 降级关闭（realtime 示例迁移仍归应用层 P2；D13 多会话广播已由 `BroadcastHost` 覆盖）。D9 TCP 强制降级与 128 KiB 读限、FileGet/FileList/FileCancel 已于 2026-11-19 关闭；D22 视频 1100 B DATAGRAM 已按显式 API 关闭；D21 四队列在 `PlaneConnection` 异步视频泵上默认生效，video 队列满丢最旧整帧，单流同步回退仍走显式 batch；D23 跨端流优先级已通过 `PlanePriorities` + ack + `set_stream_priorities` 闭环。WAN 实测仅作协议可适用性参考，不是冻结门槛。

## 1. 版本与发布状态

| 项 | 状态 | 证据 |
|---|---|---|
| package / crate | `aerlyn-wire` 0.5.0 | `crates/aerlyn-wire/Cargo.toml` |
| 已发布 tag | `0.5.0` | annotated tag；已创建，不移动 |
| 线格式 | `proto_version=400`、ALPN `aerlyn/4` | docs/45、proto 测试 |
| 版本协商 | 冻结前和 1.0.0 均不协商 | `Hello.version` 单值；`ClientConfig.version`/`ServerConfig.version` 单值；`single_version_is_not_negotiated` |
| 当前发布 | `0.5.0` | 2026-11-19 发布；库版本，wire 仍为 400 |
| 下一候选 | `1.0.0` | 用户批准后冻结 |
| 最终冻结 | `1.0.0` | **已冻结**（2026-11-21 用户批准，tag `v1.0.0`）；OP-1/OP-6/OP-11/OP-13 已修复/复测，待用户复审 |

## 2. P0 出口判据

| 项 | 状态 | 证据 / 缺口 |
|---|---|---|
| P0-0 基准工具 | **完成 v1** | `tools/p0.sh`；QUIC loopback JSON、内存对照、95.01 s 空闲；4 viewer 为调度器而非真实 4 会话 |
| R1 TransportConfig | **完成（LAN 主场景）** | keep_alive 15 s、idle 90 s、8/32/16 MiB 窗口已注入；95 s 空闲、本地 500 MB 339.6 MB/s、输入 p95 0.198 ms、T4 2 s 黑洞通过；WAN 16 MiB 40.664 s ≈3.30 Mbps 为参考 |
| R3 心跳 | **完成** | 5 s/3 misses；真实 UDP 黑洞 15.05 s 检出 |
| R4 2 RTT | **结构完成** | `Challenge`+`Welcome` 同航班、`Auth` 后置、单版本字段；WAN ready 738/1891 ms（RTT 177–263 ms）仅参考，不设绝对首帧门槛 |
| R2 默认 8 流 | **完成** | `DEFAULT_MULTISTREAM=true`、`--single-stream` 回退；100 轮 file+input+video 并发 p95 增量 282 µs |
| P0-5 审计 | **已冻结**（2026-11-21 用户批准，tag `v1.0.0`） | 本文；OP-1/OP-6/OP-11/OP-13 已修复/复测并随 1.0.0 冻结；P2 按 OP-6 降级关闭 |
| P0-6 条款级收敛 | **P0/P1 按协议库关闭；1.0.0 未批准** | D22 已按显式 API 关闭；D23 跨端流优先级已闭环；D21 背压队列在默认多流异步泵上生效（单流回退显式 batch）；realtime 迁移与真实 4 viewer 编排归 P2；见 docs/59 |

## 3. 回归与验收

| 项 | 结果 |
|---|---|
| 全量测试 | **316 passed, 0 failed, 4 ignored** |
| ignored 回归 | 4 个：95 s 空闲、P0 内存、P0 QUIC、15 s 心跳黑洞 |
| 规格一致性 | `spec_consistency` 6 passed |
| T1–T22 | **22 绿 / 0 黄 / 0 红** |
| `aerlyn-wire` lib | 187 passed（D1 七段转录 + 4 项，D3 切片 4 项，D6 恢复 1 项，D7 时序 4 项，D8 超时/token 3 项，D9 128 KiB 读限 1 项，文件浏览 2 项，D18 caps 2 项，D21 背压 8 项，D22 视频 datagram 4 项，D23/OP-7 4 项） |
| 工作树 | 已提交 0.5.0；`0.4.0` 保留，`0.5.0` 新增 |
| 可执行审计 | `bash tools/p0_audit.sh` → `P0_AUDIT_OK package=aerlyn-wire version=0.5.0 matrix=22/0/0 freeze=blocked-user-approval` |

## 4. 文档与版本一致性

- `docs/45`：`I.F.P` 版本三元组、`Hello.version` 单值、`Challenge`+`Welcome` 同航班、R4 删 `version_range`、冻结条件含 R1–R4。
- `docs/51`：0.6.1 开发线、316 tests、P0-0～P0-5 状态；历史状态：D1/D3/D4/D5/D6/D7/D8/D9 与文件浏览三消息已关闭；后续 D10–D23 亦关闭（D12/D13 为协议库层面）。
- `docs/52`：0.5.0 漂移审计、R4/R2 证据、22/0/0 仅证明验收闭环。
- `docs/53`：T1–T22 矩阵 22/0/0，是验收输入，不是冻结结论；LAN 主场景闭环，WAN 仅参考。
- `docs/56`：P0 路线、R1/R3/R4/R2 状态；WAN 数据作为参考，不作门槛。
- `docs/58`：条款符合性复检；52/7/4/0，D4/D5/D6/D10 默认路径、D13 `BroadcastHost` 多会话广播均已符合；P2 按 OP-6 降级关闭。
- `docs/59`：1.0.0 冻结准备路线（2026-11-21 已冻结，tag `v1.0.0`）。
- `README`：0r 291、0t 22/0/0、0w 指向 docs/56、0x 指向 docs/57、0y 指向 docs/59。

## 5. 冻结前置（全部满足才可复审）

1. **条款级 P0 关闭**：D1–D9 与 FileGet/FileList/FileCancel 已关闭；见 docs/59 的 P1/P2 剩余项。
2. **P1 接线**：D12 协议层（DATAGRAM 传输 + Session helper）与 D13 `BroadcastHost` 多会话广播已关闭；默认多流、bidi/uni、`open_extra` 双投递、rename 顺序、D15/D16 参数口径、D22 已关闭；D21 背压队列在默认多流异步泵上生效（单流回退显式 batch）；D23 跨端流优先级已闭环；仅 realtime 示例迁移归 P2。
3. **审计无漂移**：docs/58 复检无 P0 缺失/漂移；docs/51/52/57 不得把 T1–T22 绿项当成条款闭环。
4. **用户批准**：完成上述后由用户明确批准 1.0.0；批准前 `0.5.0` tag 不动，冻结前不做版本协商。
5. **WAN 参考**：VPS 公钥已通；R1 16 MiB WAN 上传 40.664 s ≈3.30 Mbps；R4 两次 `CLIENT_TIMING ready_us=737731/1891305`，链路 RTT 177–263 ms。只证明协议可在 WAN 直连运行，不作为冻结门槛。

## 6. 建议

- 先按 docs/59 执行 P0 正确性收敛；不要现在打 1.0.0。
- P0 全关闭后再复审 docs/58，最后请求用户批准。
- D1 已关闭：签名覆盖 7 段，`caps_ext` 已进入 Hello/Challenge，nonce/host_fp 32 B 校验与转录一致性测试已通过。
- D3 已关闭：`fragment.rs` 提供 256 KiB/64 片切片与乱序重组；`send_video_rects` 自动切片，`recv_video_frame` 使用 `VideoReassembler`。

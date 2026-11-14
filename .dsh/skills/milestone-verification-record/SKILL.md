---
name: milestone-verification-record
description: 把一轮真机/实测结果写成可复现的里程碑验证记录（verification record）：front matter 元信息 + 结论段（验过什么/明确未覆盖什么）+ 多环境指标对比表 + 安全反例小节 + 「测试环境改动（需清理）」+ 回写 README 进度清单。当用户说「把这一轮实测写成验证记录」「跑通了想落成 docs 里的验证文档」「里程碑验证记录」「milestone verification」「方便以后复跑/交接」时使用。
whenToUse: 用户刚在真机或真实网络上跑完一组验证（握手、端到端链路、性能指标、兜底路径、安全反例），要求把它固化成 docs 下的可复现记录；或已有的验证记录需要从「部分覆盖」升级为「全项 pass」、补对比表列、补清理命令、把结论回写到 README / 需求进度清单时。不适用于开工前的选型评审，也不适用于会话到 spec 的转写。
---

# 里程碑验证记录（Milestone Verification Record）

目标：让下一个接手的人**只看这一份文档就能复跑**，并能一眼看出「哪些验过、哪些没验」。证据来自 LDesk M1：先以 `status: pass（TCP 兜底与 D1↔D2 待补）` 落盘并单列「尚未覆盖」，两项补齐后才改成 `status: pass`，最后把结论回写到 README 进度清单。

## 步骤

1. **确定文件位置与命名**：沿用项目 docs 编号，如 `docs/07-m1-verification.md`（`NN-<里程碑>-verification.md`）。一个里程碑一份文件，不要塞进 README 正文。

2. **写 front matter**，四个键是硬要求：

   ```yaml
   ---
   type: verification
   title: M1 骨架验证记录（QUIC 双流 + 握手 + 关键帧 + TCP 兜底）
   status: pass            # 部分覆盖时写成 pass（TCP 兜底与 D1↔D2 待补）
   date: 2026-11-13
   ---
   ```

   `title` 的括号里要列出本轮覆盖的能力项，后续补齐时同步扩写。

3. **写结论段（第一段正文，加粗）**：两句话——第一句列出**已经验过**的项（有数字不是必须，但项要齐），第二句用 **尚未覆盖** 显式列出未验项及其原因。示例句式：

   > **结论**：协议骨架在真实局域网跑通，四项全部验过——QUIC 握手、视频流、关键帧请求、**TCP 兜底与自动降级**；另有两条反例证明信任边界有效。**尚未覆盖**：TCP 兜底（代码未实现）、D1↔D2（D2 虚拟机当前离线）。

   未覆盖项绝不能省略或含糊成「后续再测」——它就是这张记录的可信度来源。

4. **加「被测对象」表**：版本（如 `ldesk-client` / `ldesk-service` 0.1.0）、协议版本、commit / 构建方式、机器与 OS、网络拓扑，一行一项。

5. **写正例对比表**：每个环境一列，指标一行。至少覆盖「回环 / 局域网 QUIC / 局域网 TCP 兜底」三种，能加跨机链路（如 D1→D2）就加：

   | 指标 | 本机回环（QUIC） | 开发机 → D1（QUIC） | D1 → D2（QUIC） | D1 → D2（TCP 兜底） |
   |---|---|---|---|---|
   | 握手 | 2.98 ms | 6.31 ms | 43.52 ms | 81.30 ms（含 3s 降级后的 TLS） |
   | Hello → AuthOk | 1.58 ms | 3.85 ms | 9.06 ms | … |
   | 帧数 / 时长 | 160（8s） | 400（20s，正好 20fps） | … | … |
   | 控制流 RTT p50 / p95 | 0.30 / 0.41 ms | 1.20 / 6.48 ms（998 样本） | … | … |
   | ForceIdr → 下一张关键帧 | 0.085 ms | 3.02 ms | … | … |
   | 指纹钉 | 匹配 | 匹配 | … | … |

   规则：样本数写进单元格（`998 样本`）；降级路径要把「等待窗口」算进指标并注明（`含 3s 降级后的 TLS`）；暂时没有数据的列填 `—` 并保留列位，别删列——删了下轮就没人补。

6. **单列安全反例小节**（不要混进正例表）：一条反例一行，写「构造方式 → 观测到的错误码/日志 → 它证明了什么」。示例：

   - 客户端预置错误指纹 → `error 40: TOFU pin mismatch: pinned=000…0 presented=4a9a…87dd0`
   - 服务端未在 `--allow` 集合内的客户端 → `error 48: invalid peer certificate: UnknownIssuer`

   要写明这两条都**在会话建立之前**就被挡住（不是建立后再踢），这才是信任边界的证明。

7. **补「测试环境改动（需清理）」小节**：把为了测试而在目标机上加的防火墙规则 / 端口 / 账号逐条列出（规则名 + 端口 + 协议），下面紧跟**可直接执行**的清理命令，而不是「记得清理」：

   ```powershell
   netsh advfirewall firewall delete rule name="LDesk-Test-UDP"
   netsh advfirewall firewall delete rule name="LDesk-Test-UDP-32119"
   netsh advfirewall firewall delete rule name="LDesk-Test-UDP-32120"
   netsh advfirewall firewall delete rule name="LDesk-Test-UDP-32121"
   netsh advfirewall firewall delete rule name="LDesk-Test-TCP-32132"
   ```

   一个端口一条规则、一条规则一条删除命令，名字要与添加时完全一致，否则删不掉。

8. **收尾门禁**：在记录末尾附构建/测试证据（如 `cargo build --workspace` → `Finished`，`cargo test --workspace` → 14 个 `test result: ok`），并把它当作「本轮才算完成」的判据。

9. **回写进度清单**：改 `README.md` 或需求进度清单里对应的那一行，把 `⬜` 改成 `✅`，一行写清覆盖项并链到记录：

   ```markdown
   - ✅ **M1 协议骨架跑通**：QUIC 双流 + 关键帧请求 + TCP 兜底与自动降级，已在 D1↔D2 实测（见 [验证记录](docs/07-m1-verification.md)）
   ```

10. **补齐后升级 status**：待补项一旦实测通过，用 edit 改三处并保持一致——front matter 的 `status: pass`、结论段删掉对应「尚未覆盖」并改为全项通过、对比表补上新增列的数据。

## 陷阱

- **status 提前写成 `pass`**：只要有一项没验，就写 `pass（X 待补）` 并单列未覆盖项；直接写 `pass` 会让下一个人以为全通，也是本流程最贵的一次返工。
- **反例失败就怀疑协议**：先排除环境——每个测试端口单独加 `netsh` UDP 入站规则后重跑反例，曾被墙掉的是端口而不是握手逻辑。
- **只写「跑通了」没有数字**：没有握手 ms、帧数、RTT p50/p95、ForceIdr 延迟，这份记录无法复跑也无法对比，等于没写。
- **清理命令留在 shell history 里**：不进文档就等于没清理；临时规则一定要连同「加了哪几条、怎么删」一起落盘。
- **对比表删列**：缺数据的列填 `—` 保留，删列会让下一轮对比失去锚点。
- **降级指标失真**：TCP 兜底的总耗时含降级等待窗口，必须在单元格里注明，否则会被误读成协议慢。
- **结论只写在验证文件里**：不同步 README / 进度清单，里程碑在项目视角仍显示未完成。

## 验证

- 文件头四键齐全：`type: verification` / `title`（含覆盖项）/ `status` / `date`。
- 结论段两句都在：验过什么 + **尚未覆盖**什么；`status` 里有 `待补` 时，未覆盖项必须非空。
- 对比表至少三列（回环 / QUIC / TCP 兜底），指标行含握手、帧数、RTT p50/p95、ForceIdr 延迟；每格有样本数或「含降级」注释。
- 安全反例 ≥2 条，各有错误码或日志原文，并写明在会话建立前被挡住。
- 「测试环境改动（需清理）」小节存在，删除命令可逐条复制执行，规则名与添加时一致。
- 构建/测试门禁记录在案（build 成功 + test 全 ok 的条数）。
- `README.md` 进度清单已把该项改成 ✅ 且链接可点（`docs/07-m1-verification.md` 存在）。

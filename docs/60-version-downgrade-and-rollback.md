# 版本降级与回滚策略（1.0.0 已冻结）

> 本文回答 OP-11：单版本线内没有协议级降级，部署侧必须靠探针、双二进制和维护窗口活着。
> 不恢复 `version_range`，不增加旧协议兼容层；1.0.0 仍不做版本协商。

## 1. 事实边界

- `Hello.version` / `Welcome.version` 是**单值**；服务端只接受等于自身 `version` 的 Hello。
- 不匹配时服务端返回 `UnsupportedVersion`（错误码 `1`），QUIC 连接随后关闭；没有“降级到旧版”的握手。
- 当前开发线 `version=400`（0.5.0）；冻结线 1.0.0 使用最终 wire 标识；只有 2.0.0 才与 1.0.0 协商。
- 因此混合版本的唯一结果是**拒绝连接**，不是自动兼容。运维必须把这件事当成发布约束，而不是运行时容错。

## 2. 发布策略：A + B

### A. 版本探针 + 双二进制

发布机同时保留当前版与上一版二进制：

```text
opsdesk-client-0.4.0
opsdesk-client-0.4.1
```

升级前先探针目标：

```bash
cargo run -p opsdesk-lan --bin lan_probe -- probe \
  --addr 192.0.2.10:9443 \
  --ca certs/ca.crt \
  --server-name aerlyn.test
```

成功输出：

```text
PROBE version=400 session_id=42 codec=0
```

失败时进程非零退出；错误里出现 `UnsupportedVersion` 表示目标版本与探针二进制不一致。批量探针把每台主机归入两栏：

| 结果 | 处理 |
|---|---|
| `PROBE version=400` | 与当前控制端同版，可直接连接 |
| `UnsupportedVersion` | 与当前控制端不同版；换对应版本的客户端二进制，或先升级目标 |
| 连接超时/证书错误 | 网络或证书问题，不是版本结论；不要记成 version=0 |

探针只读握手，不建立视频/文件会话；可以安全地反复执行。

### B. 维护窗口整批替换

禁止长期混合版本运行。升级窗口内：

1. 停止新会话，等待现有会话自然结束或主动 `Bye`；
2. 先升级控制端与探针二进制，再升级被控端；
3. 用探针逐台确认版本一致；
4. 恢复流量。

若无法停机，就使用 A 的双二进制：每台控制端按目标版本选择客户端 exe，直到所有被控端完成升级。

### C. 不做的方案

服务端并行监听旧 ALPN 会为未发布的 V1–V3 写兼容层，并破坏 R4 的 2 RTT/单版本结构；1.0.0 前不做。

## 3. 回滚

回滚是**换回旧二进制**，不改配置、不改数据：

1. 停止新连接；
2. 把控制端/被控端二进制换回上一版；
3. 探针确认 `PROBE version=` 与旧版一致；
4. 恢复连接。

回滚不依赖 `version_range`，也不存在“服务端降级模式”。若只回滚一端，探针会明确报 `UnsupportedVersion`，不要继续放量。

## 4. 发布检查单

- [ ] 目标机 `probe` 输出与发布版本一致；
- [ ] 双二进制路径已写入发布记录；
- [ ] 维护窗口/停机时间已确认；
- [ ] 回滚二进制与证书仍在原路径；
- [ ] 探针超时与版本不匹配已分开记录；
- [ ] 没有把 `UnsupportedVersion` 当成网络错误重试。

## 5. 验收

```bash
# 编译探针
cargo build -p opsdesk-lan --bin lan_probe --offline

# 同版本目标：应打印 PROBE version=
cargo run -p opsdesk-lan --bin lan_probe -- probe --addr 127.0.0.1:9443 --ca certs/ca.crt

# 不同版本目标：应非零退出，错误含 UnsupportedVersion
```

代码层仍由 `aerlyn-wire` 的 `ClientConfig.version` / `ServerConfig.version` 单值控制；本策略不改变 wire。

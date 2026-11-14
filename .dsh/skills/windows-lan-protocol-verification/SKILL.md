---
name: windows-lan-protocol-verification
description: Verifies a network protocol skeleton (QUIC/TCP handshake, frame stream, RTT, input injection) between two real Windows machines instead of loopback — static-CRT release build, scp distribution, --idgen fingerprint exchange, service started over ssh + Start-Process, program-level firewall rules, JSON metrics, negative trust-boundary cases, per-process logs, first-frame-IDR fixes, SendInput 0/ACCESS_DENIED bisection, soak sampling with ssh timeouts, and rule cleanup. Use when the user says "只在回环跑过"、"两台 Windows 机器之间实测"、"真机实测握手/RTT"、"验证封 UDP 后自动降到 TCP"、"LAN 实测协议骨架"、"SendInput 返回 0 / ACCESS_DENIED"、"远端注入没生效"、"首帧不是 IDR 黑屏"、"soak CSV 只有表头"、"agent 日志是空的"。
whenToUse: 需要把已在本机 loopback 通过的 Rust/C++ 网络程序推到两台 Windows 真机（开发机 + D1 + D2）上做端到端实测，产出可复现步骤与对比指标时使用；也用于「协议握手已通但注入/采集/日志在远端失效」这一类真机专属故障的定位。不用于单机调试（用 diagnosing-bugs）或只写代码（用 implement）。
version: 1.1.0
---

# Windows 局域网协议真机验证

把「只在回环跑过」的协议骨架推到两台 Windows 真机实测。核心纪律三条：**先分发再调用**、**每个动作都要有可回滚的清理句**、**失败先分层（部署 / 会话 / 权限）再改代码**。

## 占位符

| 占位 | 含义 |
|---|---|
| `DEV_HOST` | 开发机（本机 pwsh） |
| `D1` / `D2` | 被测 Windows 机器 IP |
| `USER` | 两端 SSH 账号 |
| `REMOTE_DIR` | 远端落地目录，如 `C:/Users/dev/ldesk/` |
| `SERVICE_EXE` / `CLIENT_EXE` | `ldesk-service.exe` / `ldesk-client.exe` |
| `PORT` | 测试端口，如 `32118` |
| `CFP` / `HFP` | 客户端 / 服务端指纹（64 hex） |
| `SVC_NAME` | 服务名，如 `LDeskService` |
| `LOG_DIR` | 远端日志目录，如 `C:\ProgramData\LDesk` |

## Steps

### 一、部署前置（每次真机轮次都重走，不假设上轮结果）

1. **探活 + 看防火墙状态**（两端分别执行）。远端输出必须合并 stderr 并 `Out-String`，否则内容会丢：

```powershell
foreach($ip in 'D1','D2'){
  "== $ip =="
  ssh -o BatchMode=yes -o ConnectTimeout=8 USER@$ip "netsh advfirewall show allprofiles state" 2>&1 | Out-String
}
```

任一台返回空/超时，先修连通性再往下走；不要拿「规则加了但服务连不上」当协议 bug。

2. **静态 release 构建（不可省 `+crt-static`）**。漏了这一步的 exe 在远端会以 `0xC0000135`（缺运行库）退出、`sc start` 报 **1053「服务没有及时响应启动或控制请求」**——这是部署坑，不是服务代码 bug。构建前先杀掉占用 exe 的进程，否则 cargo 报 `failed to remove file ...exe`：

```powershell
Get-Process ldesk-service,ldesk-client -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
$env:RUSTFLAGS='-C target-feature=+crt-static'
cd <PROJECT_DIR>
cargo build --release -p ldesk-service -p ldesk-client 2>&1 | Select-String -Pattern '^error|error\[|Finished' | ForEach-Object { $_.Line }
Get-ChildItem .\target\release\ldesk-*.exe | Select-Object Name,Length,LastWriteTime
```

3. **确认新代码真编进二进制**（字符串补丁常常「改对了源码、编的是旧 exe」）：

```powershell
$bytes = [IO.File]::ReadAllBytes('.\target\release\ldesk-service.exe')
$txt = [Text.Encoding]::UTF8.GetString($bytes)
"has marker: $($txt.Contains('<本轮新增日志片段>'))"
```

`False` 就重新构建再分发，不要拿旧二进制去解释远端现象。

4. **先建目录、再 scp 分发**（远端路径用正斜杠；同一批 exe 一次传完，D1/D2 各一次）：

```powershell
ssh -o BatchMode=yes USER@D1 "if not exist C:\Users\dev\ldesk mkdir C:\Users\dev\ldesk" 2>&1 | Out-Null
scp -o BatchMode=yes .\target\release\ldesk-service.exe .\target\release\ldesk-client.exe "USER@D1:REMOTE_DIR" 2>&1
scp -o BatchMode=yes .\target\release\ldesk-service.exe .\target\release\ldesk-client.exe "USER@D2:REMOTE_DIR" 2>&1
ssh -o BatchMode=yes USER@D1 "dir C:\Users\dev\ldesk" 2>&1 | Out-String
```

分发后**必须**用 `dir` 确认 exe 真在了（大小与本地一致），再进下一步。

5. **两端 `--idgen` 取指纹**。解析写成「先拼字符串再匹配，不匹配就 exit 1」：

```powershell
$s = ssh -o BatchMode=yes USER@D1 "C:\Users\dev\ldesk\ldesk-service.exe --idgen --identity C:\Users\dev\ldesk\s.bin" 2>&1 | Out-String
if($s -notmatch 'fingerprint:\s*([0-9a-f]{64})'){ "PARSE FAIL (service): $s"; exit 1 }
$HFP = $Matches[1]

$c = (ssh -o BatchMode=yes USER@D2 "C:\Users\dev\ldesk\ldesk-client.exe --idgen --identity C:\Users\dev\ldesk\c2.bin" 2>&1) -join "`n"
if($c -notmatch 'fingerprint:\s*([0-9a-f]{64})'){ "PARSE FAIL (client): $c"; exit 1 }
$CFP = $Matches[1]
"HFP=$HFP"; "CFP=$CFP"
```

6. **防火墙用程序级规则，不靠 netsh 端口规则**。实测里 `netsh` 的程序/端口规则**顶不掉**应用层拦截弹窗；`New-NetFirewallRule -Program <exe>` + 端口规则才生效。规则名带用途便于清理：

```powershell
$r = @'
New-NetFirewallRule -DisplayName 'LDesk-Test-Prog-UDP' -Direction Inbound -Program 'C:\Users\dev\ldesk\ldesk-service.exe' -Protocol UDP -Action Allow | Out-Null
New-NetFirewallRule -DisplayName 'LDesk-Test-Prog-TCP' -Direction Inbound -Program 'C:\Users\dev\ldesk\ldesk-service.exe' -Protocol TCP -Action Allow | Out-Null
New-NetFirewallRule -DisplayName 'LDesk-Test-Port-32118' -Direction Inbound -Protocol UDP -LocalPort 32118 -Action Allow | Out-Null
New-NetFirewallRule -DisplayName 'LDesk-Test-Port-32118-TCP' -Direction Inbound -Protocol TCP -LocalPort 32118 -Action Allow | Out-Null
'@
Set-Content -Path "$env:TEMP\fw.ps1" -Value $r -Encoding ASCII
scp -o BatchMode=yes "$env:TEMP\fw.ps1" "USER@D1:C:/Users/dev/fw.ps1" 2>&1 | Out-Null
ssh -o BatchMode=yes USER@D1 "powershell -NoProfile -ExecutionPolicy Bypass -File C:\Users\dev\fw.ps1" 2>&1 | Out-String
```

复杂脚本一律先落文件再 scp，避免远端内联引号地狱。

7. **ssh + Start-Process 远端后台起服务**，`--seconds` 限时自灭、stdout/stderr 重定向到远端文件，`--allow` 传客户端指纹：

```powershell
$remote = "C:\Users\dev\ldesk\ldesk-service.exe --serve --identity C:\Users\dev\ldesk\s.bin --allow $CFP --seconds 45 --port 32118 --frame-bytes 16384 --fps 20 > C:\Users\dev\ldesk\srv-32118.log 2>&1"
Start-Process -FilePath "ssh" -ArgumentList @("-o","BatchMode=yes","USER@D1",$remote)
Start-Sleep -Seconds 2
ssh -o BatchMode=yes USER@D1 "type C:\Users\dev\ldesk\srv-32118.log" 2>&1 | Out-String
```

### 二、协议指标与信任边界

8. **另一端跑客户端，解析 JSON 指标**（`handshake_ms / auth_ms / frames / keyframes / bytes / mbps / rtt_p50_ms / rtt_p95_ms` + `transport`）：

```powershell
$o = (ssh -o BatchMode=yes -o ConnectTimeout=8 USER@D2 "C:\Users\dev\ldesk\ldesk-client.exe --connect D1:32118 --identity C:\Users\dev\ldesk\c2.bin --pin $HFP --seconds 20 --frames 400" 2>&1) -join "`n"
$o
$json = [regex]::Match($o,'\{[\s\S]*?"rtt_p95_ms"[\s\S]*?\}').Value | ConvertFrom-Json
$json | Select-Object handshake_ms,auth_ms,frames,keyframes,mbps,rtt_p50_ms,rtt_p95_ms
```

解析失败就先打印原始输出定位，不要让空对象进入对比表。

9. **反例 1：错误 pin**（服务端 `--allow` 保持正确，客户端喂错指纹）→ 预期握手中止、无指标 JSON。

10. **反例 2：未授权客户端**（服务端**不写** `--allow`）→ 预期会话建立前被挡、客户端非零退出。

```powershell
# 两次反例都在同一端口重跑，各起一次服务、各收一次客户端退出码
$rc = $LASTEXITCODE; "case exit=$rc"
```

11. **TCP 兜底用例：只加 TCP 规则、故意不加 UDP**，模拟现场封 UDP，观测 `auto → tcp` 降级：

```powershell
ssh -o BatchMode=yes USER@D1 "netsh advfirewall firewall add rule name=LDesk-Test-TCP-32132 dir=in action=allow protocol=TCP localport=32132" 2>&1 | Out-Null
"tcp rule added (udp intentionally NOT added)"
# 客户端 --transport auto，预期输出 transport: tcp 且握手耗时包含 UDP 超时/降级成本
```

### 三、画面为空 / 日志为空

12. **先判定有没有用户会话**。重启后的无头 VM 停在登录界面 → `qwinsta` 只有 `services 0` / `console 1` 无用户 → 采集线程刷 `grab failed`、`frames=0`。恢复「有桌面的现场状态」：

```powershell
$q = @'
qwinsta
Get-CimInstance Win32_LogonSession | Where-Object { $_.LogonType -eq 2 -or $_.LogonType -eq 10 } | Select-Object LogonId,LogonType | Format-Table -AutoSize
'@
Set-Content -Path "$env:TEMP\qs.ps1" -Value $q -Encoding ASCII
scp -o BatchMode=yes "$env:TEMP\qs.ps1" "USER@D1:C:/Users/dev/qs.ps1" 2>&1 | Out-Null
ssh -o BatchMode=yes USER@D1 "powershell -NoProfile -ExecutionPolicy Bypass -File C:\Users\dev\qs.ps1" 2>&1 | Out-String
```

```powershell
$k = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Set-ItemProperty -Path $k -Name AutoAdminLogon   -Value '1'  -Type String
Set-ItemProperty -Path $k -Name DefaultUserName -Value 'dev' -Type String
Set-ItemProperty -Path $k -Name DefaultPassword -Value 'dev' -Type String
ssh -o BatchMode=yes USER@D1 "shutdown /r /t 0" 2>&1 | Out-Null
```

重启后等 SSH 端口回来（`Test-NetConnection -Port 22` 轮询），再 `qwinsta` 确认 `console dev 1 Active`。

13. **日志改成每进程一文件**。旧的 `agent.log` 会被旧进程句柄独占 → 新进程写不进去、日志「经常是空的」。改成 `agent-<pid>.log` 并以共享方式打开：

```rust
// 文件命名：dir.join(format!("agent-{}.log", std::process::id()))
// 打开方式必须带 share：FILE_SHARE_READ | FILE_SHARE_WRITE
```

读日志时按时间取最新一个：

```powershell
$s = @'
$f = Get-ChildItem C:\ProgramData\LDesk\agent-*.log | Sort-Object LastWriteTime -Descending | Select-Object -First 1
"file=$($f.Name) size=$($f.Length)"
Get-Content $f.FullName -TotalCount 14
'@
Set-Content -Path "$env:TEMP\lg.ps1" -Value $s -Encoding ASCII
scp -o BatchMode=yes "$env:TEMP\lg.ps1" "USER@D1:C:/Users/dev/lg.ps1" 2>&1 | Out-Null
ssh -o BatchMode=yes USER@D1 "powershell -NoProfile -ExecutionPolicy Bypass -File C:\Users\dev\lg.ps1" 2>&1 | Out-String
```

### 四、首帧不是 IDR（连上就黑屏）

14. **判据**：host 日志 `first frame: ... keyframe=false` 且客户端 5 秒内 `frames=3 keyframes=0` → 不是锁屏，是关键帧请求时机错了。

15. **两端都改**：
   - 会话建立即 `request_keyframe()`（不要等客户端定时发 ForceIdr）；
   - pipeline 改成「先看需求、真正发出帧才消费」——静屏空转不得把请求吞掉；
   - 控制消息不要写在 `select!` 分支里 `read_msg`（每轮都会取消并重建 future，半读的帧被丢弃）：改成独立任务读控制流 + channel 交给主循环；
   - 控制流不稳时把 `Stats` 走视频流（`VideoMsg::Feedback`），帧一定到得了。

16. **验证**：`keyframes>0`、`idr_recovery_ms` 有值（数十~数百 ms）、`--decode` 出图后 `read_image` 看真实桌面。

### 五、注入 SendInput 返回 0 / ACCESS_DENIED（二分定位）

17. **打开诊断日志**（每个注入动作都打一行，含线程桌面/窗口站/完整性/前台窗口）：

```rust
log::info!("SendInput -> {sent} last_err={err} cursor {before:?} -> {after:?} desktop={d} winsta={w} il={il} fg=pid={pid} title={title:?}");
```

```
SendInput -> 0 last_err=5 cursor (960,540)->(960,540)
  desktop=Default  winsta=WinSta0  il=Medium(0x2000)  fg=pid=4832 title="..."
```

`desktop/winsta` 正常即排除「绑错桌面」，剩下就是**权限/线程**两类。

18. **二分：把「派生方式」和「注入线程」拆成两个变量**，加一个 `--inject-selftest`（A 主线程直跑 / B `Start-Process` 派生 / C 专用注入线程），同一进程内各跑一次：

```powershell
$exe=".\target\release\ldesk-service.exe"
"== A: 直接在 shell 里跑 =="
& $exe --inject-selftest 2>&1 | Select-Object -First 2
Start-Sleep -Milliseconds 300
"== B: Start-Process + 重定向 =="
$p1 = Start-Process -FilePath $exe -ArgumentList @("--inject-selftest") -PassThru -NoNewWindow -RedirectStandardOutput "$env:TEMP\it-b.log"
$p1.WaitForExit(); Get-Content "$env:TEMP\it-b.log" -Tail 4
"== C: 注入线程内 =="
& $exe --inject-selftest --inject-thread 2>&1 | Select-Object -First 3
```

判读：**主线程 `SendInput -> 1`、注入线程 `SendInput -> 0 last_err=5`** → 问题收敛到线程内那段「先切桌面」的代码，不是服务派生方式，也不是 UIPI（前景提权窗口只是叠加因素）。

19. **根因判据**：注入线程里若每次调用前都 `OpenInputDesktop` + `SetThreadDesktop`，且权限只申请了 `DESKTOP_SWITCHDESKTOP`（`0x0100`），该线程之后的 `SendInput` 会被拒（`last_err=5`）。日志里对应的报错是 `bind input desktop failed: OpenWindowStationW: 拒绝访问 (0x80070005)`。

20. **修法：先注入，失败再切桌面重试**，切桌面时用 `READ|WRITE|SWITCH`（`0x0101|0x0080`，即 `DESKTOP_READOBJECTS|DESKTOP_WRITEOBJECTS|DESKTOP_SWITCHDESKTOP` = `0x0181`）：

```rust
const ACCESS: u32 = 0x0181; // READ | WRITE | SWITCH
// 1) 先直接 SendInput；sent==0 时才 OpenInputDesktop(ACCESS) + SetThreadDesktop + 重试一次
// 2) 删掉 inject_loop 里残留的「每次先切桌面」老代码
```

成功判据：`SendInput -> 1`（`last_err` 可能是 0 或 87，均表示事件已入队）且**光标坐标发生变化**（如 `(299,299) -> (899,499)`）。

21. **部署注入修复后复验**（不要只看本机 selftest）：

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build --release -p ldesk-service 2>&1 | Select-String -Pattern '^error|Finished' | ForEach-Object { $_.Line }
scp -o BatchMode=yes .\target\release\ldesk-service.exe "USER@D1:REMOTE_DIR" 2>&1 | Out-Null
ssh -o BatchMode=yes USER@D1 "taskkill /f /im ldesk-service.exe 2>nul & timeout /t 2 >nul & sc start SVC_NAME" 2>&1 | Out-Null
& .\target\release\ldesk-client.exe --connect D1:PORT --identity "$env:TEMP\c2.bin" --seconds 8 --pointer 700,500 --send-run notepad 2>&1 | Select-Object -Last 1
```

终局判据：远端 `agent-*.log` 出现 `SendInput -> 1`，且**目标机上真的多出一个 `notepad.exe`，SessionId=1**（`Get-CimInstance Win32_Process -Filter "Name='notepad.exe'" | Select ProcessId,SessionId,CreationDate`）。

### 六、长跑与收尾

22. **soak 采样必须给 ssh/scp 超时**。CSV 只有表头、后台 job 无输出 = 第一条 `ssh` 无 `-o ConnectTimeout` 卡死，整轮循环堵在那：

```powershell
Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'ldesk-client*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Remove-Item spike\m3\soak24h.csv -ErrorAction SilentlyContinue
# 重开时每条远端调用都带：ssh -o BatchMode=yes -o ConnectTimeout=5 USER@D1 "..."
```

先 `job_kill` 旧 job 再重开；重开后验证「新行确实在追加」——读最后 3 行或看行数增长：

```powershell
Start-Sleep -Seconds 130
Get-Content spike\m3\soak24h.csv | Select-Object -Last 3
"rows=$((Get-Content spike\m3\soak24h.csv | Measure-Object -Line).Lines)"
```

23. **远端停服务用 `taskkill`，不要用 `sc stop`**。`sc stop` 在这类环境会阻塞到 300s 并被转成后台 job（随后只能 `job_kill`）：

```powershell
ssh -o BatchMode=yes -o ConnectTimeout=8 USER@D1 "taskkill /f /im ldesk-service.exe 2>nul & echo ok" 2>&1 | Out-String
```

任何 `ssh` 调用都带 `-o ConnectTimeout=8`；一旦转成后台 job 且 `job_output` 无输出，直接 `job_kill` 换路子，不要连等。

24. **资源不可达时换对照面**。D1 SSH 失联/卡死时，改为在 `DEV_HOST`（有真实控制台）装同样的服务做对照，把「服务派生方式」与「虚拟机无头」两个假设分开——这一步往往直接给出结论。

25. **落验证记录**：一张多环境对比表（本机回环 / DEV_HOST→D1 / D1→D2 QUIC / D1→D2 TCP 兜底 / 注入复验），列 `握手 / Hello→AuthOk / frames / keyframes / mbps / rtt_p50 / rtt_p95 / idr_recovery`，并单列「未覆盖项」。

26. **清理测试规则并核对**：

```powershell
foreach($n in 'LDesk-Test-Prog-UDP','LDesk-Test-Prog-TCP','LDesk-Test-Port-32118','LDesk-Test-Port-32118-TCP','LDesk-Test-TCP-32132'){
  ssh -o BatchMode=yes USER@D1 "netsh advfirewall firewall delete rule name=$n" 2>&1 | Out-Null
}
ssh -o BatchMode=yes USER@D1 "netsh advfirewall firewall show rule name=all" 2>&1 | Out-String | Select-String -Pattern 'LDesk-Test'
```

无残留匹配才算清理完成；若 `--seconds` 已到点，再 `taskkill` 掉残留进程。

27. **收尾门禁**：`cargo build --workspace` + `cargo test --workspace` 全绿才算这一轮验证成立（示例项目 14 个 `test result: ok`）。

## Pitfalls

- **`$Matches` 空索引**：直接把 `(& exe ...)` 的结果丢给 `-match` 时，输出是数组、匹配失败会静默拿到空值。一律先 `(... ) -join "`n"` 或 `Out-String` 收成单个字符串，`-notmatch` 时打印原文并 `exit 1`。
- **远端内联 PowerShell 的引号地狱**：`ssh HOST "...powershell 带嵌套引号..."` 会被远端解析器吃掉，报「不是内部或外部命令」。远端只发单条、无嵌套引号的原生命令（`netsh` / `dir` / `mkdir` / `taskkill` / 带 `>` 重定向的 exe 调用），复杂逻辑先 `Set-Content` 落文件再 `scp` 过去执行。
- **版本 0xC0000135 / 服务 1053**：远端 exe 手动 `--version` 以 `-1073741515` 退出就是漏了 `+crt-static`。每次部署前把 `$env:RUSTFLAGS` 显式设一遍（新开 shell 会丢），并把「构建 → 校验 marker → scp → dir」当成固定四连。
- **`cargo` 报 `failed to remove file ...exe`**：目标是运行中。先 `Stop-Process`，等 2 秒再 build。
- **编的是旧二进制**：靠字符串补丁改代码时，用 `[IO.File]::ReadAllBytes` + `Contains('新日志片段')` 确认；`False` 说明这轮构建没带上，别再解释远端现象。
- **静态 CRT 改完却没重启服务**：`sc start` 前先 `taskkill /f /im ldesk-service.exe`，否则服务文件被占用覆盖失败或跑的还是旧实例。
- **`sc stop` 挂住**：转后台 job 且无输出时 `job_kill`，改用 `taskkill /f /im`；所有 `ssh` 带 `-o ConnectTimeout=8`。
- **把防火墙/端口问题误判成协议 bug**：连接失败先看远端 `srv-<PORT>.log` 与规则是否真加上；`netsh` 端口规则顶不掉应用层拦截时换 `New-NetFirewallRule -Program <exe>`。
- **日志为空被当成「没写日志」**：旧进程句柄独占 `agent.log`。改 `agent-<pid>.log` + `FILE_SHARE_*`，读时按 `LastWriteTime` 取最新。
- **重启后无用户会话**：采不到桌面就 `qwinsta` 看是不是停在登录界面，用 `AutoAdminLogon/DefaultUserName/DefaultPassword` 恢复现场再测。
- **把 `last_err=5` 归因成 UIPI 就收手**：UIPI 只是叠加因素；用 `--inject-selftest` 的 A/B/C 三路把「派生方式 / 线程」拆开，真正的判据是「主线程成功、注入线程失败」。
- **切桌面只申请 SWITCH**：`0x0100` 不足以让该线程后续注入，必须 `0x0181`（READ|WRITE|SWITCH），且策略改成「先注入、失败再切」。
- **`windows` crate 0.62 的句柄类型**：`HDESK`/`HWINSTA` 不能 `From` 到 `HANDLE`，要显式 `map(|h| HANDLE(h.0))`；否则会连报一串 `E0277/E0308`。
- **PowerShell 字符串替换打断 `use` 语句**：替换后报 `unknown start of token: ***`，回读行区间（`(Get-Content f)[40..50]`）修 import，不要盲目再 Replace。
- **同一函数插了两次 `let mut last_stats`**：多次字符串补丁会重复声明。按行区间 `Select-String -Pattern 'let mut last_stats'` 检查后删重复。
- **`read_msg` 写在 `select!` 分支里**：每轮循环取消重建 future，半读帧被丢弃、控制消息「偶尔」才到。改独立任务 + channel；控制流不稳时把 `Stats` 塞进视频流。
- **只测正例**：不跑「错 pin」「无 --allow」两条反例，就无法证明信任边界在会话建立前生效。
- **soak 只有表头**：第一条无超时的 `ssh` 卡死整轮循环。`job_kill` → 清残留客户端 → 带 `ConnectTimeout` 重开 → 读末行确认增长。
- **拿单机成功当远端成功**：注入修复必须部署到 D1 复验（`SendInput -> 1` + 光标变化 + 目标机出现 Session 1 的 notepad）。
- **清理漏项**：加了 5 条规则只删 2 条等于给下一个人留坑；清理按规则名逐条删并按名 grep 复核。

## Verification

- 正例：客户端输出含 `transport: quic`，JSON 里 `frames` 等于请求帧数、`rtt_p95_ms` 有值；服务端日志有握手/AuthOk 记录。
- 反例：错误 pin 与无 `--allow` 两例均无指标 JSON 产出、客户端非零退出，服务端日志出现拒绝原因。
- TCP 兜底：只加 TCP 规则时输出 `transport: tcp`，且 `handshake_ms` 明显高于同链路 QUIC（含降级/TLS 成本）。
- 画面：`first frame` 带 `keyframe=true`，`keyframes>0`，`idr_recovery_ms` 有值，`--decode` 出的图能看到真实桌面。
- 注入：本机 `--inject-selftest` 主线程与注入线程均 `SendInput -> 1`；D1 上协议注入后光标坐标改变，且 `notepad.exe` 出现在 Session 1。
- 部署：远端 `exe --version` 正常退出（不以 `-1073741515` 结束），`sc query SVC_NAME` 为 `RUNNING`，`agent-*.log` 有本进程名文件在增长。
- soak：CSV 行数持续增长（不是只有表头），每行含 `host_rss_mb/host_handles/client_rss_mb/client_handles`。
- 对比表五列（回环 / DEV→D1 / D1→D2 QUIC / D1→D2 TCP / 注入复验）指标齐全，未覆盖项显式列出。
- 清理后 `netsh advfirewall firewall show rule name=all` 中搜不到 `LDesk-Test`；远端无残留 exe 进程；`cargo build --workspace` 与 `cargo test --workspace` 全通过。

# 实验环境（两台 Win10 虚拟机）

> 用于 S2/S3/S4 的真机验证。**本文件含凭据，仅本地实验环境，勿外传。**

## 1. 机器

| 代号 | 地址 | ssh | 用户名 / 密码 | 说明 |
|---|---|---|---|---|
| D1 | `192.168.99.191` | `:22` | `dev` / `dev` | 与被控端对照测试用 |
| D2 | `192.168.99.230` | `:22` | `dev` / `dev` | Win10 克隆机（验证"换机器不变 IP"这类边界） |

两台都是 Windows 10 虚拟机，已在 2026-11-15 验证 `:22` 可连。

## 2. 自动化登录（一次性准备）

本机没有 `plink`/`sshpass`，`ssh` 走交互密码。为了后续脚本免密，先生成了一把实验专用密钥：

```
私钥: %USERPROFILE%\.ssh\aerlyn_lab
公钥: %USERPROFILE%\.ssh\aerlyn_lab.pub   (注释 aerlyn-lab)
```

在**每台虚拟机**上执行一次下面命令（会提示输入密码 `dev`）：

```powershell
ssh dev@192.168.99.191 "powershell -NoProfile -Command \"New-Item -ItemType Directory -Force -Path $env:USERPROFILE\.ssh | Out-Null; Add-Content -Path $env:USERPROFILE\.ssh\authorized_keys -Value 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEoTShPWDbk/GNKpv5Qm/RG3n1Fb8XYQyFl97EACbWMs aerlyn-lab'\""
```

D2 同理（把 IP 换掉）。装好后自检：

```powershell
ssh -i $env:USERPROFILE\.ssh\aerlyn_lab -o BatchMode=yes dev@192.168.99.191 "hostname"
```

能打印主机名即免密成功。

## 3. 分发测试用什么文件

| 用途 | 大小 | 理由 |
|---|---|---|
| 快速冒烟 | 10 MB | 单台几十秒，先确认链路通 |
| 真实规模 | **500 MB** | 对应"每月一次、50 台、安装包"的真实大小 |
| 小文件批量 | 100 × 10 KB | 验证小文件不再出现"6.4 秒收尾"那种拖尾（LDesk 实测过串行 32.5 s → 并行 6.4 s） |

## 4. 速率基线（LDesk 旧项目实测，作为对照）

| 场景 | 数值 |
|---|---|
| 回环 200 MB，`--rate 4` | 3.62 MB/s |
| 回环 200 MB，无限速 | 196 MB/s |
| D1 实际链路 | 0.5–0.8 MB/s（决策 D2 的并发上限就按这条链路定的） |

## 5. 测试前必须确认

1. **被控端有交互用户登录**（否则 `%USERPROFILE%` 走兜底 `C:\LDesk\inbox`——这正是预检要覆盖的分支）；
2. 目标盘剩余空间 ≥ 文件大小 × 1.2；
3. 两台机器的时钟不要差太多（日志对时序有用）。

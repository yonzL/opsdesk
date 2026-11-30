# 构建

[← 返回产品文档](README.md)

在 Windows 上从源码构建两个可执行文件：控制端 `opsdesk-client.exe` 与被控端 `opsdesk-host.exe`。它们是两个独立的 crate，打包由 `tools/package.ps1` 产出一个 zip，安装与卸载由 zip 里的 `1-install-host.bat` / `1-uninstall-host.bat`（受控端）与 `install-client.bat` / `uninstall-client.bat`（控制端）完成（见[部署](deploy.md)）。仓库是 cargo workspace，没有构建脚本。

## 依赖

| 项 | 要求 | 说明 |
|---|---|---|
| Rust | **1.85 或更新**，edition 2021 | `Cargo.toml` 的 `rust-version` 是硬门槛 |
| 工具链 | MSVC（`x86_64-pc-windows-msvc`） | 依赖 Windows Media Foundation 与 Win32；GNU 工具链不适用 |
| C 编译器 | VS Build Tools（含 MSVC） | `quinn` / `aws-lc` 一类依赖要编译 C |
| 注册表访问 | crates.io 或镜像 | 依赖不随仓库提供（无 `vendor/`），`Cargo.lock` 已提交，版本锁死 |

GUI 依赖只有一栈，版本锁定在 workspace 级：

```toml
gpui-kit = "=0.10.0"
gpui-component = "=0.10.0"
```

读旧文档时注意：仓库 README 的“技术栈（锁定）”一节写的是 `0.9.1`，那是上一轮的数字；**以 `Cargo.toml` 的 `0.10.0` 为准**。`=0.10.0` 的 `=` 是硬钉——`0.10.x` 的小版本升级也可能改布局 API，不要放开成 `^0.10`。

离线或内网构建时配置镜像（README 记的是 USTC 源）：

```toml
# %USERPROFILE%\.cargo\config.toml
[source.crates-io]
replace-with = "ustc"

[source.ustc]
registry = "sparse+https://mirrors.ustc.edu.cn/crates.io-index/"
```

## 构建

界面在 `opsdesk-ui` 里，由 `opsdesk-client-app` 的可选 feature `ui` 拉起（注意包名：`opsdesk-client` 是链路 crate，没有这个 feature）。不带 `--features ui` 构建出来的是**只有 CLI 子命令**的可执行文件——这常常是“双击没反应”的原因。

```bash
# 日常开发：带界面的 debug 构建
cargo build -p opsdesk-client-app --features ui

# 直接跑
cargo run -p opsdesk-client-app --features ui

# 分发现场用的 release（静态 CRT，目标机不需要 VC 运行库）
RUSTFLAGS='-C target-feature=+crt-static' cargo build -p opsdesk-client-app --features ui --release

# 被控端（独立 exe，同样必须静态 CRT）
RUSTFLAGS='-C target-feature=+crt-static' cargo build -p opsdesk-host-app --release
```

release profile 在 workspace 里定死：`lto = "thin"`、`codegen-units = 1`、`panic = "abort"`、`strip = "symbols"`。结果是单文件、体积小、崩溃直接终止（`panic = abort` 意味着**没有 unwind 兜底**，任何 `panic` 都结束进程，所以 UI 侧的“铁律”不是风格问题而是稳定性问题）。

`dev` profile 用 `opt-level = 1`，依赖用 `opt-level = 3`：编译快，但 gpui 和编解码依赖仍然跑得动。

产物在 `target\debug\` 或 `target\release\`。控制端 `opsdesk-client.exe` 可以单独拷走——静态链接，不依赖同目录的 DLL（`aerlyn-wire` 等库都链进去了）。被控端是独立的 `opsdesk-host.exe`（包名 `opsdesk-host-app`），GUI 客户端不再兼做被控端。**debug 版拷到干净机器会报 `0xC0000135 STATUS_DLL_NOT_FOUND`（缺 VC++ 运行库），跨机一律用静态 CRT 的 release 版。**

## 测试与检查

```bash
# UI 层（当前 173 个单测）
cargo test -p opsdesk-ui --lib

# 协议与传输
# 协议库 aerlyn-wire 不在本仓库，它的单测在协议库自己的仓库里跑：
#   git clone git@github.com:yonzL/Aerlyn.git && cargo test        （在协议库目录内）
cargo test -p opsdesk-net

# 整个 workspace
cargo test --workspace
```

`cargo test --workspace` 在 2026-11-21 的实测是 **307 passed / 1 failed / 3 ignored**；那 1 个失败与 3 个 ignored 的来龙去脉见[开发与测试](README.md)与 [`docs/51`](../archive/51-aerlyn-wire-implementation-status.md)。提交前至少跑 UI 层与 `opsdesk-net` 的测试，因为这两块是本项目最容易悄悄改坏的地方（协议库 `aerlyn-wire` 不在本仓库，它的测试在它自己的仓库里跑）。

## 常见报错

| 现象 | 原因 | 处理 |
|---|---|---|
| `error: failed to select a version for gpui-kit` | 镜像没有 0.10.0 或本地缓存是旧的 | 换回 crates.io，或 `cargo update -p gpui-kit --precise 0.10.0` |
| 链接阶段报 `LNK1104` / 找不到 `WindowsApp.lib` | MSVC 组件不全 | 装全 VS Build Tools 的“Desktop development with C++” |
| 双击 exe 无窗口 | 没带 `--features ui` | 用带 feature 的命令重新构建 |
| 启动即退出、日志最后一行是 `panic` | `panic = abort`，无 unwind | 看 `logs\opsdesk-client.<日期>.log`；`RUST_LOG=debug` 重跑 |
| `cargo test` 卡在 `opsdesk-lan` | 该 crate 只有 `lan_probe` 二进制，测试要起真机/端口 | 只跑需要的那几个 `-p` |

## 交叉编译？

**不做。** 被控端要抓屏、注入 `SendInput`、用 Media Foundation，这些都没有 Linux 实现；控制端界面用 gpui，也没有 Linux 后端在本仓库里验证过。要加 Linux 支持，先改架构，不是在构建参数里加个 target。

下一篇：[开发与测试](README.md)。
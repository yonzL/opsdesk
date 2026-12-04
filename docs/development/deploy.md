# 部署

[← 返回产品文档](README.md)

这套产品没有服务器要部署。要在现场铺开的只有两样：每台工控机上一个**被控端**，运维电脑上一个**控制端**。两端各有自己的可执行文件，装在**同一个安装包**里；被控端的角色与密钥在**安装时**就配好，装完即常驻。

## 发布包长什么样

`tools\package.ps1` 产出 `dist\opsDesk-<版本>-win64.zip`（压的是目录内容，解压不会再套一层），解开就是安装目录：`opsdesk-client.exe`、`opsdesk-host.exe`、`ffmpeg\ffmpeg.exe`、`README.txt`，以及五个脚本：

| 脚本 | 用在 | 做什么 |
|---|---|---|
| `0-gen-default-keys.bat` | **运维机**（跑一次） | 生成 `keys\defaultControl.*` / `defaultMonitor.*`；只把两个 `.pub` 拷进分发目录，私钥留在运维机 |
| `1-install-host.bat` | 被控端 | 检查控制公钥（缺了退出 7）→ 合并授权文件 → 把目录 owner 与 DACL 收紧到 `Administrators` / `SYSTEM` → `sc create/start` → 按程序加防火墙规则 |
| `1-uninstall-host.bat` | 被控端 | 停服务 → 结束残留代理 → `sc delete` → 删两条防火墙规则 |
| `install-client.bat` | 控制端 | 把「连哪台被控端」写进目录，双击即连 |
| `uninstall-client.bat` | 控制端 | 清掉控制端的配置 |

为什么打成一个包：两端协议版本必须一起升（`proto_version 400`、ALPN `aerlyn/4`，不匹配直接拒连）。分开发很容易出现“工控机上是新的、运维电脑上是旧的”，表现成连不上而不是报版本错；同一个包也保证两端出自同一次构建。

被控端装完不出现界面，只注册一个服务；控制端只装界面程序。

生产部署是**人工把整个目录放好**，位置固定二选一：`C:\opsDesk\` 或 `D:\opsDesk\`（系统盘紧张就放 D 盘，两者行为完全相同）。同一台机器可以两端都装（联调时就这么用），但现场铺开时一台只装一个角色；被控端安装会把目录 ACL 收紧到 `SYSTEM` + `Administrators`，所以两端同机时控制端要放在另一个目录（非提权的普通会话打不开被控端那个目录）。

**不装到 `C:\Program Files\`**，原因有三条：

1. 被控端服务以 `LocalSystem` 跑，要把身份、证书、日志、收件箱写在自己旁边；
2. 运维现场要能进去看日志、改配置、换证书，Program Files 的虚拟化会让人找不到文件；
3. 卸载只注销服务与防火墙规则，程序目录、`keys\`、`state\` 保留（要彻底清掉才手工删目录）。

## 被控端：绿色安装（三个脚本）

包解开就是安装目录，不写注册表卸载项、不装 VC++ 运行库、不拷到 `Program Files`。三个脚本按名字排序执行：

| 脚本 | 做什么 | 何时跑 |
|---|---|---|
| `0-gen-default-keys.bat` | **在运维机上跑一次**：生成 `keys\defaultControl.*` 与 `keys\defaultMonitor.*`。私钥留在那台机器，只把两个 `.pub` 拷进分装目录的 `keys\` | 首次准备发布包时（要换一把就重跑） |
| `1-install-host.bat` | 检查控制公钥（缺了退出 7）→ 合并授权文件（退出 9）→ 把目录 ACL 收紧到 `SYSTEM` + `Administrators`（退出 8）→ `sc create/start` → 按程序加防火墙规则 | 每台受控机一次，需管理员 |
| `1-uninstall-host.bat` | 停服务 → 结束残留代理 → `sc delete` 并复核 → 删防火墙规则（两条现行规则 + 1.1.0 时代的两条旧名） | 需要下线时，需管理员 |

安装**不写** `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall`，因为这不是"装软件"，只是"注册一个服务"。程序目录、`keys\`、`state\`（含审计日志）在卸载时全部保留，要彻底清掉就手工删目录。

### 授权文件在 `keys\` 里，发布包只带公钥

```
keys\
  defaultControl.pub             运维机用 0-gen-default-keys 生成后拷进来的（安装时自动授权）
  defaultMonitor.pub             同上，可选
  control_authorized_keys        控制端可用的公钥（安装脚本创建/更新）
  monitor_authorized_keys        监视端可用的公钥
  README.txt                     说明
```

私钥（`defaultControl.key` / `defaultMonitor.key`）**不随包分发**：同一份包铺到 200 台，里面带的就是同一把控制私钥，而且它会在每台的安装目录里存一份——拿到包的人或本机任何能读目录的人都能控制整个机队。现在只在运维机上生成，只把 `.pub` 分发下去。

> `0-gen-default-keys` 会写到它自己所在的 `keys\`。所以把它放在一个**单独目录**里跑（不要在分发包目录里跑），或者跑完把两个 `.key` 移出去；分发目录里留着私钥时，`1-install-host.bat` 会在第 1 步打印警告（不阻断：已经在跑的机器 `keys\` 里本来就有旧包留下的 `.key`），打包脚本 `package.ps1` 则会在发现 `.key` 时直接报错。

打包时也可以直接带上：`tools\package.ps1 -ControlPub D:\keys\defaultControl.pub`。

`1-install-host.bat` 用 `opsdesk-host.exe --authorize <文件> --add <pub>` 做**按指纹换行**：

* 指纹属于 `defaultControl` / `defaultMonitor` → 删掉旧行；
* 其余行原样保留——手工粘进来的第三方公钥、`#` 注释、空行都不动；
* 最后追加本次的公钥行。

所以重跑 `0-gen-default-keys` 换掉默认密钥之后，再跑一次安装脚本就把旧公钥的行换掉了，第三方公钥不受影响。

目录权限在授权写完**之后**收紧：先把 owner 换成 `Administrators`（`icacls /setowner`，因为 NTFS 的 owner 永远隐含 `WRITE_DAC`，不换的话原来的创建者能把自己再加回去），再 `icacls "<目录>." /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F /T`；任一步失败就中止。`state\` / `inbox\` / `logs\` 由服务或代理创建时继承这套 ACL。

> 收紧之后，**非提权**的普通会话（包括 UAC 过滤令牌下的本地管理员）打不开这个目录。同一台机器既装被控端又跑控制端时，控制端要放在另一个目录。

退出码：`2` 找不到 exe、`4` 注册服务失败、`5` 不是管理员、`6` 服务没起来、`7` 没有控制公钥、`8` 收紧 owner/ACL 失败、`9` 写授权文件失败、`11` 防火墙规则加不上——分发工具按非零即失败处理。

## 被控端：两个用户与授权（1.2.0 起）

被控端上的 **control / monitor 是两个用户**，各自的公钥写在各自的文件里：

```
<exe>\keys\control_authorized_keys   一行一把，能操作
<exe>\keys\monitor_authorized_keys   一行一把，只能看
```

每行是 `ssh-ed25519` 加公钥，与 `~/.ssh/authorized_keys`
同理：钥匙放进哪个用户的文件，它就拥有那个用户的权限。解析容忍 `#` 注释、行首选项与别家算法
的行（跳过不报错），所以从别处整段粘进来不会让服务起不来。

安装时这两份文件来自包里的 `keys\defaultControl.pub`（以及存在时的 `defaultMonitor.pub`），安装脚本把它们写进去——“装完就能连”指的就是**这一把**。用 `install-client.bat` 或设置窗另生成的控制密钥不在这两份里，要自己追加（见下面“加人分三步”）；没追加的连接会被被控端拒绝（`known-issues` 第 8 条）。

加人分三步：

```bat
REM 1) 控制端生成命名密钥对（设置 → 密钥 → 输入 controller → 生成命名密钥对）
REM    得到 keys\controller.key 与 keys\controller.pub
REM 2) 把公钥那一行追加到被控端对应用户下
REM    1-install-host.bat 也可以用 --authorize 按指纹换行
<exe>\opsdesk-host.exe --authorize C:\opsDesk\keys\control_authorized_keys --add C:\opsDesk\keys\controller.pub
REM 3) 重启服务让它重读（或在服务管理器里重启 opsdesk-host）
sc.exe stop opsdesk-host & net start opsdesk-host
```

同一把钥匙写进两个用户的文件会被拒绝启动（一个人不能既是控制又是监视）。命令行上的
`--control` / `--monitor` 仍然有效，与 `authorized_keys` **合并**而不是覆盖。

## 被控端：安装时配置（早期设计稿，尚未实现）

> 下面这张表描述的是一页式安装向导（`opsDeskSetup-*.exe`），目前发布包里**没有**这个程序。
> 现在安装被控端用 `1-install-host.bat`（见「一条命令装完」一节）。
> 表格保留是为了记录目标形态，不要照着它操作。


被控端没有界面，所有参数在安装向导的一页里填完，装完即生效：

| 安装页字段 | 作用 | 缺省 |
|---|---|---|
| **控制公钥指纹** | 绑成 `control` 角色：允许画面 + 键鼠 + 文件收发 | 空（必填才允许控制接入） |
| **监视公钥指纹** | 绑成 `monitor` 角色：只允许画面 | 空（允许只做监视时必填） |
| **收件目录** | 分发落点（inbox），不存在会创建 | `<exe>\inbox`（即 `C:\opsDesk\inbox`） |
| **监听端口** | QUIC 入站端口（UDP） | `21118` |
| **安装为 Windows 服务** | 以 `LocalSystem` 常驻，开机自启（决策 K5） | 勾选 |
| **添加防火墙规则** | 安装程序加程序级入站规则 | 勾选 |

三条硬规则在安装页就生效：

1. **两把公钥必须不同**。两个指纹填成一样时向导不放行——同一个人既能控制又能监视，等于没有角色（决策 K1）。
2. **指纹必须来自控制端**。安装前先在控制端“生成密钥”并抄出指纹；工控机上不生成密钥，也不存私钥。
3. **不上网校验**。指纹只是字符串，安装程序不联网、不查 CA；填错的表现是“连不上/被拒”，不是证书错误。

改配置不必重装：重跑安装程序到配置页，或直接改被控端配置文件后重启服务。**配置文件与服务同一套字段**，安装向导只是它的图形化写入器。

## 批量铺 50 台（没有向导式静默参数）

发布包里没有安装向导，也就没有 `/S /ROLE=...` 这类开关。批量铺开就是两种做法：

1. **统一分发 + 每台跑一次脚本**：把解开的目录拷到 `C:\opsDesk`（共享目录、组策略开机脚本或分发工具都行），然后在管理员上下文执行

   ```bat
   C:\opsDesk\1-install-host.bat
   ```

   控制公钥来自 `keys\defaultControl.pub`（随包分发的只有公钥）。失败就看退出码：`4` 注册服务失败、`7` 缺公钥、`8` 收紧 owner/ACL 失败、`9` 写授权失败，都是“没装上”。`11` 不一样：它发生在服务已注册并启动、ACL 已收紧之后，只是防火墙规则加不上——主机**装上了但连不上**；分发工具不能把它记成“没装上”，要修好规则后重跑（重跑会先停已有的服务再建，不会留两份）。
2. **用 `opsdesk-host.exe --install-hint` 生成 `sc.exe` 命令**：打印出完整的 `sc create`（带 `--bind` / `--port` / `--state` / `--inbox`），复制到远程执行。

   `--install-hint` **不做**收紧 ACL 与授权，走这条路时得自己补：

   ```bat
   icacls "C:\opsDesk." /setowner *S-1-5-32-544 /T /C /Q
   icacls "C:\opsDesk." /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F /T /Q
   ```

两条路都要人手工绑授权：把控制端的 `keys\control.pub` 那一行追加到 `keys\control_authorized_keys`（或 `--authorize`）。服务命令行不再带 `--control`。

## 运行身份

被控端以 **Windows 服务、`LocalSystem` 身份**运行（决策 K5）。这不是洁癖：

- 只有系统身份才能抓 UAC 提权框、锁屏和登录界面；
- 只有服务才能在没人登录时继续工作、开机自启、崩溃后按服务策略重启；
- 抓屏与注入发生在活动控制台会话里，服务负责协议与生命周期（见 [Windows 平台](windows.md)）。

服务化是产品形态的一部分，代码在 `apps/opsdesk-host/src/service.rs`（SCM 入口、令牌投递、巡检）、`apply_upgrade.rs`（新版本自己换文件）、`logfile.rs`（服务模式落文件）；装卸走 `tools\1-install-host.bat` / `tools\1-uninstall-host.bat`。

## 端口与防火墙

QUIC 走 **UDP**。安装脚本按**程序 + UDP + 本机端口**放行，不再“按程序全开”：

```bat
netsh advfirewall firewall add rule name="opsDesk host in" dir=in action=allow ^
  program="C:\opsDesk\opsdesk-host.exe" protocol=UDP localport=21118 profile=any
netsh advfirewall firewall add rule name="opsDesk host out" dir=out action=allow ^
  program="C:\opsDesk\opsdesk-host.exe" protocol=UDP profile=any
```

`profile=any` 是故意的：工控机的网卡常被 Windows 归为「公用」，只给 `domain,private` 会装完连不上（安装成功但不可达，现场排查很贵）；风险由“只放这一个程序的 UDP”抵掉。

规则加不上（没有管理员权限、组策略禁止本地规则）时安装脚本以退出码 `11` 中止，并在屏幕上打出应手工执行的那条命令——而不是静默继续。端口逐台可改，改了两边都要改：被控端重跑 `1-install-host.bat` / 控制端通讯录里那台主机的端口。

## 控制端

装到运维电脑，双击开始菜单里的 opsDesk 即可。首次启动在数据目录生成 `book.json`（空通讯录）、`keys.json`（空密钥表）、`aerlyn.json`（界面偏好）。

首次使用三步：

1. **生成密钥**：设置 → 管理密钥，生成一对 `ed25519` 密钥，把公钥指纹抄给被控端（安装参数 `/CONTROL` 或 `/MONITOR`）。
2. **建通讯录**：主窗口新增分组与主机，填 `IP` 与端口；50 台走 CSV 导入更快（表头见[使用指南](../guide/README.md)）。
3. **首次连接**：双击一台主机，弹出**服务端主机密钥确认**（见[安全](security.md#服务端校验ssh-风格)）。把窗口里的指纹与被控端上算出的指纹对一遍，对得上才选“接受并记住”。

部署规模大时不要依赖现场人工核对：把 50 台的指纹清单随安装一起预置进控制端的 `known_hosts`，首连只做比对不做确认。

## 数据放在哪

两端数据分开放，互不干扰：

| 位置 | 属于 | 内容 |
|---|---|---|
| `C:\opsDesk\`（或 `D:\opsDesk\`） | 两端 | 程序文件（`opsdesk-client.exe`、`opsdesk-host.exe`、`ffmpeg.exe`） |
| `<exe>\state\` | 被控端 | 身份（`host.key`）与 TLS 证书（`host.crt.pem` / `host.key.pem`） |
| `<exe>\inbox\` | 被控端 | 分发落点 |
| `<exe>\logs\` | 两端 | 按天切分的日志 |
| `<exe>\book.json` | 控制端 | 通讯录 |
| `<exe>\keys.json` | 控制端 | 密钥表与角色 |
| `<exe>\aerlyn.json` | 控制端 | 界面偏好 |
| `<exe>\push-targets\` | 控制端 | 推送目标 |
| `<exe>\known_hosts.json` | 控制端 | 已确认的主机证书指纹（TOFU） |
| 安装时指定的 inbox | 被控端 | 收到的文件 |

> **所有可变文件都在 exe 同目录**，没有例外：不写 `%ProgramData%`、不写 `%APPDATA%`、不读注册表。
> 这条口径的收益是"拷目录即迁移"：把 `C:\opsDesk\` 整个拷到另一台机器、重跑 `1-install-host.bat` 即可，
> 通讯录和已确认指纹跟着走。代价是**目录必须只给运行身份可写**：安装脚本把它重设为
> `SYSTEM` + `Administrators`（断掉继承），因为服务以 `LocalSystem` 跑，而本地用户可写的目录
> 意味着能换掉 `opsdesk-host.exe` 再让 SCM 以 SYSTEM 拉起。手工把目录搬到别处时，那个新目录
> 不再有这套 ACL，记得重跑一次安装脚本。

备份就是拷这几个文件；交接就是连同私钥一起交。私钥等于钥匙，别放在共享盘上。

## 批量铺开 50 台

1. **准备一份安装包与一组指纹**：控制/监视两把公钥先在本机生成好，指纹写进分发脚本；不要每台现场生成。
2. **按角色分组**：只监视的机器 `/MONITOR`，要操作的机器 `/CONTROL`；两个都填的机器两种密钥都能连。
3. **静默安装**：分发工具执行安装命令，检查退出码与安装日志。
4. **确认服务在跑**：`sc query opsdesk-host` 为 `RUNNING`；`netstat -an | findstr 21118` 能看到 UDP 监听。
5. **先验证一台再铺其余**：从控制端连一次，确认端口、指纹、角色都对——错了就是 50 台一起错。
6. **验收清单**：控制端能看到画面；用监视密钥连只出画面、键鼠无效；从控制端推一个 10 MB 文件，SHA-256 一致；被控端 `logs\` 里有审计行。

50 台 × 500 MB 的首次全量分发按并发 4 计约 2.3 小时；之后每个月只发改动的包，时间取决于差量而不是总量。

## 升级与回滚

1. 两端一起升：先用新包换被控端（停服务 → 替换 exe → 起服务，或走控制会话推送的 `--apply-upgrade`），再升控制端；
2. **保留数据目录**：`book.json` / `keys.json` / `logs\` / 被控端配置都不动；
3. 协议版本不匹配的旧端会被拒连（`proto_version 400`、ALPN `aerlyn/4`），所以混着跑不出“半新半旧也能用”的假象；
4. 回滚就是装回旧版本安装包；数据文件格式向后兼容（缺字段用默认值）。

不做静默自动升级：升级由人触发（或分发工具触发），见[已知限制](../known-issues.md)。

升级包只认**走完控制会话推送**的那份：`FILE_END` 验完 SHA-256 后会写 `inbox\upgrade\.approved`（含摘要与推送者指纹），被控端只执行带这个标记的包；手工把 exe 解压进 `inbox\upgrade\` 不写标记，**不会触发升级**（要手工换版就在被控端跑 `opsdesk-host.exe --apply-upgrade`）。

## 卸载

没有控制面板卸载项（不写 Uninstall 注册表键）：以管理员运行 `1-uninstall-host.bat`。

它停服务、结束残留代理、`sc delete` 并复核，然后删防火墙规则（`opsDesk host in` / `opsDesk host out`，以及 1.1.0 时代的 `opsDesk 被控端` / `opsDesk 被控端 出站`）；**不删**程序目录、`keys\`、`state\`。退出码与每一步的复核方式见下文[一键卸载（受控端）](#一键卸载受控端1-uninstall-hostbat)。

## 打一个发布包

```powershell
# 构建 + 打包；只把运维机的公钥带进包（私钥不随包分发）
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -ControlPub D:\keys\defaultControl.pub

# 复用已构建的 release
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -SkipBuild -ControlPub D:\keys\defaultControl.pub
```

产出两个包（都在 `dist\`）：

| 包 | 内容 | 用途 |
|---|---|---|
| `opsDesk-<版本>-win64.zip` | 两个 exe、五个 bat、`keys\`（只有 `.pub` + README）、`ffmpeg\ffmpeg.exe`、`README.txt` | 首次装机 |
| `opsDesk-<版本>-upgrade.zip` | `opsdesk-host.exe` + `upgrade.bat` | 已装机器换版本：用控制端的推送（界面或 `--push`）把它推到被控端 `inbox\upgrade\` |

zip 里**不带外层目录**（压的是 `stage\*`），解压到 `C:\opsDesk` 或 `D:\opsDesk` 就行。版本号在 `Cargo.toml` 的 `[workspace.package] version`；`package.ps1` 的 `-Version` 参数跟着改。包内没有任何 `.key`：`-ControlPub` / `-MonitorPub` 只接受 `ssh-ed25519` 开头的公钥行，给错文件直接报错。

## 一条命令装完（受控端）

`1-install-host.bat` 六步：前置检查（公钥、私钥）→ 停删旧服务 → 合并授权 → 收紧 owner/ACL → `sc create/start` → 按程序 + UDP 放行防火墙。不写注册表、不注册卸载项；装完屏幕打印授权文件、公钥路径与退出码含义。

## 一键配置控制端：`install-client.bat`

被控端装了只是"能被连"，控制端还要知道"连谁、用哪把钥匙"。这一步也能一条命令做完：

```bat
install-client.bat 192.168.78.134:21118 SHA256:70MkpOBuRV...
```

参数二是被控端的**证书指纹**，可以省略——省略时第一次连接会在窗口里让你确认。脚本在所在目录里写四样东西：

| 文件 | 作用 |
|---|---|
| `book.json` | 通讯录里只有这一台主机 |
| `autoconnect.txt` | 启动即连（一行 `ip:port`，`#` 开头是注释） |
| `keys\control.key` + `keys.json` | 生成客户端私钥并设为默认密钥；已有就复用（换钥匙等于换身份） |
| `known_hosts.json` | 只在给了证书指纹时写，用来跳过首次连接的确认 |

脚本结尾会打印这把私钥的**指纹**。它必须绑到被控端上，否则被控端拒连（`known-issues` 第 8 条）：

```bat
opsdesk-host.exe --authorize C:\opsDesk\keys\control_authorized_keys --add control.pub
```

服务命令行不带 `--control`：服务安装读的是 `keys\control_authorized_keys`。

`uninstall-client.bat` 删掉上面这几份配置（`/all` 连程序目录一起删），程序与登录项不受影响。

客户端启动时的顺序是：环境变量 `AERLYN_AUTOCONNECT_HOST` → `autoconnect.txt`。两者都没有就停在通讯录，等你双击。

## 一键卸载（受控端）：`1-uninstall-host.bat`

以管理员运行 `C:\opsDesk\1-uninstall-host.bat`：

1. 停服务（最多等 30 秒；`sc query` 的状态符号在中文系统上也是 `RUNNING`/`STOPPED`，等不到就用 `taskkill` 兑底）；
2. 结束残留的会话代理；
3. `sc delete` 并**复核**：服务仍存在就退出 `6`；
4. 删两条防火墙规则（不存在视为已删；删完再查一次，还在就退出 `7`）。

程序目录、`keys\`（授权文件与密钥）、`state\`（身份与审计）全部保留——卸载是“注销服务”，不是“删文件”。要彻底清理就手工删目录；没有 `/keep` 开关，因为本来就不删数据。

旧版脚本（`install.bat` 那一代）可能在开发机上留下过 `opsDesk 被控端`、`opsDesk 被控端 出站`、`opsdesk-lan-*`、`opsdesk-realtime-*` 这类规则。前两条本脚本按原名删除（升级过来的主机上很常见）；其余的本脚本不碰，也不依赖 PowerShell，用 `netsh advfirewall firewall show rule name=all` 手工认。

### 实测（2026-11-30，Windows 11 VM，1.2.0 绿色安装）

| 检查项 | 装完之后 |
|---|---|
| 服务 | `STATE: 4 RUNNING`，`sc qc` 的 binPath 指向 `C:\opsDesk\opsdesk-host.exe` |
| 服务进程 | SessionId **0**（LocalSystem） |
| 代理进程 | SessionId **1**，命令行含 `--session-agent` |
| 端口 | `UDP 0.0.0.0:21118` 由**代理**持有 |
| 防火墙 | 两条规则，均 `program=C:\opsDesk\opsdesk-host.exe`、协议 UDP |
| 目录 ACL | owner `Administrators`；只有 `SYSTEM` + `Administrators` 可读写 |
| 日志 | 服务 `opsdesk-host.<日期>.log` + 代理 `opsdesk-host.agent.<pid>.log` |
| 回连 | `--probe` 拿到 `1024x768 codec=0 frames=50 fps=8.3 mbps=0.5`（安全桌面 GDI） |

卸载后：`sc query opsdesk-host` 报 1060（服务不存在）、无代理进程、`UDP 21118` 消失、两条规则已删；程序目录与 `keys\` 保留。

### 装机时容易踩的两个坑

- **脚本必须按 GBK + CRLF 存**。用 UTF-8（即使加了 `chcp 65001`）写含中文的 `.bat`，cmd 会把中文字节当成命令片段，报 `'EST' is not recognized` 这类错。
- 早期手工测试留下的**按端口**规则（`opsdesk-lan-9443` 等）不归安装脚本管，真机交付前手工删一次。


## 运行时依赖：控制端需要 ffmpeg

H.264 解码走 ffmpeg 子进程（裸 Media Foundation 解码器在实时路径上不可用，五种复位方式全试过，见 `docs/68` §19.4）。安装包必须带上 `ffmpeg.exe`，探测顺序：

1. 环境变量 `OPSDESK_FFMPEG`（指到 exe 的绝对路径）；
2. 程序目录下的 `ffmpeg.exe`；
3. 程序目录下的 `ffmpeg\bin\ffmpeg.exe`；
4. 开发期：向上 1–3 层找 `tools\ffmpeg\...\bin\ffmpeg.exe`。

找不到时的行为是**可以连上但没有画面**——会话窗显示「已连接，但抓屏不可用」，日志里有一条 `找不到 ffmpeg`。这一点在联调时最容易误判成网络问题。

被控端不需要 ffmpeg：编码走系统自带的 Media Foundation。

## 构建与打包的要点

- **两端是两个可执行文件**：控制端 `opsdesk-client.exe`（包名 `opsdesk-client-app`）、被控端 `opsdesk-host.exe`（包名 `opsdesk-host-app`），后者可以 `--bind 0.0.0.0 --port 21118` 在局域网里监听；
- **发布必须用静态 CRT**：`RUSTFLAGS='-C target-feature=+crt-static' cargo build --release -p opsdesk-host-app`。用默认动态 CRT 的 debug 版在没装 VC++ 运行库的机器上会直接 `0xC0000135`，连 `--help` 都不输出；
- **控制端要附带 `ffmpeg.exe`**（见上一节）。

联调阶段的手工流程：被控端执行 `opsdesk-host.exe --bind 0.0.0.0 --port 21118 --control SHA256:… --monitor SHA256:… --inbox <目录> --state <目录>`，控制端在网络里添加这台机器后双击连接。

```bat
opsdesk-client.exe --agent-serve ^
  --control SHA256:xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx ^
  --monitor SHA256:yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy ^
  --inbox C:\opsDesk\inbox --port 21118
```

开机自启可以用任务计划程序过渡（`/sc onstart /ru SYSTEM`，效果接近服务，但没有服务控制与崩溃重启）：

```bat
schtasks /create /tn opsDeskAgent /sc onstart /ru SYSTEM /rl HIGHEST ^
  /tr "C:\opsDesk\opsdesk-client.exe --agent-serve --control ... --monitor ... --inbox C:\opsDesk\inbox"
```

被控端拆成独立可执行文件、装成服务、打包发布之后，这一节整段删除，前面各节即为最终形态。

下一篇：[构建](build.md)；缺口清单：[已知限制](../known-issues.md)。
## 打包（2026-11-24 起可用）

```powershell
powershell -ExecutionPolicy Bypass -File tools\package.ps1
# 复用品已有产物（跳过 4 分钟构建）：
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -SkipBuild
```

产物：

| 路径 | 内容 |
|---|---|
| `dist\opsDesk-<版本>\` | 免安装目录，双击里面的 exe 就能跑 |
| `dist\opsDesk-<版本>-win64.zip` | 发布包（`dist/` 已在 `.gitignore` 里） |

包内结构：

```
opsDesk-1.1.0\
  opsdesk-client.exe   21,888,512  控制端
  opsdesk-host.exe      4,994,560  被控端
  README.txt                1,133  试跑命令与两份指纹的区别
  ffmpeg\ffmpeg.exe   170,074,624  控制端解码 H.264 用（唯一的大件）
```

`package.ps1` 用 `RUSTFLAGS='-C target-feature=+crt-static'` 构建，所以目标机**不需要装 VC++ 运行库**——这一条是被 VM 上 `0xC0000135 STATUS_DLL_NOT_FOUND` 教出来的。

体积说明：77.8 MB 的包里，ffmpeg 占了绝大部分（170 MB 未压缩）。裁剪办法是按需自编 ffmpeg（`--disable-everything --enable-decoder=h264`），能压到几 MB；当前先用官方 GPL 全量版，因为它在解码兼容性上最稳。

## 安装脚本覆盖到什么程度

`1-install-host.bat` 做六件事：检查前置条件（公钥/私钥）、停删旧服务、合并授权文件、收紧目录 owner/ACL、`sc create` + 失败重启策略 + 启动、按程序 + UDP 加两条防火墙规则。`1-uninstall-host.bat` 反向拆掉服务与规则，**不删**目录、`keys\` 与 `state\`。

没有做的是图形安装页与静默参数（也不打算做：发布包就是绿色目录 + 脚本）。要图形化的话，安装器面向的字段就是脚本今天用的那几个：安装目录、端口、控制/监视公钥、收件目录。

# 打发行包：两个 exe + ffmpeg + 目录骨架 → dist\opsDesk-<版本>-win64.zip
#
# 用法：
#   powershell -ExecutionPolicy Bypass -File tools\package.ps1
#   powershell -ExecutionPolicy Bypass -File tools\package.ps1 -SkipBuild   # 复用已有产物
#   powershell -ExecutionPolicy Bypass -File tools\package.ps1 `
#       -ControlPub D:\keys\defaultControl.pub -MonitorPub D:\keys\defaultMonitor.pub
#
# 包内 keys\ 只放公钥：私钥永远留在运维机，不随包分发（见 keys\README.txt）。
#
# 产物：
#   dist\opsDesk-<版本>\          免安装目录（可直接跑）
#   dist\opsDesk-<版本>-win64.zip 发布包
param(
    [switch]$SkipBuild,
    [string]$Version = "1.2.0",
    # 运维机的控制/监视公钥。只放公钥；私钥永远留在运维机上。
    [string]$ControlPub = "",
    [string]$MonitorPub = ""
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$name = "opsDesk-$Version"
$stage = Join-Path $root "dist\$name"
$zip = Join-Path $root "dist\$name-win64.zip"

if (-not $SkipBuild) {
    Write-Host "[1/6] 构建 release（静态 CRT）…"
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    cargo build --release -p opsdesk-client-app -p opsdesk-host-app --features opsdesk-client-app/ui --offline
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败" }
    Remove-Item Env:\RUSTFLAGS
} else {
    Write-Host "[1/6] 跳过构建"
}

Write-Host "[2/6] 准备目录 $stage"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Path $stage | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stage "ffmpeg") | Out-Null

Write-Host "[3/6] 收集文件"
Copy-Item "target\release\opsdesk-client.exe" $stage
Copy-Item "target\release\opsdesk-host.exe"   $stage

# 安装/卸载脚本随包分发；被控端装机就用它们。
Copy-Item "tools\0-gen-default-keys.bat" $stage
Copy-Item "tools\1-install-host.bat"     $stage
Copy-Item "tools\1-uninstall-host.bat"   $stage
# 控制端的两份：安装时把「连哪台被控端」写进目录，双击即连。
Copy-Item "tools\install-client.bat"   $stage
Copy-Item "tools\uninstall-client.bat" $stage

$ffmpeg = Get-ChildItem -Recurse -Filter ffmpeg.exe -Path "tools\ffmpeg" -ErrorAction SilentlyContinue |
          Select-Object -First 1
if ($ffmpeg) {
    Copy-Item $ffmpeg.FullName (Join-Path $stage "ffmpeg\ffmpeg.exe")
    Write-Host ("      ffmpeg: " + $ffmpeg.FullName)
} else {
    Write-Warning "没找到 tools\ffmpeg\**\ffmpeg.exe —— 控制端的 H.264 解码需要它"
}

Write-Host "[4/6] 写说明"
@"
opsDesk $Version（win64）

两个程序：
  opsdesk-client.exe   控制端：通讯录、会话、推送、两栏传输
  opsdesk-host.exe     被控端：监听 21118/UDP，接受控制端连接

控制端运行时依赖 ffmpeg.exe（H.264 解码）。查找顺序：
  1. 环境变量 OPSDESK_FFMPEG 指向的路径
  2. 与 opsdesk-client.exe 同目录的 ffmpeg.exe
  3. 与 opsdesk-client.exe 同目录的 ffmpeg\ffmpeg.exe      <-- 本包放的位置
  4. 上级 1-3 层目录下的 tools\ffmpeg\**\ffmpeg.exe

被控端不需要 ffmpeg。

快速试用（同一台机器，两个终端）：
  .\opsdesk-host.exe --bind 127.0.0.1 --port 21118 ^
      --control  <控制端公钥指纹> --monitor <监视公钥指纹> ^
      --inbox    .\inbox --state .\state
  .\opsdesk-client.exe
（指纹在运维机上跑 0-gen-default-keys.bat 后打印，或 opsdesk-host.exe --gen-role 打印）

被控端启动时会打印 host cert 指纹（TLS 证书），控制端首次连接时核对这一行。

以 Windows 服务安装：
  1. 先在运维机上跑 0-gen-default-keys.bat，得到 keys\defaultControl.key/.pub
     （私钥留在运维机，只把 .pub 拷到本包的 keys\）
  2. 把本目录整个拷到 C:\opsDesk，右键 1-install-host.bat 以管理员运行
  3. 装完用运维机上的 keys\defaultControl.key 连接，首次连接核对 host cert；
     用 install-client.bat 另生成 control.key 的，要先把它的 .pub 授权到控制授权文件里

版本 $Version
"@ | Set-Content -Path (Join-Path $stage "README.txt") -Encoding UTF8

# keys\：只放公钥与授权文件。私钥不随包发布——否则同包 200 台共享一把控制私钥，
# 而且每一台都能读到它。运维机跑 0-gen-default-keys 生成密钥对，只把 .pub 放进这里（或打包时用
# -ControlPub / -MonitorPub 直接带进来）。
Write-Host "[5/6] 预置 keys（只放公钥）"
$keys = Join-Path $stage "keys"
New-Item -ItemType Directory -Path $keys | Out-Null
if ($ControlPub) {
    # 只接受公钥行：-ControlPub 拿错成 .key 就会把私钥打进包，正是本次要防的事。
    $first = (Get-Content -Path $ControlPub -TotalCount 1 -ErrorAction Stop)
    if (-not ($first -match '^ssh-ed25519\s+')) {
        throw "-ControlPub 不是 ssh-ed25519 公钥行：$ControlPub（应当是 .pub，不是 .key）"
    }
    Copy-Item $ControlPub (Join-Path $keys "defaultControl.pub") -Force
    Write-Host "  keys\defaultControl.pub <- $ControlPub"
} else {
    Write-Warning "没有 -ControlPub：包内 keys\ 里没有控制公钥，每台装到第 2 步都会以退出码 7 停下"
}
if ($MonitorPub) {
    $first = (Get-Content -Path $MonitorPub -TotalCount 1 -ErrorAction Stop)
    if (-not ($first -match '^ssh-ed25519\s+')) {
        throw "-MonitorPub 不是 ssh-ed25519 公钥行：$MonitorPub（应当是 .pub，不是 .key）"
    }
    Copy-Item $MonitorPub (Join-Path $keys "defaultMonitor.pub") -Force
    Write-Host "  keys\defaultMonitor.pub <- $MonitorPub"
}
@"
keys\ 里只放公钥与授权文件，不放私钥。

生成默认密钥对（在一台运维机上做，只做一次；在**单独目录**里跑 0-gen-default-keys，不要在本包目录里跑）：
  0-gen-default-keys.bat  ->  keys\defaultControl.key/.pub, keys\defaultMonitor.key/.pub
  私钥留在那台运维机上，只把两份 .pub 拷进本目录的 keys\。
  本包 keys\ 里发现 .key 时，安装脚本会打印警告（不阻断升级）；私钥应当留在运维机。

被控端安装：
  1-install-host.bat 会把 keys\defaultControl.pub（以及存在时的 defaultMonitor.pub）
  写进 control_authorized_keys / monitor_authorized_keys。
  没有 .pub 时安装会以退出码 7 停下，不会“装上了但谁也连不上”。
"@ | Set-Content -Path (Join-Path $keys "README.txt") -Encoding UTF8
Write-Host "  keys\README.txt"

# 最后一道闸：私钥绝不应出现在包里。本脚本不再生成它们，但手工拷进来的也算。
$strays = Get-ChildItem -Path $keys -Filter *.key -File -ErrorAction SilentlyContinue
if ($strays) {
    throw "stage\keys 里有私钥（$($strays.Name -join ', ')）：私钥只留在运维机，不要打进包"
}

Write-Host "[6/6] 压缩"
if (Test-Path $zip) { Remove-Item -Force $zip }
# 压 `$stage\*` 而不是 `$stage`：否则解压出来多一层同名目录，
# 用户还得手工把文件挪进 C:\opsDesk。
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -CompressionLevel Optimal

$item = Get-Item $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
Write-Host ""
Write-Host ("包： " + $zip)
Write-Host ("大小： " + $item.Length + " 字节")
Write-Host ("SHA256：" + $hash)

# 升级包：只带被控端 exe 与 upgrade.bat。运维把它解到被控端收件目录的
# inbox\upgrade\ 下，被控端 2 秒内自己发现，用 `--apply-upgrade` 停服务、换文件、
# 起服务、判活，失败自己回滚；upgrade.bat 只是看门狗（新版本连日志都没写出来
# 就死了时兜底）。
$upStage = Join-Path $root "dist\$name-upgrade"
$upZip   = Join-Path $root "dist\$name-upgrade.zip"
if (Test-Path $upStage) { Remove-Item -Recurse -Force $upStage }
New-Item -ItemType Directory -Path $upStage | Out-Null
Copy-Item "target\release\opsdesk-host.exe" $upStage
Copy-Item "tools\upgrade.bat" $upStage
if (Test-Path $upZip) { Remove-Item -Force $upZip }
Compress-Archive -Path (Join-Path $upStage "*") -DestinationPath $upZip -CompressionLevel Optimal
$upItem = Get-Item $upZip
$upHash = (Get-FileHash $upZip -Algorithm SHA256).Hash.ToLower()
Write-Host ("升级包：" + $upZip)
Write-Host ("大小：  " + $upItem.Length + " 字节")
Write-Host ("SHA256：" + $upHash)

Get-ChildItem -Recurse $stage -File | ForEach-Object {
    Write-Host ("  " + $_.FullName.Substring($stage.Length + 1) + "  " + $_.Length)
}

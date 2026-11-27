# 打发行包：两个 exe + ffmpeg + 目录骨架 → dist\opsDesk-<版本>-win64.zip
#
# 用法：
#   powershell -ExecutionPolicy Bypass -File tools\package.ps1
#   powershell -ExecutionPolicy Bypass -File tools\package.ps1 -SkipBuild   # 复用已有产物
#
# 产物：
#   dist\opsDesk-<版本>\          免安装目录（可直接跑）
#   dist\opsDesk-<版本>-win64.zip 发布包
param(
    [switch]$SkipBuild,
    [string]$Version = "1.2.0"
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$name = "opsDesk-$Version"
$stage = Join-Path $root "dist\$name"
$zip = Join-Path $root "dist\$name-win64.zip"

if (-not $SkipBuild) {
    Write-Host "[1/5] 构建 release（静态 CRT）…"
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    cargo build --release -p opsdesk-client-app -p opsdesk-host-app --features opsdesk-client-app/ui --offline
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败" }
    Remove-Item Env:\RUSTFLAGS
} else {
    Write-Host "[1/5] 跳过构建"
}

Write-Host "[2/5] 准备目录 $stage"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Path $stage | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stage "ffmpeg") | Out-Null

Write-Host "[3/5] 收集文件"
Copy-Item "target\release\opsdesk-client.exe" $stage
Copy-Item "target\release\opsdesk-host.exe"   $stage

# 安装/卸载脚本随包分发；被控端装机就用它们。
Copy-Item "tools\0_生成默认密钥对.bat" $stage
Copy-Item "tools\1_受控端安装.bat"     $stage
Copy-Item "tools\1_受控端卸载.bat"     $stage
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

Write-Host "[4/5] 写说明"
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

被控端启动时会打印两行指纹：
  host key   控制端身份（抄进 --control / --monitor）
  host cert  TLS 证书（控制端首次连接时要核对这一行）

以 Windows 服务安装：
  .\opsdesk-host.exe --install-hint --control <指纹>
  按打印出来的 sc.exe 命令执行（需要管理员）

版本 $Version
"@ | Set-Content -Path (Join-Path $stage "README.txt") -Encoding UTF8

# keys\ 预置：两组默认密钥 + 两份授权文件（随包发布，装完即可连）
Write-Host "[3/5] 预置 keys"
$keys = Join-Path $stage "keys"
New-Item -ItemType Directory -Path $keys | Out-Null
$hostExe = Join-Path $stage "opsdesk-host.exe"
foreach ($kv in @("defaultControl", "defaultMonitor")) {
    $key = Join-Path $keys "$kv.key"
    & $hostExe --gen-role $key --comment $kv | Out-Null
    Write-Host ("  keys\" + $kv + ".key / .pub")
}
# 授权文件：包里只有默认密钥；主机身份在目标机安装时生成并合并进去
& $hostExe --authorize (Join-Path $keys "control_authorized_keys") --add (Join-Path $keys "defaultControl.pub") | Out-Null
& $hostExe --authorize (Join-Path $keys "monitor_authorized_keys") --add (Join-Path $keys "defaultMonitor.pub") | Out-Null
Write-Host "  keys\control_authorized_keys / monitor_authorized_keys"

Write-Host "[5/5] 压缩"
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

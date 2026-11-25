# opsDesk 被控端升级脚本。
#
# 由 host 自己发现 inbox\upgrade\upgrade.bat 之后拉起，那个 bat 只是把控制权
# 交给这里。全部逻辑用 PowerShell 写：批处理在运行中改文件、判进程、等状态
# 都有坑（cmd 按偏移读脚本、sc query 的输出随语言变、括号块里的 errorlevel
# 不可靠），这些在 PowerShell 里都不存在。
#
# 布局（安装目录 C:\opsDesk）：
#   C:\opsDesk\opsdesk-host.exe                  现役
#   C:\opsDesk\inbox\upgrade\upgrade.bat         入口
#   C:\opsDesk\inbox\upgrade\upgrade.ps1         本文件
#   C:\opsDesk\inbox\upgrade\opsdesk-host.exe    新版本

$ErrorActionPreference = 'Continue'
$here  = Split-Path -Parent $MyInvocation.MyCommand.Path
$log   = Join-Path $here 'upgrade.log'
$svc   = 'opsdesk-host'
$new   = Join-Path $here 'opsdesk-host.exe'
$dest  = Join-Path (Join-Path (Split-Path -Parent (Split-Path -Parent $here)) '') 'opsdesk-host.exe'
$dest  = [IO.Path]::GetFullPath($dest)
$old   = "$dest.old"

function Write-Log([string]$m) {
    $line = "{0} {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $m
    Add-Content -Path $log -Value $line -Encoding UTF8
}

function Get-HostProcesses {
    @(Get-Process -Name 'opsdesk-host' -ErrorAction SilentlyContinue)
}

function Wait-NoProcess([int]$seconds) {
    for ($i = 0; $i -lt $seconds; $i++) {
        if ((Get-HostProcesses).Count -eq 0) { return $true }
        Start-Sleep -Seconds 1
    }
    return ((Get-HostProcesses).Count -eq 0)
}

Write-Log "=== 开始升级 ==="
Write-Log "新版本: $new"
Write-Log "目标  : $dest"

if (-not (Test-Path -LiteralPath $new))  { Write-Log "没有新版本，放弃"; exit 1 }
if (-not (Test-Path -LiteralPath $dest)) { Write-Log "没有现役文件，放弃"; exit 1 }

Write-Log "停止服务 $svc"
& sc.exe stop $svc 2>&1 | Out-Null
if (-not (Wait-NoProcess 20)) {
    Write-Log "等了 20 秒进程还在，强杀"
    Get-HostProcesses | Stop-Process -Force -ErrorAction SilentlyContinue
    if (-not (Wait-NoProcess 10)) { Write-Log "进程杀不掉，放弃"; exit 1 }
}
Write-Log "进程已退出"

try {
    if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Force }
    Move-Item -LiteralPath $dest -Destination $old -Force
    Write-Log "现役已改名为 .old"
    Copy-Item -LiteralPath $new -Destination $dest -Force
    Write-Log "已覆盖新版本"
} catch {
    Write-Log ("替换失败：" + $_.Exception.Message)
    if ((Test-Path -LiteralPath $old) -and -not (Test-Path -LiteralPath $dest)) {
        Move-Item -LiteralPath $old -Destination $dest -Force
    }
    & sc.exe start $svc 2>&1 | Out-Null
    exit 1
}

Write-Log "启动服务 $svc"
& sc.exe start $svc 2>&1 | Out-Null

$up = $false
for ($i = 0; $i -lt 15; $i++) {
    Start-Sleep -Seconds 1
    if ((Get-HostProcesses).Count -gt 0) { $up = $true; break }
}

if ($up) {
    Write-Log "升级成功"
    Remove-Item -LiteralPath $new -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $here 'upgrade.bat') -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $here 'upgrade.ps1') -Force -ErrorAction SilentlyContinue
    exit 0
}

Write-Log "新版本没起来，回滚"
& sc.exe stop $svc 2>&1 | Out-Null
(Get-HostProcesses) | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 2
if (Test-Path -LiteralPath $old) {
    Move-Item -LiteralPath $old -Destination $dest -Force -ErrorAction SilentlyContinue
    Write-Log "已换回旧版本"
}
# 坏包改名，免得下一轮又试同一份。
$rejected = Join-Path $here 'rejected-opsdesk-host.exe'
if (Test-Path -LiteralPath $rejected) { Remove-Item -LiteralPath $rejected -Force -ErrorAction SilentlyContinue }
Move-Item -LiteralPath $new -Destination $rejected -Force -ErrorAction SilentlyContinue

# 把入口也撤掉：否则 host 每次重启都会再发现一次 upgrade.bat，日志里会多出
# 一串“没有新版本，放弃”。
Remove-Item -LiteralPath (Join-Path $here 'upgrade.bat') -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path $here 'upgrade.ps1') -Force -ErrorAction SilentlyContinue

# 服务刚因为坏版本失败过，SCM 有自己的退避；多试几次再认输。
for ($i = 0; $i -lt 3; $i++) {
    & sc.exe start $svc 2>&1 | Out-Null
    Start-Sleep -Seconds 3
    if ((Get-HostProcesses).Count -gt 0) { break }
}
Write-Log "回滚完成"
exit 1

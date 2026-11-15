# 键鼠注入精度校准（自动断言版）
#
# 关键前提：本机回环测试时，**注入会移动本机光标，钩子又把新位置捕获再注入**（反馈环）。
# 所以不能取"最后一条"注入，必须：
#   1. 先清空日志；2. 放点；3. 只抖一次；4. 取本次的**第一条** inject。
#
# 用法（必须在 pwsh 里跑，PowerShell 5.1 会因 UTF-8 解析失败）:
#   & .\scripts\_calib-input.ps1
param(
    [string]$LogDir = "D:\dev_ai\opsdesk\target\debug\logs",
    [int]$Tolerance = 10
)

Add-Type @"
using System; using System.Runtime.InteropServices;
public class CalV3 {
    public delegate bool EnumProc(IntPtr h, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr p);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
"@
[void][CalV3]::SetProcessDPIAware()
function Fail($m) { Write-Host "❌ $m"; exit 1 }

# ── 找会话窗口
$pids = (Get-Process opsdesk-client -ErrorAction SilentlyContinue).Id
if (-not $pids) { Fail "opsdesk-client 没在跑" }
$script:best = $null
$cb = [CalV3+EnumProc] {
    param($h, $p)
    $owner = 0
    [void][CalV3]::GetWindowThreadProcessId($h, [ref]$owner)
    if ($pids -notcontains $owner) { return $true }
    if (-not [CalV3]::IsWindowVisible($h)) { return $true }
    $r = New-Object CalV3+RECT
    [void][CalV3]::GetWindowRect($h, [ref]$r)
    $w = $r.R - $r.L; $hh = $r.B - $r.T
    if ($w -lt 700 -or $hh -lt 500) { return $true }
    if (-not $script:best -or ($w * $hh) -gt $script:best.Area) {
        $script:best = [pscustomobject]@{ H = $h; L = $r.L; T = $r.T; W = $w; H2 = $hh; Area = $w * $hh }
    }
    return $true
}
[void][CalV3]::EnumWindows($cb, [IntPtr]::Zero)
if (-not $script:best) { Fail "没找到会话窗口" }

# ── 画面区矩形 + 远端分辨率（在清日志之前读，否则会丢）
function LastMatch($pattern) {
    Get-ChildItem $LogDir -ErrorAction SilentlyContinue |
        ForEach-Object { Get-Content $_.FullName -Encoding UTF8 } |
        Select-String -Pattern $pattern | Select-Object -Last 1
}
$frameLine = LastMatch '画面区屏幕矩形.*x=(-?\d+) y=(-?\d+) w=(-?\d+) h=(-?\d+)'
if (-not $frameLine) { Fail "日志里没有「画面区屏幕矩形」" }
$fx = [int]$frameLine.Matches[0].Groups[1].Value
$fy = [int]$frameLine.Matches[0].Groups[2].Value
$fw = [int]$frameLine.Matches[0].Groups[3].Value
$fh = [int]$frameLine.Matches[0].Groups[4].Value
$resLine = LastMatch '分辨率 (\d+)x(\d+)'
$rw = if ($resLine) { [int]$resLine.Matches[0].Groups[1].Value } else { 2560 }
$rh = if ($resLine) { [int]$resLine.Matches[0].Groups[2].Value } else { 1600 }
"画面区屏幕矩形: x=$fx y=$fy w=$fw h=$fh ；远端 ${rw}x${rh}"

# ── 记录"当前日志行数"（不删日志：tracing 的文件句柄被删除后就不再写入了）。
# 之后只看新增行，就一定是本次产生的。
# 日志文件形如 opsdesk-client.log.2026-11-15（带日期后缀），取最新那个
$logFile = Get-ChildItem $LogDir -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -like 'opsdesk-client.log*' } |
    Sort-Object LastWriteTime | Select-Object -Last 1
if (-not $logFile) { Fail "找不到 opsdesk-client 日志文件" }
# （行数起点在光标挪好之后才记，见下）

# ── 放点 + 只抖一次（避免反馈环把光标带走）
$sx = $fx + [int]($fw / 2)
$sy = $fy + [int]($fh / 2)
# 用 **mouse_event 相对移动**把光标挪到画面区中心。
# 为什么不用 SetCursorPos：本机是无头/远程桌面，SetCursorPos 直接无效（光标卡在 0,0），
# 而 mouse_event 的相对移动仍然生效（实测能触发钩子）。
$pt = New-Object CalV3+POINT
[void][CalV3]::GetCursorPos([ref]$pt)
"起始光标: $($pt.X), $($pt.Y)（目标 $sx,$sy）"
for ($try = 0; $try -lt 60; $try++) {
    [void][CalV3]::GetCursorPos([ref]$pt)
    $dx = $sx - $pt.X
    $dy = $sy - $pt.Y
    if ([Math]::Abs($dx) -le 3 -and [Math]::Abs($dy) -le 3) { break }
    # 每步不超过 80px，避免大跳
    $mx = [Math]::Max(-80, [Math]::Min(80, $dx))
    $my = [Math]::Max(-80, [Math]::Min(80, $dy))
    [CalV3]::mouse_event(0x0001, $mx, $my, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 60
}
[void][CalV3]::GetCursorPos([ref]$pt)
if ($pt.X -lt $fx -or $pt.X -gt ($fx + $fw) -or $pt.Y -lt $fy -or $pt.Y -gt ($fy + $fh)) {
    Fail "光标仍不在画面区内（$($pt.X),$($pt.Y)；画面区 x=$fx y=$fy w=$fw h=$fh）"
}
"输入点（已挪到画面区）: $($pt.X), $($pt.Y)"
# 现在才记行数起点：挪动光标本身会产生大量注入，不能算进本次测量
Start-Sleep -Milliseconds 300
$n0 = @(Get-Content $logFile.FullName -Encoding UTF8).Count
"日志行数起点: $n0"
# 一次极小抖动触发钩子（位移 1px，对换算影响可忽略且可加回来）
[CalV3]::mouse_event(0x0001, 1, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 250
$inX = $pt.X + 1; $inY = $pt.Y
"实际输入点（含 1px 抖动）: $inX, $inY"
Start-Sleep -Milliseconds 1200

# ── 理论值（与 infra/geom.rs::map_frame_point 同公式）
$px = [double]($inX - $fx)
$py = [double]($inY - $fy)
$scale = [Math]::Min($fw / $rw, $fh / $rh)
$drawW = $rw * $scale; $drawH = $rh * $scale
$offX = ($fw - $drawW) / 2; $offY = ($fh - $drawH) / 2
$expectX = [int][Math]::Round((($px - $offX) / $scale))
$expectY = [int][Math]::Round((($py - $offY) / $scale))
"理论注入坐标: $expectX, $expectY （scale=$([Math]::Round($scale,4))）"

# ── 实测：本次第一条 inject
# 日志是 non_blocking 写入，有缓冲：轮询最多 10 秒等它落盘
$line = $null
for ($try = 0; $try -lt 10; $try++) {
    $all = @(Get-Content $logFile.FullName -Encoding UTF8)
    $newLines = if ($all.Count -gt $n0) { $all[$n0..($all.Count - 1)] } else { @() }
    $hit = $newLines | Where-Object { $_ -match 'inject pointer' -and $_ -match 'x=(-?\d+) y=(-?\d+)' } | Select-Object -First 1
    if ($hit) {
        $line = [regex]::Match($hit, 'inject pointer.*kind="move" x=(-?\d+) y=(-?\d+)')
        Write-Host "第 $($try + 1) 次轮询命中，本次新增行 $($newLines.Count)"
        break
    }
    Start-Sleep -Milliseconds 1000
}
if (-not $line -or -not $line.Success) { Fail "没有 inject 日志：钩子未转发（确认 OPSDESK_HOOK_FORCE=1）" }
$actualX = [int]$line.Groups[1].Value
$actualY = [int]$line.Groups[2].Value
$dx = [Math]::Abs($actualX - $expectX)
$dy = [Math]::Abs($actualY - $expectY)
"实测注入坐标: $actualX, $actualY"
"误差: dx=$dx dy=$dy （容差 $Tolerance）"
if ($dx -gt $Tolerance) { Fail "水平误差 $dx px 超过容差" }
if ($dy -gt $Tolerance) { Fail "垂直误差 $dy px 超过容差" }
Write-Host "✅ 精度达标：dx=$dx px, dy=$dy px（容差 $Tolerance）"
exit 0

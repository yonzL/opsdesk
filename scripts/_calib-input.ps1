# 键鼠回传精度校准：把光标放到会话窗口画面区内的一个已知点，
# 读被控端注入日志，与 map_client_to_remote 的理论值比对。
# 用法: powershell -File scripts\_calib-input.ps1
param(
    [string]$LogDir = "D:\dev_ai\opsdesk\target\debug\logs"
)

Add-Type @"
using System; using System.Runtime.InteropServices;
public class CalWin {
    public delegate bool EnumProc(IntPtr h, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr p);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
"@
[void][CalWin]::SetProcessDPIAware()

# 1) 找"有窗口"的那个 opsdesk-client 进程（agent 没有窗口）
$pids = (Get-Process opsdesk-client -ErrorAction SilentlyContinue).Id
$script:best = $null
$cb = [CalWin+EnumProc] {
    param($h, $p)
    $owner = 0
    [void][CalWin]::GetWindowThreadProcessId($h, [ref]$owner)
    if ($pids -notcontains $owner) { return $true }
    if (-not [CalWin]::IsWindowVisible($h)) { return $true }
    $r = New-Object CalWin+RECT
    [void][CalWin]::GetWindowRect($h, [ref]$r)
    $w = $r.R - $r.L; $hh = $r.B - $r.T
    if ($w -lt 700 -or $hh -lt 500) { return $true }
    if (-not $script:best -or ($w * $hh) -gt $script:best.Area) {
        $script:best = [pscustomobject]@{ H = $h; L = $r.L; T = $r.T; W = $w; H2 = $hh; Area = $w * $hh }
    }
    return $true
}
[void][CalWin]::EnumWindows($cb, [IntPtr]::Zero)
if (-not $script:best) { "没找到会话窗口（先开会话窗口再跑本脚本）"; exit 1 }

$h = $script:best.H
$cr = New-Object CalWin+RECT
[void][CalWin]::GetClientRect($h, [ref]$cr)
$origin = New-Object CalWin+POINT
$origin.X = 0; $origin.Y = 0
[void][CalWin]::ClientToScreen($h, [ref]$origin)
$cw = $cr.R - $cr.L; $ch = $cr.B - $cr.T
"会话窗口: 屏幕($($script:best.L),$($script:best.T)) 客户区 ${cw}x${ch} 原点($($origin.X),$($origin.Y))"

# 2) 在画面区中部放点（避开顶部 HUD 96px 与四周 12px 留白）
$lx = [int]($cw * 0.5)
$ly = [int](96 + ($ch - 96 - 12) * 0.5)
$sx = $origin.X + $lx
$sy = $origin.Y + $ly
"放置点: 客户区($lx,$ly) → 屏幕($sx,$sy)"

[void][CalWin]::SetCursorPos($sx, $sy)
Start-Sleep -Milliseconds 400
for ($i = 0; $i -lt 3; $i++) {
    [CalWin]::mouse_event(0x0001, 1, 1, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 200
}
Start-Sleep -Seconds 1

# 3) 理论值（与 infra/input_hook.rs 的 map_client_to_remote 同一公式）
$layout = @{ rw = 0; rh = 0; top = 96.0; inset = 12.0 }
# 远端分辨率从日志里的分辨率取；拿不到就按 2560x1600
$resLine = Get-ChildItem $LogDir -ErrorAction SilentlyContinue |
    ForEach-Object { Get-Content $_.FullName | Select-String -Pattern '分辨率 (\d+)x(\d+)' } |
    Select-Object -Last 1
if ($resLine -and $resLine.Line -match '(\d+)x(\d+)') {
    $layout.rw = [int]$Matches[1]; $layout.rh = [int]$Matches[2]
} else {
    $layout.rw = 2560; $layout.rh = 1600
}
$availW = $cw - 2 * $layout.inset
$availH = $ch - $layout.top - $layout.inset
$scale = [Math]::Min($availW / $layout.rw, $availH / $layout.rh)
$drawW = $layout.rw * $scale
$drawH = $layout.rh * $scale
$offX = $layout.inset + ($availW - $drawW) / 2
$offY = $layout.top + ($availH - $drawH) / 2
$expectX = [int][Math]::Round((($lx - $offX) / $scale))
$expectY = [int][Math]::Round((($ly - $offY) / $scale))
"理论注入坐标: $expectX, $expectY （远端 $($layout.rw)x$($layout.rh)，缩放 $([Math]::Round($scale,4))）"

# 4) 实测：最后一条 inject 日志
$last = Get-ChildItem $LogDir -ErrorAction SilentlyContinue |
    ForEach-Object { Get-Content $_.FullName | Select-String -Pattern 'inject pointer kind="move" x=(-?\d+) y=(-?\d+)' } |
    Select-Object -Last 1
if (-not $last) { "没有 inject 日志：钩子未转发（检查 OPSDESK_HOOK_FORCE=1 与会话是否在前台）"; exit 2 }
$actualX = [int]$last.Matches[0].Groups[1].Value
$actualY = [int]$last.Matches[0].Groups[2].Value
"实测注入坐标: $actualX, $actualY"
"误差: dx=$($actualX - $expectX) dy=$($actualY - $expectY)"

$cur = New-Object CalWin+POINT
[void][CalWin]::GetCursorPos([ref]$cur)
"注入后光标实际落点: $($cur.X), $($cur.Y)（应与实测注入坐标一致）"

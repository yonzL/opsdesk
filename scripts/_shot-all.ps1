# 把某个进程的**所有**可见窗口逐个截图，文件名里带尺寸，便于挑出目标窗口。
# 自绘标题栏的程序（gpui 的 TitleBar）靠 GetWindowText 抓不到标题，只能按进程 + 尺寸区分。
# 用法: powershell -File scripts\_shot-all.ps1 -ProcessName opsdesk-client -OutDir %TEMP%\shots
param(
    [string]$ProcessName = "opsdesk-client",
    [string]$OutDir = "$env:TEMP\opsdesk-shots"
)

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class WinAll {
    public delegate bool EnumProc(IntPtr h, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr p);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint procId);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
}
"@

$proc = Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { "process $ProcessName not running"; exit 1 }
$targetPid = $proc.Id

$script:found = @()
$cb = [WinAll+EnumProc] {
    param($h, $p)
    $owner = 0
    [void][WinAll]::GetWindowThreadProcessId($h, [ref]$owner)
    if ($owner -ne $targetPid) { return $true }
    if (-not [WinAll]::IsWindowVisible($h)) { return $true }
    $sb = New-Object System.Text.StringBuilder 512
    [void][WinAll]::GetWindowText($h, $sb, 512)
    $r = New-Object WinAll+RECT
    [void][WinAll]::GetWindowRect($h, [ref]$r)
    $script:found += , @($h, $sb.ToString(), ($r.R - $r.L), ($r.B - $r.T), $r.L, $r.T)
    return $true
}
[void][WinAll]::EnumWindows($cb, [IntPtr]::Zero)

if ($script:found.Count -eq 0) { "no visible window for $ProcessName"; exit 1 }
if (-not (Test-Path $OutDir)) { New-Item -ItemType Directory -Path $OutDir | Out-Null }

$i = 0
foreach ($w in $script:found) {
    $h = $w[0]; $title = $w[1]; $ww = $w[2]; $hh = $w[3]
    if ($ww -le 0 -or $hh -le 0) { continue }
    $bmp = New-Object System.Drawing.Bitmap $ww, $hh
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    $ok = [WinAll]::PrintWindow($h, $hdc, 2)
    $g.ReleaseHdc($hdc)
    $safeTitle = if ($title) { ($title -replace '[^\w\u4e00-\u9fa5-]', '_') } else { "notitle" }
    $file = Join-Path $OutDir ("w{0}_{1}x{2}_{3}.png" -f $i, $ww, $hh, $safeTitle)
    $bmp.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
    "w$i hwnd=$h size=${ww}x${hh} title='$title' print=$ok -> $file"
    $g.Dispose(); $bmp.Dispose()
    $i++
}
